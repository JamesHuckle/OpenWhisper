//! Writes dictated text into the field focused when recording began
//! (Windows only).
//!
//! A background loop tracks the last focused window outside OpenWhisper, so
//! that clicking the pill still knows where the user was. When a recording
//! starts, `capture_target` locks that window and its focused control for the
//! whole recording; the loop never changes a locked target. The final text goes
//! to the window the user was in last instead, when they moved. Before every write
//! the target is checked again (same window and control, not a password field,
//! no key press or click since the last write) and `paste_target` decides what
//! may be written. Live pieces are typed as Unicode keystrokes, or inserted
//! directly into a classic edit control. The live draft is deleted only while it
//! still reads back in front of the cursor. The final text is pasted through the
//! clipboard, which is put back afterwards; the temporary text is kept out of
//! clipboard history and cloud sync.

use crate::overlay_positioner::{self, to_hwnd};
use openwhisper_core::ctrl_space_shortcut::CTRL_SPACE;
use openwhisper_core::overlay_geometry::cursor_entered_new_monitor;
use openwhisper_core::paste_target::{self, Blocked, FinalWrite, Observation, WriteOutcome};
use openwhisper_core::sync::lock;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HINSTANCE, HWND, LPARAM, LRESULT, MAX_PATH, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{
    CF_BITMAP, CF_DSPBITMAP, CF_DSPENHMETAFILE, CF_DSPMETAFILEPICT, CF_ENHMETAFILE, CF_GDIOBJLAST,
    CF_METAFILEPICT, CF_OWNERDISPLAY, CF_PALETTE, CF_PRIVATEFIRST,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::Controls::{EM_GETSEL, EM_REPLACESEL, EM_SETSEL};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, SetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_BACK, VK_CONTROL,
    VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    VK_SPACE, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, GetMessageW,
    GetWindowLongW, GetWindowThreadProcessId, IsWindow, SendMessageTimeoutW, SetForegroundWindow,
    SetWindowsHookExW, WindowFromPoint, ES_PASSWORD, ES_READONLY, EVENT_OBJECT_FOCUS,
    EVENT_SYSTEM_FOREGROUND, GUITHREADINFO, GWL_STYLE, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
    LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, SMTO_ABORTIFHUNG, WH_KEYBOARD_LL, WH_MOUSE_LL,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN,
    WM_MOUSEMOVE, WM_NULL, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_XBUTTONDOWN,
};

static TRACKED_HWND: AtomicIsize = AtomicIsize::new(0);
static TRACKED_FOCUS_HWND: AtomicIsize = AtomicIsize::new(0);
static HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);
static MOUSE_HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);
/// Counts the keys the user presses and clicks outside OpenWhisper. A
/// session remembers the count its last check accepted, so a key pressed
/// while a piece is being typed is still seen at the next check.
static USER_INPUT_COUNT: AtomicU64 = AtomicU64::new(0);
static SESSION: Mutex<Option<PasteSession>> = Mutex::new(None);
/// The monitor the cursor was last seen on (0 between displays).
static LAST_CURSOR_MONITOR: AtomicIsize = AtomicIsize::new(0);
/// Wakes the thread in `run()` that moves the pill when the cursor enters
/// another monitor, so it does not have to keep checking.
static MONITOR_WAKE: OnceLock<Sender<()>> = OnceLock::new();

/// The target locked for one recording and the live draft typed into it.
struct PasteSession {
    hwnd: isize,
    focus_hwnd: isize,
    draft: String,
    live_stopped: Option<Blocked>,
    input_seen: u64,
}

/// Ctrl+V is only queued: the target reads the clipboard when it handles
/// the key, and browsers read it on another thread a moment later.
const PASTE_HANDLED_TIMEOUT_MS: u32 = 1000;
const PASTE_SETTLE: Duration = Duration::from_millis(300);
const CLIPBOARD_OPEN_ATTEMPTS: usize = 10;
/// A clipboard format only our own item carries: it goes when anything else is
/// copied. The clipboard's number is no use for this, since Windows raises it
/// again when our item is closed.
const PASTED_ITEM_FORMAT: &str = "OpenWhisperPastedTranscript";
/// A key press; Windows has no flag for it, only for the release.
const KEY_DOWN: KEYBD_EVENT_FLAGS = KEYBD_EVENT_FLAGS(0);

/// Handles are kept as `isize` (in atomics and the session); they become
/// `HWND` and `HHOOK` only for a Windows call.
fn to_hhook(handle: isize) -> HHOOK {
    HHOOK(handle as *mut c_void)
}

fn foreground_window() -> isize {
    unsafe { GetForegroundWindow() }.0 as isize
}

fn is_own_process(hwnd: isize) -> bool {
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(to_hwnd(hwnd), Some(&mut pid)) };
    pid == std::process::id()
}

/// The control with keyboard focus inside `hwnd`'s UI thread, or 0.
fn focused_control(hwnd: isize) -> isize {
    let thread_id = unsafe { GetWindowThreadProcessId(to_hwnd(hwnd), None) };
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if thread_id != 0 && unsafe { GetGUIThreadInfo(thread_id, &mut info) }.is_ok() {
        info.hwndFocus.0 as isize
    } else {
        0
    }
}

/// Follow the current foreground window, ignoring our own process. Runs
/// whenever Windows reports a focus change (see `install_input_hooks`);
/// it never changes the target locked for a recording.
pub fn track_foreground() {
    let hwnd = foreground_window();
    if hwnd != 0 && !is_own_process(hwnd) {
        TRACKED_FOCUS_HWND.store(focused_control(hwnd), Ordering::Relaxed);
        TRACKED_HWND.store(hwnd, Ordering::Relaxed);
    }
}

/// Lock the window and control the user was in for this recording.
pub fn capture_target() {
    track_foreground();
    *lock(&SESSION) = Some(new_session(TRACKED_HWND.load(Ordering::Relaxed)));
}

/// `hwnd`, the tracked window, with its focused control and no draft yet.
fn new_session(hwnd: isize) -> PasteSession {
    PasteSession {
        hwnd,
        focus_hwnd: TRACKED_FOCUS_HWND.load(Ordering::Relaxed),
        draft: String::new(),
        live_stopped: None,
        input_seen: USER_INPUT_COUNT.load(Ordering::SeqCst),
    }
}

/// Returns the executable name (without `.exe`) of the tracked foreground
/// window.
pub fn foreground_app_name() -> Option<String> {
    let hwnd = TRACKED_HWND.load(Ordering::Relaxed);
    if hwnd == 0 {
        return None;
    }
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(to_hwnd(hwnd), Some(&mut pid)) };
    (pid != 0).then(|| process_name(pid)).flatten()
}

fn process_name(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; MAX_PATH as usize];
    let mut size = MAX_PATH;
    let read = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
    };
    let _ = unsafe { CloseHandle(handle) };
    if read.is_err() || size == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..size as usize]);
    path.rsplit('\\')
        .next()
        .map(|f| f.strip_suffix(".exe").unwrap_or(f).to_string())
}

// ----- Checking the locked target before a write -----

fn key_held(vk: VIRTUAL_KEY) -> bool {
    let state = unsafe { GetAsyncKeyState(vk.0 as i32) };
    state < 0
}

/// Windows only starts the switch in `SetForegroundWindow`: for a moment no
/// window is in front, and a `SetFocus` in that moment cancels it (Chrome then
/// never comes back). So the control is focused only once the window is in
/// front, and only when the app did not focus it again by itself.
fn restore_target_focus(session: &PasteSession) {
    let _ = unsafe { SetForegroundWindow(to_hwnd(session.hwnd)) };
    let in_front = wait_until_in_front(session.hwnd);
    if in_front && focused_control(session.hwnd) != session.focus_hwnd {
        focus_control(session);
    }
    std::thread::sleep(Duration::from_millis(80));
}

/// False when another window came to the front, or none within half a second.
fn wait_until_in_front(hwnd: isize) -> bool {
    for _ in 0..50 {
        let foreground = foreground_window();
        if foreground != 0 && !is_own_process(foreground) {
            return foreground == hwnd;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn focus_control(session: &PasteSession) {
    let focus_hwnd = to_hwnd(session.focus_hwnd);
    if session.focus_hwnd == 0 || !unsafe { IsWindow(Some(focus_hwnd)) }.as_bool() {
        return;
    }
    let target_thread = unsafe { GetWindowThreadProcessId(to_hwnd(session.hwnd), None) };
    let current_thread = unsafe { GetCurrentThreadId() };
    if unsafe { AttachThreadInput(current_thread, target_thread, true) }.as_bool() {
        let _ = unsafe { SetFocus(Some(focus_hwnd)) };
        let _ = unsafe { AttachThreadInput(current_thread, target_thread, false) };
    }
}

/// The target keeps focus, or gets it back when the user only clicked
/// OpenWhisper. Focus is never taken from another app the user moved to.
fn bring_target_forward(session: &PasteSession) -> bool {
    let foreground = foreground_window();
    if foreground == session.hwnd {
        return true;
    }
    if foreground != 0 && is_own_process(foreground) {
        restore_target_focus(session);
        return foreground_window() == session.hwnd;
    }
    false
}

/// Classic Win32 edit controls mark password fields with `ES_PASSWORD`.
fn is_win32_password_edit(hwnd: isize) -> bool {
    has_style(hwnd, ES_PASSWORD) && is_win32_edit(hwnd)
}

fn has_style(hwnd: isize, style: i32) -> bool {
    hwnd != 0 && unsafe { GetWindowLongW(to_hwnd(hwnd), GWL_STYLE) } & style != 0
}

/// A classic edit control, as in Notepad.
fn is_win32_edit(hwnd: isize) -> bool {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(to_hwnd(hwnd), &mut buf) };
    if len <= 0 {
        return false;
    }
    let class = String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase();
    class == "edit" || class.starts_with("richedit")
}

/// Also returns the input count it checked against.
fn observe(session: &PasteSession) -> (Observation, u64) {
    let input_count = USER_INPUT_COUNT.load(Ordering::SeqCst);
    let target_alive =
        session.hwnd != 0 && unsafe { IsWindow(Some(to_hwnd(session.hwnd))) }.as_bool();
    let foreground_is_target = target_alive && bring_target_forward(session);
    let focus_now = if foreground_is_target {
        focused_control(session.hwnd)
    } else {
        0
    };
    let same_field = if session.focus_hwnd != 0 && focus_now != 0 {
        Some(focus_now == session.focus_hwnd)
    } else {
        None
    };
    let is_password = foreground_is_target
        && (uia::focused_element_is_password().unwrap_or(false)
            || is_win32_password_edit(focus_now));
    let observation = Observation {
        target_alive,
        foreground_is_target,
        same_field,
        is_password,
        user_input_since_write: input_count != session.input_seen,
        shortcut_modifier_held: [VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN]
            .into_iter()
            .any(key_held),
    };
    (observation, input_count)
}

/// Type one live piece of the transcript into the locked target.
pub fn type_live(text: &str) -> WriteOutcome {
    let mut guard = lock(&SESSION);
    let Some(session) = guard.as_mut() else {
        return WriteOutcome::Stopped(Blocked::NoTarget);
    };
    if let Some(blocked) = session.live_stopped {
        return WriteOutcome::Stopped(blocked);
    }
    let (observation, input_count) = observe(session);
    if let Some(blocked) = paste_target::decide_live(&observation, !session.draft.is_empty()) {
        session.live_stopped = Some(blocked);
        return WriteOutcome::Stopped(blocked);
    }
    let typed = paste_target::typeable_text(text);
    if !type_piece(session.hwnd, &typed) {
        // The draft is unknown now, so it is never deleted; the final text is
        // pasted after it.
        session.live_stopped = Some(Blocked::InputRefused);
        return WriteOutcome::Stopped(Blocked::InputRefused);
    }
    session.draft.push_str(&typed);
    // Only input from before the check is accepted; anything pressed since
    // then is seen at the next check.
    session.input_seen = input_count;
    WriteOutcome::Typed
}

/// The session for the window the user was in last, and true when that is not
/// the locked one: a live draft then stays in the window it was typed into.
fn follow_user(locked: PasteSession) -> (PasteSession, bool) {
    track_foreground();
    let last_used = TRACKED_HWND.load(Ordering::Relaxed);
    match paste_target::final_target(locked.hwnd, last_used) {
        (_, false) => (locked, false),
        (hwnd, true) => (new_session(hwnd), true),
    }
}

/// Write the final transcript and end the recording's target lock.
pub fn insert_final(text: &str) -> Result<WriteOutcome, String> {
    let Some((session, moved)) = lock(&SESSION).take().map(follow_user) else {
        return copy_instead(text, Blocked::NoTarget);
    };
    let (observation, _) = observe(&session);
    let draft_intact = session.live_stopped.is_none() && draft_reads_back(&session.draft);
    let decide =
        |seen: &Observation| paste_target::decide_final(seen, &session.draft, draft_intact, text);
    let decision = decide(&observation);
    match decision {
        FinalWrite::Replace { delete_chars } => {
            // The draft is deleted only once the final text is ready on
            // the clipboard, so a clipboard failure leaves it in place.
            let pasted = paste_with_clipboard(text, session.hwnd, moved, || {
                // The user may have moved on while the clipboard was being
                // prepared; then nothing is deleted and the text stays copied.
                let (now, _) = observe(&session);
                decide(&now) == decision && remove_draft(&session, delete_chars)
            })?;
            Ok(if pasted {
                WriteOutcome::Replaced
            } else {
                WriteOutcome::Copied(Blocked::InputRefused)
            })
        }
        FinalWrite::Paste => {
            let pasted = paste_with_clipboard(text, session.hwnd, moved, || true)?;
            Ok(if pasted {
                WriteOutcome::Pasted
            } else {
                WriteOutcome::Copied(Blocked::InputRefused)
            })
        }
        FinalWrite::KeepDraft => Ok(WriteOutcome::Kept),
        FinalWrite::Copy(blocked) => copy_instead(text, blocked),
    }
}

/// False when the text in front of the cursor can be read and is not the draft:
/// the app lost or changed letters, so deleting the draft's length would delete
/// the user's own text.
fn draft_reads_back(draft: &str) -> bool {
    let plain = |text: &str| text.replace('\u{a0}', " ");
    draft.is_empty()
        || uia::text_before_cursor(draft.chars().count())
            .is_none_or(|before| plain(&before).ends_with(&plain(draft)))
}

/// A classic edit control gets the draft selected, so the paste replaces it: it
/// can take a Ctrl+V sent right after many Backspaces as the letter v.
fn remove_draft(session: &PasteSession, delete_chars: usize) -> bool {
    release_held_ctrl();
    match writable_edit(session.hwnd) {
        Some(edit) => select_before_cursor(edit, session.draft.encode_utf16().count()),
        None => press_backspace(delete_chars),
    }
}

/// Leave the transcript on the clipboard when it cannot be inserted. Text
/// meant for a password field stays out of clipboard history.
fn copy_instead(text: &str, blocked: Blocked) -> Result<WriteOutcome, String> {
    use arboard::SetExtWindows;
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    let set = clipboard.set();
    let set = if blocked == Blocked::PasswordField {
        set.exclude_from_history().exclude_from_cloud()
    } else {
        set
    };
    set.text(text).map_err(|e| e.to_string())?;
    Ok(WriteOutcome::Copied(blocked))
}

// ----- Classic edit controls, which lose letters typed at full speed -----

/// The focused control of `hwnd` when it is a classic edit control. A read-only
/// one is left to keystrokes, which it ignores: it would obey the messages.
fn writable_edit(hwnd: isize) -> Option<isize> {
    let control = focused_control(hwnd);
    (is_win32_edit(control) && !has_style(control, ES_READONLY)).then_some(control)
}

/// Returns once the control has handled the message; false when it did not.
fn send_edit_message(edit: isize, message: u32, w_param: usize, l_param: isize) -> bool {
    let handled = unsafe {
        SendMessageTimeoutW(
            to_hwnd(edit),
            message,
            WPARAM(w_param),
            LPARAM(l_param),
            SMTO_ABORTIFHUNG,
            PASTE_HANDLED_TIMEOUT_MS,
            None,
        )
    };
    handled.0 != 0
}

fn type_piece(hwnd: isize, text: &str) -> bool {
    let Some(edit) = writable_edit(hwnd) else {
        release_held_ctrl();
        return type_unicode(text);
    };
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let can_undo = 1;
    send_edit_message(edit, EM_REPLACESEL, can_undo, wide.as_ptr() as isize)
}

/// Select the `units` UTF-16 units before the cursor; false with no such text.
fn select_before_cursor(edit: isize, units: usize) -> bool {
    let (mut start, mut end) = (0u32, 0u32);
    let read = send_edit_message(
        edit,
        EM_GETSEL,
        &raw mut start as usize,
        &raw mut end as isize,
    );
    let Some(from) = (end as usize).checked_sub(units) else {
        return false;
    };
    read && start == end && send_edit_message(edit, EM_SETSEL, from, end as isize)
}

// ----- Keystrokes -----

/// True when Windows accepted every key.
fn send_inputs(inputs: &[INPUT]) -> bool {
    if inputs.is_empty() {
        return true;
    }
    let accepted = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    accepted == inputs.len() as u32
}

/// With Ctrl+Space held for hold-to-talk, typed letters would become
/// shortcuts and Backspace would delete whole words. Release Ctrl first;
/// the keyboard hook ignores injected keys, so the gesture keeps working.
fn release_held_ctrl() {
    let inputs: Vec<INPUT> = [VK_LCONTROL, VK_RCONTROL]
        .into_iter()
        .filter(|vk| key_held(*vk))
        .map(|vk| kbd(vk, KEYEVENTF_KEYUP))
        .collect();
    send_inputs(&inputs);
}

/// Sends each key press and its release in order, at most `pairs_per_batch`
/// pairs per call; false at the first batch Windows does not fully accept.
fn send_key_presses(keys: impl Iterator<Item = (INPUT, INPUT)>, pairs_per_batch: usize) -> bool {
    let inputs: Vec<INPUT> = keys.flat_map(|(down, up)| [down, up]).collect();
    inputs.chunks(pairs_per_batch * 2).all(send_inputs)
}

fn type_unicode(text: &str) -> bool {
    send_key_presses(
        text.encode_utf16().map(|unit| {
            (
                unicode_key(unit, KEY_DOWN),
                unicode_key(unit, KEYEVENTF_KEYUP),
            )
        }),
        64,
    )
}

fn press_backspace(count: usize) -> bool {
    send_key_presses(
        std::iter::repeat_n(
            (kbd(VK_BACK, KEY_DOWN), kbd(VK_BACK, KEYEVENTF_KEYUP)),
            count,
        ),
        128,
    )
}

fn paste_shortcut() -> bool {
    send_inputs(&[
        kbd(VK_CONTROL, KEY_DOWN),
        kbd(VK_V, KEY_DOWN),
        kbd(VK_V, KEYEVENTF_KEYUP),
        kbd(VK_CONTROL, KEYEVENTF_KEYUP),
    ])
}

// ----- Clipboard paste that puts the user's clipboard back -----

/// Paste `text` with Ctrl+V, then restore what the user had copied,
/// unless `keep_text` or something else changed the clipboard in the meantime.
/// `before_paste` runs once `text` is on the clipboard. Returns false,
/// leaving `text` on the clipboard, when `before_paste` or Windows refused
/// the keys, or the target did not handle them in time.
fn paste_with_clipboard(
    text: &str,
    target: isize,
    keep_text: bool,
    before_paste: impl FnOnce() -> bool,
) -> Result<bool, String> {
    let saved = {
        let _open = clipboard_win::Clipboard::new_attempts(CLIPBOARD_OPEN_ATTEMPTS)
            .map_err(|e| format!("Could not open the clipboard: {e}"))?;
        let saved = save_clipboard();
        clipboard_win::raw::set_string(text)
            .map_err(|e| format!("Could not set the clipboard: {e}"))?;
        mark_clipboard_item(&[
            "ExcludeClipboardContentFromMonitorProcessing",
            "CanIncludeInClipboardHistory",
            "CanUploadToCloudClipboard",
            PASTED_ITEM_FORMAT,
        ]);
        saved
    };
    if !before_paste() || !paste_shortcut() {
        return Ok(false);
    }
    if !wait_until_pasted(target) {
        // The target may still paste later; it must find the transcript.
        return Ok(false);
    }
    if !keep_text {
        restore_clipboard_if_unchanged(&saved);
    }
    Ok(true)
}

/// Puts `saved` back unless something was copied since our item.
fn restore_clipboard_if_unchanged(saved: &[(u32, Vec<u8>)]) {
    if let Ok(_open) = clipboard_win::Clipboard::new_attempts(CLIPBOARD_OPEN_ATTEMPTS) {
        // Checked while the clipboard is open, so no other app can copy
        // between this check and the restore.
        let ours = clipboard_win::register_format(PASTED_ITEM_FORMAT);
        if ours.is_some_and(|format| clipboard_win::raw::is_format_avail(format.get())) {
            restore_clipboard(saved);
        }
    }
}

/// False when the target did not handle its waiting input in time.
fn wait_until_pasted(target: isize) -> bool {
    std::thread::sleep(Duration::from_millis(50));
    let mut result = 0usize;
    let handled = unsafe {
        SendMessageTimeoutW(
            to_hwnd(target),
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            PASTE_HANDLED_TIMEOUT_MS,
            Some(&mut result),
        )
    };
    std::thread::sleep(PASTE_SETTLE);
    handled.0 != 0
}

/// Clipboard formats whose data is plain memory. Bitmaps, metafiles and
/// palettes are GDI handles (their DIB forms are kept), and private
/// formats hold handles only their owner understands.
fn is_memory_format(format: u32) -> bool {
    let handle_formats = [
        CF_BITMAP,
        CF_METAFILEPICT,
        CF_PALETTE,
        CF_ENHMETAFILE,
        CF_OWNERDISPLAY,
        CF_DSPBITMAP,
        CF_DSPMETAFILEPICT,
        CF_DSPENHMETAFILE,
    ];
    let private_formats = u32::from(CF_PRIVATEFIRST.0)..=u32::from(CF_GDIOBJLAST.0);
    !handle_formats.iter().any(|cf| u32::from(cf.0) == format) && !private_formats.contains(&format)
}

/// Requires the clipboard to be open.
fn save_clipboard() -> Vec<(u32, Vec<u8>)> {
    clipboard_win::raw::EnumFormats::new()
        .filter(|format| is_memory_format(*format))
        .filter_map(|format| {
            let mut data = Vec::new();
            clipboard_win::raw::get_vec(format, &mut data)
                .ok()
                .map(|_| (format, data))
        })
        .collect()
}

/// Requires the clipboard to be open. The restored copy is already in
/// clipboard history, so it is not added again.
fn restore_clipboard(saved: &[(u32, Vec<u8>)]) {
    let _ = clipboard_win::raw::empty();
    for (format, data) in saved {
        let _ = clipboard_win::raw::set_without_clear(*format, data);
    }
    mark_clipboard_item(&["CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"]);
}

/// Windows reads these registered formats, set to a DWORD of 0, as
/// "do not keep this item". Requires the clipboard to be open.
fn mark_clipboard_item(format_names: &[&str]) {
    for name in format_names {
        if let Some(format) = clipboard_win::register_format(name) {
            let _ = clipboard_win::raw::set_without_clear(format.get(), &0u32.to_ne_bytes());
        }
    }
}

// ----- Low-level keyboard and mouse hooks -----

fn note_user_input() {
    let foreground = foreground_window();
    if foreground == 0 || !is_own_process(foreground) {
        USER_INPUT_COUNT.fetch_add(1, Ordering::SeqCst);
    }
}

// The hook procs must stay extremely small to avoid Windows timing them
// out. They only flip atomics, send shortcuts to the dispatcher and swallow
// Space while the Ctrl+Space gesture is active.
unsafe extern "system" fn ll_keyboard_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code >= 0 {
        let info = &*(l_param.0 as *const KBDLLHOOKSTRUCT);

        if !info.flags.contains(LLKHF_INJECTED) {
            let msg = w_param.0 as u32;
            // Virtual-key codes are 1 to 254.
            let vk = VIRTUAL_KEY(info.vkCode as u16);
            // A low-level hook only sees key-down and key-up messages.
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;

            match vk {
                VK_CONTROL | VK_LCONTROL | VK_RCONTROL => CTRL_SPACE.ctrl_changed(down),
                VK_SPACE => {
                    // Windows has no Ctrl on the event: only the hook's own record.
                    if CTRL_SPACE.space_key(down, false) {
                        return LRESULT(1);
                    }
                }
                _ => {}
            }

            // Ctrl and Shift alone never move the cursor; every other key
            // (including Space typed without Ctrl) may.
            let modifier_only = matches!(
                vk,
                VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_SHIFT | VK_LSHIFT | VK_RSHIFT
            );
            if down && !modifier_only {
                note_user_input();
            }
        }
    }
    CallNextHookEx(
        Some(to_hhook(HOOK_HANDLE.load(Ordering::Relaxed))),
        n_code,
        w_param,
        l_param,
    )
}

unsafe extern "system" fn ll_mouse_proc(n_code: i32, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    // Every cursor move passes through here: only find its monitor and wake
    // the pill's follower when that changes, so the hook stays fast.
    if n_code >= 0 && w_param.0 as u32 == WM_MOUSEMOVE {
        let info = &*(l_param.0 as *const MSLLHOOKSTRUCT);
        let monitor = overlay_positioner::monitor_at(info.pt.x, info.pt.y);
        if cursor_entered_new_monitor(&LAST_CURSOR_MONITOR, monitor) {
            if let Some(wake) = MONITOR_WAKE.get() {
                let _ = wake.send(());
            }
        }
    }
    if n_code >= 0
        && matches!(
            w_param.0 as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        let info = &*(l_param.0 as *const MSLLHOOKSTRUCT);
        // Clicks on the OpenWhisper pill do not move the target's cursor.
        if info.flags & LLMHF_INJECTED == 0 {
            let clicked = WindowFromPoint(info.pt).0 as isize;
            if clicked == 0 || !is_own_process(clicked) {
                USER_INPUT_COUNT.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
    CallNextHookEx(
        Some(to_hhook(MOUSE_HOOK_HANDLE.load(Ordering::Relaxed))),
        n_code,
        w_param,
        l_param,
    )
}

/// Windows calls this on this thread's message pump whenever another
/// program's window comes to the front or a control in it takes focus.
unsafe extern "system" fn focus_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    track_foreground();
}

/// Installs the low-level keyboard and mouse hooks and the focus-change
/// hooks, then runs a blocking message pump. Ctrl and Space go to
/// `CTRL_SPACE`, and `monitor_wake` is signalled whenever the cursor enters
/// another monitor. Blocks forever — must be called from a dedicated thread.
pub fn install_input_hooks(monitor_wake: Sender<()>) {
    let _ = MONITOR_WAKE.set(monitor_wake);
    let h_mod = unsafe { GetModuleHandleW(PCWSTR::null()) }
        .ok()
        .map(HINSTANCE::from);
    // A hook that failed is stored as 0, which CallNextHookEx accepts.
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), h_mod, 0) };
    HOOK_HANDLE.store(hook.map_or(0, |h| h.0 as isize), Ordering::Relaxed);
    let mouse_hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), h_mod, 0) };
    MOUSE_HOOK_HANDLE.store(mouse_hook.map_or(0, |h| h.0 as isize), Ordering::Relaxed);
    for event in [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_FOCUS] {
        unsafe {
            SetWinEventHook(
                event,
                event,
                None,
                Some(focus_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
    }
    track_foreground();

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {}
}

fn kbd(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

/// A keystroke that types one UTF-16 code unit, whatever the keyboard layout.
fn unicode_key(unit: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wScan: unit,
                dwFlags: KEYEVENTF_UNICODE | flags,
                ..Default::default()
            },
        },
    }
}

/// Windows UI Automation: the only way to see that a browser or modern
/// app field is a password field.
///
/// Each thread that writes keeps one COM setup and one automation client for
/// its whole life (`automation_client` has the reuse rules); the focused
/// element and its password flag are still read again on every write.
mod uia {
    use openwhisper_core::automation_client::ReusedClient;
    use std::cell::RefCell;
    use windows::core::Result;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement,
        IUIAutomationTextPattern, TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start,
        TextUnit_Character, UIA_TextPatternId,
    };

    /// A hung target app must not stall dictation.
    const UIA_TIMEOUT_MS: u32 = 1000;

    /// COM joined once by this thread, and left when the thread ends.
    struct ComThread {
        joined: bool,
    }

    impl ComThread {
        fn join() -> Self {
            // A thread already initialised in another mode can still use
            // UIA; that call failed, so it is not balanced on exit.
            let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            Self { joined }
        }
    }

    impl Drop for ComThread {
        fn drop(&mut self) {
            if self.joined {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct Context {
        // Fields drop in order: the client is released before COM is left.
        automation: ReusedClient<IUIAutomation, fn() -> Option<IUIAutomation>>,
        _com: ComThread,
    }

    thread_local! {
        static CONTEXT: RefCell<Context> = RefCell::new(Context {
            _com: ComThread::join(),
            automation: ReusedClient::new(create_automation),
        });
    }

    fn create_automation() -> Option<IUIAutomation> {
        unsafe {
            if let Ok(automation) =
                CoCreateInstance::<_, IUIAutomation2>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
            {
                let _ = automation.SetConnectionTimeout(UIA_TIMEOUT_MS);
                let _ = automation.SetTransactionTimeout(UIA_TIMEOUT_MS);
                return Some(automation.into());
            }
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
        }
    }

    /// What `read` finds in the focused element; `None` when it cannot tell.
    fn focused_element<T>(read: impl Fn(&IUIAutomationElement) -> Result<T>) -> Option<T> {
        CONTEXT
            .try_with(|context| {
                context.borrow_mut().automation.query(|automation| {
                    unsafe { automation.GetFocusedElement() }
                        .and_then(|element| read(&element))
                        .map_err(|e| e.code().0)
                })
            })
            .ok()
            .flatten()
    }

    pub fn focused_element_is_password() -> Option<bool> {
        focused_element(|element| {
            unsafe { element.CurrentIsPassword() }.map(|value| value.as_bool())
        })
    }

    /// The `count` characters before the cursor, or a few more where the app
    /// counts several as one.
    pub fn text_before_cursor(count: usize) -> Option<String> {
        focused_element(|element| unsafe {
            let pattern: IUIAutomationTextPattern =
                element.GetCurrentPatternAs(UIA_TextPatternId)?;
            let range = pattern.GetSelection()?.GetElement(0)?;
            range.MoveEndpointByRange(
                TextPatternRangeEndpoint_Start,
                &range.Clone()?,
                TextPatternRangeEndpoint_End,
            )?;
            range.MoveEndpointByUnit(
                TextPatternRangeEndpoint_Start,
                TextUnit_Character,
                -(count as i32),
            )?;
            Ok(range.GetText(-1)?.to_string())
        })
    }
}
