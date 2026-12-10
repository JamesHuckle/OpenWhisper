//! Writes dictated text into the app focused when recording began (macOS).
//!
//! The same calls as the Windows `text_inserter.rs`, so `lib.rs` uses either
//! one as `text_inserter`. A Quartz event tap sees Ctrl+Space anywhere and
//! turns it into the same `Shortcut`s. When a recording starts,
//! `capture_target` locks the frontmost app. The final text goes in through
//! the clipboard and Cmd+V, and the clipboard's earlier contents are put back.
//!
//! Live typing of partial text is not done on macOS yet: `type_live` reports
//! `Unsupported`, so the whole transcript is pasted once, at the end.
//!
//! macOS asks once for Accessibility access (System Settings > Privacy &
//! Security > Accessibility > OpenWhisper): until then Ctrl+Space does
//! nothing and the text is left on the clipboard.

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSPasteboard, NSPasteboardItem, NSPasteboardType,
    NSPasteboardWriting, NSRunningApplication, NSWorkspace,
};
use objc2_foundation::{NSArray, NSData};
use openwhisper_core::paste_target::{self, Blocked, FinalWrite, Observation, WriteOutcome};
use openwhisper_core::sync::lock;
use openwhisper_core::log_line;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// A Ctrl+Space action seen by the event tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    /// Ctrl+Space went down with hold-to-talk on.
    HoldStart,
    /// The held Space (`by_space`) or Ctrl was released.
    HoldStop { by_space: bool },
    /// Ctrl+Space went down with hold-to-talk off.
    Toggle,
}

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
type CGEventTapCallBack =
    extern "C" fn(proxy: *mut c_void, kind: u32, event: CGEventRef, info: *mut c_void) -> CGEventRef;

const SESSION_EVENT_TAP: u32 = 1;
const HEAD_INSERT_EVENT_TAP: u32 = 0;
const TAP_OPTION_DEFAULT: u32 = 0;
const HID_EVENT_TAP: u32 = 0;
const EVENT_KEY_DOWN: u32 = 10;
const EVENT_KEY_UP: u32 = 11;
const EVENT_FLAGS_CHANGED: u32 = 12;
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

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    /// On while a password field (or a terminal's secure entry) has focus.
    fn IsSecureEventInputEnabled() -> u8;
}

// ----- State -----

static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static CTRL_HELD: AtomicBool = AtomicBool::new(false);
static HOLD_TO_TALK_ENABLED: AtomicBool = AtomicBool::new(true);
static PRESS_TO_TALK_ACTIVE: AtomicBool = AtomicBool::new(false);
static SPACE_SWALLOWED: AtomicBool = AtomicBool::new(false);
static SHORTCUTS: OnceLock<Sender<Shortcut>> = OnceLock::new();
/// The last frontmost app that is not OpenWhisper, as a process id (0: none).
static TRACKED_PID: AtomicI32 = AtomicI32::new(0);
/// The app locked for the current recording.
static SESSION: Mutex<Option<i32>> = Mutex::new(None);

fn frontmost_pid() -> i32 {
    #[allow(unused_unsafe)]
    unsafe {
        NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map_or(0, |app| app.processIdentifier())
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

/// The tracked app's name, such as "Safari".
pub fn foreground_app_name() -> Option<String> {
    let app = running_app(TRACKED_PID.load(Ordering::Relaxed))?;
    #[allow(unused_unsafe)]
    let name = unsafe { app.localizedName() }?;
    Some(name.to_string())
}

pub fn set_hold_to_talk_enabled(enabled: bool) {
    HOLD_TO_TALK_ENABLED.store(enabled, Ordering::SeqCst);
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
    let Some(pid) = lock(&SESSION).take() else {
        return copy_instead(text, Blocked::NoTarget);
    };
    match paste_target::decide_final(&observe(pid), "", true, text) {
        FinalWrite::Copy(blocked) => copy_instead(text, blocked),
        FinalWrite::KeepDraft => Ok(WriteOutcome::Kept),
        // No draft is typed on macOS, so the final text is always pasted.
        FinalWrite::Paste | FinalWrite::Replace { .. } => paste_restoring_clipboard(text, pid),
    }
}

fn copy_instead(text: &str, blocked: Blocked) -> Result<WriteOutcome, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    clipboard.set_text(text).map_err(|e| e.to_string())?;
    Ok(WriteOutcome::Copied(blocked))
}

/// Puts `text` on the clipboard, presses Cmd+V, then puts back everything
/// that was on the clipboard, unless something else was copied meanwhile.
/// Without Accessibility access, or when the user left the target app or
/// entered a password field, the text stays on the clipboard.
fn paste_restoring_clipboard(text: &str, pid: i32) -> Result<WriteOutcome, String> {
    if !unsafe { CGPreflightPostEventAccess() } {
        log_line!("paste", "no Accessibility access: text left on the clipboard");
        return copy_instead(text, Blocked::InputRefused);
    }
    let pasteboard = NSPasteboard::generalPasteboard();
    let saved = save_pasteboard(&pasteboard);
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    clipboard.set_text(text).map_err(|e| e.to_string())?;
    let ours = pasteboard.changeCount();
    // The user may have moved on while the clipboard was being prepared.
    if frontmost_pid() != pid {
        return Ok(WriteOutcome::Copied(Blocked::WindowChanged));
    }
    if unsafe { IsSecureEventInputEnabled() } != 0 {
        return Ok(WriteOutcome::Copied(Blocked::PasswordField));
    }
    press_command_v();
    std::thread::sleep(PASTE_SETTLE);
    if let Some(saved) = saved {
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

fn press_command_v() {
    for down in [true, false] {
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null(), KEY_V, down);
            if event.is_null() {
                continue;
            }
            // Only Command, even while the user still holds Ctrl.
            CGEventSetFlags(event, FLAG_COMMAND);
            CGEventPost(HID_EVENT_TAP, event);
            CFRelease(event);
        }
    }
}

// ----- The event tap -----

fn send_shortcut(shortcut: Shortcut) {
    if let Some(shortcuts) = SHORTCUTS.get() {
        let _ = shortcuts.send(shortcut);
    }
}

/// Stays small: flips atomics, sends shortcuts and swallows Space while the
/// Ctrl+Space gesture is active. Returning null drops the event.
extern "C" fn tap_callback(
    _proxy: *mut c_void,
    kind: u32,
    event: CGEventRef,
    _info: *mut c_void,
) -> CGEventRef {
    if kind == EVENT_TAP_DISABLED_BY_TIMEOUT || kind == EVENT_TAP_DISABLED_BY_USER_INPUT {
        let tap = TAP.load(Ordering::Relaxed);
        if !tap.is_null() {
            unsafe { CGEventTapEnable(tap, true) };
        }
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
        EVENT_FLAGS_CHANGED => {
            CTRL_HELD.store(ctrl, Ordering::SeqCst);
            if !ctrl && PRESS_TO_TALK_ACTIVE.swap(false, Ordering::SeqCst) {
                send_shortcut(Shortcut::HoldStop { by_space: false });
            }
        }
        EVENT_KEY_DOWN | EVENT_KEY_UP
            if unsafe { CGEventGetIntegerValueField(event, FIELD_KEYCODE) } == KEY_SPACE =>
        {
            let down = kind == EVENT_KEY_DOWN;
            // Key repeat while the gesture is active.
            if down && SPACE_SWALLOWED.load(Ordering::SeqCst) {
                return std::ptr::null_mut();
            }
            if down && (ctrl || CTRL_HELD.load(Ordering::SeqCst)) {
                SPACE_SWALLOWED.store(true, Ordering::SeqCst);
                if HOLD_TO_TALK_ENABLED.load(Ordering::SeqCst) {
                    if !PRESS_TO_TALK_ACTIVE.swap(true, Ordering::SeqCst) {
                        send_shortcut(Shortcut::HoldStart);
                    }
                } else {
                    send_shortcut(Shortcut::Toggle);
                }
                return std::ptr::null_mut();
            }
            if !down && SPACE_SWALLOWED.swap(false, Ordering::SeqCst) {
                if PRESS_TO_TALK_ACTIVE.swap(false, Ordering::SeqCst) {
                    send_shortcut(Shortcut::HoldStop { by_space: true });
                }
                return std::ptr::null_mut();
            }
        }
        _ => {}
    }
    event
}

/// How often the tap is tried again while macOS has not allowed it yet.
const TAP_RETRY: Duration = Duration::from_secs(2);

/// Installs the event tap and runs its run loop. Every Ctrl+Space action
/// goes to `shortcuts` in order. `_monitor_wake` is for Windows' pill
/// follower. Blocks forever: call it from a dedicated thread.
pub fn install_input_hooks(shortcuts: Sender<Shortcut>, _monitor_wake: Sender<()>) {
    let _ = SHORTCUTS.set(shortcuts);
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
            log_line!("shortcut", "access: Accessibility={} Input Monitoring={}", access.0, access.1);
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
            log_line!("shortcut", "tap refused with Accessibility on: asking for Input Monitoring");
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
        CFRunLoopRun();
    }
}
