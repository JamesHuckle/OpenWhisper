//! Writes dictated text into the app focused when recording began (macOS).
//!
//! The same calls as the Windows `text_inserter.rs`, so `lib.rs` uses either
//! one as `text_inserter`. A Quartz event tap sees Ctrl+Space anywhere and
//! reports it to the gesture shared with Windows (`CTRL_SPACE`). When a
//! recording starts, `capture_target` locks the frontmost app. The final text
//! goes in through the clipboard and Cmd+V, and the clipboard's earlier
//! contents are put back unless something else was copied meanwhile.
//!
//! Live typing of partial text is not done on macOS yet: `type_live` reports
//! `Unsupported`, so the whole transcript is pasted once, at the end.
//!
//! A second, listen-only tap sees the cursor move and wakes the pill's
//! follower when it enters another screen (`follow_cursor_monitor` in
//! `mac_overlay_positioner.rs`), as Windows' mouse hook does. It can only watch, so a mouse move
//! never waits on OpenWhisper.
//!
//! macOS asks once for Accessibility access (System Settings > Privacy &
//! Security > Accessibility > OpenWhisper): until then Ctrl+Space does
//! nothing and the text is left on the clipboard.

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSPasteboard, NSPasteboardItem, NSPasteboardType,
    NSPasteboardTypeString, NSPasteboardWriting, NSRunningApplication,
};
use objc2_foundation::{NSArray, NSData, NSString};
use openwhisper_core::ctrl_space_shortcut::CTRL_SPACE;
use openwhisper_core::log_line;
use openwhisper_core::overlay_geometry::cursor_entered_new_monitor;
use openwhisper_core::paste_target::{self, Blocked, FinalWrite, Observation, WriteOutcome};
use openwhisper_core::sync::lock;
use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicIsize, AtomicPtr, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// The target reads the clipboard when it handles Cmd+V, a moment later.
const PASTE_SETTLE: Duration = Duration::from_millis(500);
/// Time for the target app to come forward before Cmd+V.
const ACTIVATE_SETTLE: Duration = Duration::from_millis(150);

// ----- Quartz and HIToolbox calls (stable C interfaces) -----

type CGEventRef = *mut c_void;
type CFMachPortRef = *mut c_void;
type CFRunLoopSourceRef = *mut c_void;
type CFRunLoopRef = *mut c_void;
type CFStringRef = *const c_void;
#[repr(C)]
struct CGPoint {
    x: f64,
    y: f64,
}
type CGEventTapCallBack = extern "C" fn(
    proxy: *mut c_void,
    kind: u32,
    event: CGEventRef,
    info: *mut c_void,
) -> CGEventRef;

const SESSION_EVENT_TAP: u32 = 1;
const HEAD_INSERT_EVENT_TAP: u32 = 0;
const TAP_OPTION_DEFAULT: u32 = 0;
const TAP_OPTION_LISTEN_ONLY: u32 = 1;
const HID_EVENT_TAP: u32 = 0;
const EVENT_KEY_DOWN: u32 = 10;
const EVENT_KEY_UP: u32 = 11;
const EVENT_FLAGS_CHANGED: u32 = 12;
// IOLLEvent.h: NX_MOUSEMOVED and the left, right and other mouse drags.
const EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const EVENT_MOUSE_MOVED: u32 = 5;
const EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
const EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;
const EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
const FIELD_KEYCODE: u32 = 9;
const FIELD_SOURCE_UNIX_PROCESS_ID: u32 = 41;
const FLAG_CONTROL: u64 = 0x0004_0000;
const FLAG_ALTERNATE: u64 = 0x0008_0000;
const FLAG_COMMAND: u64 = 0x0010_0000;
const KEY_SPACE: i64 = 49;
const KEY_V: u16 = 9;
const COMBINED_SESSION_STATE: i32 = 0;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: CGEventTapCallBack,
        info: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventGetFlags(event: CGEventRef) -> u64;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGGetDisplaysWithPoint(point: CGPoint, max: u32, displays: *mut u32, count: *mut u32)
        -> i32;
    fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> CGEventRef;
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGEventSourceFlagsState(state: i32) -> u64;
    fn CGPreflightPostEventAccess() -> bool;
    fn CGRequestPostEventAccess() -> bool;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopCommonModes: CFStringRef;
    fn CFMachPortCreateRunLoopSource(
        allocator: *const c_void,
        port: CFMachPortRef,
        order: isize,
    ) -> CFRunLoopSourceRef;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopAddSource(run_loop: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRun();
    fn CFRelease(object: *const c_void);
}

#[repr(C)]
#[derive(Default)]
struct ProcessSerialNumber {
    high: u32,
    low: u32,
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn GetFrontProcess(process: *mut ProcessSerialNumber) -> i16;
    fn GetProcessPID(process: *const ProcessSerialNumber, pid: *mut i32) -> i32;
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    /// On while a password field (or a terminal's secure entry) has focus.
    fn IsSecureEventInputEnabled() -> u8;
}

// ----- State -----

static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static MOUSE_TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// Woken when the cursor enters another screen (the pill's follower).
static MONITOR_WAKE: OnceLock<Sender<()>> = OnceLock::new();
/// The display the cursor was last on (0: none yet, or between displays).
static LAST_CURSOR_MONITOR: AtomicIsize = AtomicIsize::new(0);
/// The last frontmost app that is not OpenWhisper, as a process id (0: none).
static TRACKED_PID: AtomicI32 = AtomicI32::new(0);
/// The app locked for the current recording.
static SESSION: Mutex<Option<i32>> = Mutex::new(None);

/// The frontmost app's process id (0: unknown), asked of macOS each time, on
/// any thread. NSWorkspace's `frontmostApplication` often still names the
/// previous app seconds after a switch, unless the app also observes
/// NSWorkspace's activation notification.
fn frontmost_pid() -> i32 {
    let mut process = ProcessSerialNumber::default();
    let mut pid = 0;
    let found =
        unsafe { GetFrontProcess(&mut process) == 0 && GetProcessPID(&process, &mut pid) == 0 };
    if found {
        pid
    } else {
        0
    }
}

fn own_pid() -> i32 {
    std::process::id() as i32
}

fn running_app(pid: i32) -> Option<objc2::rc::Retained<NSRunningApplication>> {
    #[allow(unused_unsafe)]
    unsafe {
        NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
    }
}

/// Follow the frontmost app, ignoring OpenWhisper itself.
pub fn track_foreground() {
    let pid = frontmost_pid();
    if pid != 0 && pid != own_pid() {
        TRACKED_PID.store(pid, Ordering::Relaxed);
    }
}

/// Lock the app the user was in for this recording.
pub fn capture_target() {
    track_foreground();
    *lock(&SESSION) = Some(TRACKED_PID.load(Ordering::Relaxed));
}

/// The tracked app's name, such as "Safari", refreshed first: macOS has no
/// app-switch hook, so without this the menu names the app last dictated in.
pub fn foreground_app_name() -> Option<String> {
    track_foreground();
    let app = running_app(TRACKED_PID.load(Ordering::Relaxed))?;
    #[allow(unused_unsafe)]
    let name = unsafe { app.localizedName() }?;
    Some(name.to_string())
}

// ----- Checking the locked target before a write -----

/// Brings the target back when the user only clicked OpenWhisper; never takes
/// focus from another app the user moved to.
fn bring_target_forward(pid: i32) -> bool {
    let front = frontmost_pid();
    if front == pid {
        return true;
    }
    if front == own_pid() {
        if let Some(app) = running_app(pid) {
            #[allow(unused_unsafe)]
            unsafe {
                app.activateWithOptions(NSApplicationActivationOptions::empty())
            };
            std::thread::sleep(ACTIVATE_SETTLE);
        }
        return frontmost_pid() == pid;
    }
    false
}

fn observe(pid: i32) -> Observation {
    let target_alive = pid != 0 && running_app(pid).is_some();
    let foreground_is_target = target_alive && bring_target_forward(pid);
    let held = unsafe { CGEventSourceFlagsState(COMBINED_SESSION_STATE) };
    Observation {
        target_alive,
        foreground_is_target,
        same_field: None,
        is_password: foreground_is_target && unsafe { IsSecureEventInputEnabled() } != 0,
        user_input_since_write: false,
        shortcut_modifier_held: held & (FLAG_COMMAND | FLAG_ALTERNATE) != 0,
    }
}

/// Live pieces are not typed on macOS yet; the final text is pasted.
pub fn type_live(_text: &str) -> WriteOutcome {
    WriteOutcome::Stopped(Blocked::Unsupported)
}

/// Write the final transcript and end the recording's target lock.
pub fn insert_final(text: &str) -> Result<WriteOutcome, String> {
    let Some(locked) = lock(&SESSION).take() else {
        return copy_instead(text, Blocked::NoTarget);
    };
    track_foreground();
    let (pid, moved) = paste_target::final_target(locked, TRACKED_PID.load(Ordering::Relaxed));
    match paste_target::decide_final(&observe(pid), "", true, text) {
        FinalWrite::Copy(blocked) => copy_instead(text, blocked),
        FinalWrite::KeepDraft => Ok(WriteOutcome::Kept),
        // No draft is typed on macOS, so the final text is always pasted.
        FinalWrite::Paste | FinalWrite::Replace { .. } => paste_with_clipboard(text, pid, moved),
    }
}

fn copy_instead(text: &str, blocked: Blocked) -> Result<WriteOutcome, String> {
    put_text_on_pasteboard(&NSPasteboard::generalPasteboard(), text)?;
    Ok(WriteOutcome::Copied(blocked))
}

/// Takes the clipboard and puts `text` on it. Returns the change count from
/// taking it: a different count later means something else was copied since.
fn put_text_on_pasteboard(pasteboard: &NSPasteboard, text: &str) -> Result<isize, String> {
    let ours = pasteboard.clearContents();
    // Fails when another app took the clipboard after clearContents.
    if pasteboard.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString }) {
        Ok(ours)
    } else {
        Err("could not put the transcript on the clipboard".into())
    }
}

/// Puts `text` on the clipboard, presses Cmd+V, then puts back everything
/// that was on the clipboard, unless `keep_text` or something else was copied
/// meanwhile.
/// Without Accessibility access, when the user left the target app or entered
/// a password field, or when Cmd+V cannot be made, the text stays on the
/// clipboard. Something copied before Cmd+V is kept and nothing is pasted.
fn paste_with_clipboard(text: &str, pid: i32, keep_text: bool) -> Result<WriteOutcome, String> {
    if !unsafe { CGPreflightPostEventAccess() } {
        log_line!(
            "paste",
            "no Accessibility access: text left on the clipboard"
        );
        return copy_instead(text, Blocked::InputRefused);
    }
    let pasteboard = NSPasteboard::generalPasteboard();
    let saved = save_pasteboard(&pasteboard);
    let ours = put_text_on_pasteboard(&pasteboard, text)?;
    // The user may have moved on while the clipboard was being prepared.
    if frontmost_pid() != pid {
        return Ok(WriteOutcome::Copied(Blocked::WindowChanged));
    }
    if unsafe { IsSecureEventInputEnabled() } != 0 {
        return Ok(WriteOutcome::Copied(Blocked::PasswordField));
    }
    // Cmd+V would paste what was copied instead of the transcript.
    if pasteboard.changeCount() != ours {
        return Err("something else was copied before the transcript could be pasted".into());
    }
    if !press_command_v() {
        log_line!(
            "paste",
            "could not make the Cmd+V key events: text left on the clipboard"
        );
        return Ok(WriteOutcome::Copied(Blocked::InputRefused));
    }
    // Both key events were sent; the target reads the clipboard later, so a
    // copy in the meantime can still be pasted instead.
    std::thread::sleep(PASTE_SETTLE);
    if let Some(saved) = saved.filter(|_| !keep_text) {
        if pasteboard.changeCount() == ours {
            restore_pasteboard(&pasteboard, &saved);
        }
    }
    Ok(WriteOutcome::Pasted)
}

/// Each pasteboard item's types and their data.
type SavedPasteboard = Vec<Vec<(Retained<NSPasteboardType>, Retained<NSData>)>>;

/// Every item on the pasteboard in every type it offers, such as an image
/// with its file name; None when the pasteboard cannot be read.
fn save_pasteboard(pasteboard: &NSPasteboard) -> Option<SavedPasteboard> {
    autoreleasepool(|_| {
        let items = pasteboard.pasteboardItems()?;
        let saved = items
            .iter()
            .map(|item| {
                item.types()
                    .iter()
                    .filter_map(|kind| item.dataForType(&kind).map(|data| (kind, data)))
                    .collect()
            })
            .collect();
        Some(saved)
    })
}

fn restore_pasteboard(pasteboard: &NSPasteboard, saved: &SavedPasteboard) {
    autoreleasepool(|_| {
        let items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = saved
            .iter()
            .map(|entries| {
                let item = NSPasteboardItem::new();
                for (kind, data) in entries {
                    item.setData_forType(data, kind);
                }
                ProtocolObject::from_retained(item)
            })
            .collect();
        pasteboard.clearContents();
        if !pasteboard.writeObjects(&NSArray::from_retained_slice(&items)) {
            log_line!("paste", "could not put the earlier clipboard back");
        }
    })
}

/// Sends Cmd+V; false, sending nothing, when either key event cannot be made.
/// The press carries only Command, even while the user still holds Ctrl. The
/// release carries nothing: macOS takes the last event's flags as the keys
/// still held, and a held Command makes the next insert copy instead of paste.
fn press_command_v() -> bool {
    let events = [(true, FLAG_COMMAND), (false, 0)].map(|(down, flags)| unsafe {
        let event = CGEventCreateKeyboardEvent(std::ptr::null(), KEY_V, down);
        if !event.is_null() {
            CGEventSetFlags(event, flags);
        }
        event
    });
    let made = events.iter().all(|event| !event.is_null());
    for event in events.into_iter().filter(|event| !event.is_null()) {
        unsafe {
            if made {
                CGEventPost(HID_EVENT_TAP, event);
            }
            CFRelease(event);
        }
    }
    made
}

// ----- The event tap -----

/// Stays small: flips atomics, sends shortcuts and swallows Space while the
/// Ctrl+Space gesture is active. Returning null drops the event.
extern "C" fn tap_callback(
    _proxy: *mut c_void,
    kind: u32,
    event: CGEventRef,
    _info: *mut c_void,
) -> CGEventRef {
    if reenable_if_disabled(&TAP, kind, "Ctrl+Space") {
        return event;
    }
    // Our own Cmd+V is not the user's input.
    if unsafe { CGEventGetIntegerValueField(event, FIELD_SOURCE_UNIX_PROCESS_ID) }
        == own_pid() as i64
    {
        return event;
    }
    let ctrl = unsafe { CGEventGetFlags(event) } & FLAG_CONTROL != 0;
    match kind {
        EVENT_FLAGS_CHANGED => CTRL_SPACE.ctrl_changed(ctrl),
        EVENT_KEY_DOWN | EVENT_KEY_UP
            if unsafe { CGEventGetIntegerValueField(event, FIELD_KEYCODE) } == KEY_SPACE =>
        {
            if CTRL_SPACE.space_key(kind == EVENT_KEY_DOWN, ctrl) {
                return std::ptr::null_mut();
            }
        }
        _ => {}
    }
    event
}

/// Turns a tap macOS switched off back on; true when `kind` said it was off.
fn reenable_if_disabled(tap: &AtomicPtr<c_void>, kind: u32, name: &str) -> bool {
    if kind != EVENT_TAP_DISABLED_BY_TIMEOUT && kind != EVENT_TAP_DISABLED_BY_USER_INPUT {
        return false;
    }
    log_line!(
        "shortcut",
        "{name} tap disabled by macOS (kind={kind:#x}): turning it back on"
    );
    let tap = tap.load(Ordering::Relaxed);
    if !tap.is_null() {
        unsafe { CGEventTapEnable(tap, true) };
    }
    true
}

/// Sees every click and cursor move. A move finds its display and wakes the
/// pill's follower only when that changes, so it stays cheap. Listen-only:
/// never delays or changes the event.
extern "C" fn mouse_tap_callback(
    _proxy: *mut c_void,
    kind: u32,
    event: CGEventRef,
    _info: *mut c_void,
) -> CGEventRef {
    if reenable_if_disabled(&MOUSE_TAP, kind, "cursor") {
        return event;
    }
    if kind == EVENT_LEFT_MOUSE_DOWN {
        // The app in front before this click takes effect: a click on the pill
        // to stop still knows which app the user was in.
        track_foreground();
        return event;
    }
    let (mut display, mut count) = (0u32, 0u32);
    unsafe { CGGetDisplaysWithPoint(CGEventGetLocation(event), 1, &mut display, &mut count) };
    let monitor = if count > 0 { display as isize } else { 0 };
    if cursor_entered_new_monitor(&LAST_CURSOR_MONITOR, monitor) {
        if let Some(wake) = MONITOR_WAKE.get() {
            let _ = wake.send(());
        }
    }
    event
}

/// Adds the listen-only cursor tap to the current thread's run loop. Without
/// it the follower still checks every 5 s.
unsafe fn install_cursor_tap() {
    let mask = (1u64 << EVENT_LEFT_MOUSE_DOWN)
        | (1u64 << EVENT_MOUSE_MOVED)
        | (1u64 << EVENT_LEFT_MOUSE_DRAGGED)
        | (1u64 << EVENT_RIGHT_MOUSE_DRAGGED)
        | (1u64 << EVENT_OTHER_MOUSE_DRAGGED);
    let tap = CGEventTapCreate(
        SESSION_EVENT_TAP,
        HEAD_INSERT_EVENT_TAP,
        TAP_OPTION_LISTEN_ONLY,
        mask,
        mouse_tap_callback,
        std::ptr::null_mut(),
    );
    if tap.is_null() {
        log_line!(
            "shortcut",
            "cursor tap refused: the pill checks the cursor's screen every 5 s"
        );
        return;
    }
    MOUSE_TAP.store(tap, Ordering::Relaxed);
    let source = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
    CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopCommonModes);
    CGEventTapEnable(tap, true);
    log_line!("shortcut", "cursor event tap running");
}

/// How often the tap is tried again while macOS has not allowed it yet.
const TAP_RETRY: Duration = Duration::from_secs(2);

/// Installs the event tap and runs its run loop. Ctrl and Space go to
/// `CTRL_SPACE`; `monitor_wake` is signalled whenever the cursor enters
/// another screen. Blocks forever: call it from a dedicated thread.
pub fn install_input_hooks(monitor_wake: Sender<()>) {
    let _ = MONITOR_WAKE.set(monitor_wake);
    // Shows macOS's Accessibility prompt the first time.
    if !unsafe { CGRequestPostEventAccess() } {
        log_line!(
            "shortcut",
            "waiting for Accessibility access: System Settings > Privacy & Security > Accessibility > OpenWhisper"
        );
    }
    let mask = (1u64 << EVENT_KEY_DOWN) | (1u64 << EVENT_KEY_UP) | (1u64 << EVENT_FLAGS_CHANGED);
    // macOS refuses the tap until the user allows OpenWhisper; Ctrl+Space then
    // starts working within TAP_RETRY, with no restart. When Accessibility is
    // on and the tap is still refused, macOS also wants Input Monitoring.
    let mut asked_input_monitoring = false;
    let mut logged_access: Option<(bool, bool)> = None;
    let tap = loop {
        let access = unsafe { (CGPreflightPostEventAccess(), CGPreflightListenEventAccess()) };
        if logged_access != Some(access) {
            log_line!(
                "shortcut",
                "access: Accessibility={} Input Monitoring={}",
                access.0,
                access.1
            );
            logged_access = Some(access);
        }
        let tap = unsafe {
            CGEventTapCreate(
                SESSION_EVENT_TAP,
                HEAD_INSERT_EVENT_TAP,
                TAP_OPTION_DEFAULT,
                mask,
                tap_callback,
                std::ptr::null_mut(),
            )
        };
        if !tap.is_null() {
            break tap;
        }
        if access.0 && !access.1 && !asked_input_monitoring {
            log_line!(
                "shortcut",
                "tap refused with Accessibility on: asking for Input Monitoring"
            );
            unsafe { CGRequestListenEventAccess() };
            asked_input_monitoring = true;
        }
        std::thread::sleep(TAP_RETRY);
    };
    TAP.store(tap, Ordering::Relaxed);
    unsafe {
        let source = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
        CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);
        log_line!("shortcut", "Ctrl+Space event tap running");
        install_cursor_tap();
        CFRunLoopRun();
    }
}
