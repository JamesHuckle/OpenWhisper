//! Places the pill at the bottom centre of the screen under the cursor
//! (macOS), just above the Dock or any bar along the bottom edge, such as a
//! Windows-style taskbar app. The placement maths is the Windows one in
//! `overlay_geometry.rs`, fed with the screen's pixels.
//!
//! Every position returned is in macOS global points with the origin at the
//! main screen's top-left and y down, as Tauri's logical positions are.
//!
//! Also keeps the pill above every other window, on every Space and over
//! full-screen apps, as Windows' topmost band does. Only a non-activating
//! panel can sit over another app's full-screen window, so the pill's
//! window is turned into one, and it takes the keyboard only while the user
//! types in it.

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSPoint, NSRect, NSString};
use openwhisper_core::log_line;
use openwhisper_core::overlay_geometry::{
    is_bottom_bar, overlay_bottom_anchor, overlay_placement, OverlayAnchor, OverlayLayoutSpec,
    ScreenRect,
};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

type CFTypeRef = *const c_void;

const WINDOW_LIST_ON_SCREEN_ONLY: u32 = 1 << 0;
const WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
const CF_NUMBER_SINT64: isize = 4;

/// `kCGScreenSaverWindowLevel` (CGWindowLevel.h): above the Dock, the menu
/// bar, pop-up menus and other apps' floating windows. Tauri's
/// `alwaysOnTop` is only the floating level, which those can cover.
const PILL_WINDOW_LEVEL: isize = 1000;

/// NSWindowCollectionBehavior (NSWindow.h): CanJoinAllSpaces (1 << 0) shows
/// it on every Space, Stationary (1 << 4) keeps it still in Mission Control,
/// IgnoresCycle (1 << 6) leaves it out of Cmd+` and FullScreenAuxiliary
/// (1 << 8) lets it sit over another app's full-screen window.
const PILL_COLLECTION_BEHAVIOR: usize = (1 << 0) | (1 << 4) | (1 << 6) | (1 << 8);

/// NSWindowStyleMaskNonactivatingPanel (NSWindow.h): clicking or showing the
/// panel never makes OpenWhisper the active app, so the app the user is in
/// stays in front, full screen or not.
const NONACTIVATING_PANEL_STYLE: usize = 1 << 7;

/// Whether the pill may take the keyboard: only while its menu is open or
/// after "Show Pill" in the menu bar. Otherwise a shown pill never takes
/// keystrokes, so the final Cmd+V reaches the user's app.
static PILL_CAN_TAKE_KEYBOARD: AtomicBool = AtomicBool::new(false);

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGWindowBounds: CFTypeRef;
    static kCGWindowOwnerPID: CFTypeRef;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFTypeRef;
    fn CGRectMakeWithDictionaryRepresentation(dict: CFTypeRef, rect: *mut NSRect) -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFArrayGetCount(array: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, index: isize) -> CFTypeRef;
    fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFNumberGetValue(number: CFTypeRef, kind: isize, value: *mut c_void) -> bool;
    fn CFRelease(object: CFTypeRef);
}

fn bottom(rect: NSRect) -> f64 {
    rect.origin.y + rect.size.height
}

fn screen_rect(rect: NSRect) -> ScreenRect {
    ScreenRect {
        x: rect.origin.x,
        y: rect.origin.y,
        width: rect.size.width,
        height: rect.size.height,
    }
}

/// The top of the highest bar along `screen`'s bottom edge, if any. Reads
/// only window bounds and owners, which need no Screen Recording permission.
fn bottom_bar_top(screen: NSRect) -> Option<f64> {
    let own_pid = std::process::id() as i64;
    let mut top: Option<f64> = None;
    unsafe {
        let windows = CGWindowListCopyWindowInfo(
            WINDOW_LIST_ON_SCREEN_ONLY | WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
            0,
        );
        if windows.is_null() {
            return None;
        }
        for index in 0..CFArrayGetCount(windows) {
            let info = CFArrayGetValueAtIndex(windows, index);
            let owner = CFDictionaryGetValue(info, kCGWindowOwnerPID);
            let mut pid = 0i64;
            if owner.is_null()
                || !CFNumberGetValue(owner, CF_NUMBER_SINT64, (&mut pid as *mut i64).cast())
                || pid == own_pid
            {
                continue;
            }
            let bounds = CFDictionaryGetValue(info, kCGWindowBounds);
            let mut rect = NSRect::ZERO;
            if !bounds.is_null()
                && CGRectMakeWithDictionaryRepresentation(bounds, &mut rect)
                && is_bottom_bar(screen_rect(screen), screen_rect(rect))
            {
                top = Some(top.map_or(rect.origin.y, |top| top.min(rect.origin.y)));
            }
        }
        CFRelease(windows);
    }
    top
}

/// The screen under the cursor (or the main one): its frame in top-left
/// points, its bottom edge above the Dock, its pixels per point and its
/// display id (`NSScreenNumber`). Main thread only, as AppKit requires.
fn cursor_screen() -> Option<(NSRect, f64, f64, isize)> {
    unsafe {
        let screens: Retained<AnyObject> = msg_send![class!(NSScreen), screens];
        let count: usize = msg_send![&*screens, count];
        if count == 0 {
            return None;
        }
        let main: Retained<AnyObject> = msg_send![&*screens, objectAtIndex: 0usize];
        let main_frame: NSRect = msg_send![&*main, frame];
        let cursor: NSPoint = msg_send![class!(NSEvent), mouseLocation];
        let screen = (0..count)
            .map(|index| -> Retained<AnyObject> { msg_send![&*screens, objectAtIndex: index] })
            .find(|screen| {
                let frame: NSRect = msg_send![&**screen, frame];
                cursor.x >= frame.origin.x
                    && cursor.x < frame.origin.x + frame.size.width
                    && cursor.y >= frame.origin.y
                    && cursor.y < bottom(frame)
            })
            .unwrap_or(main);
        let frame: NSRect = msg_send![&*screen, frame];
        let visible: NSRect = msg_send![&*screen, visibleFrame];
        let scale: f64 = msg_send![&*screen, backingScaleFactor];
        let description: Retained<AnyObject> = msg_send![&*screen, deviceDescription];
        let number: Option<Retained<AnyObject>> =
            msg_send![&*description, objectForKey: &*NSString::from_str("NSScreenNumber")];
        let display_id = number.map_or(0, |number| {
            let id: u32 = msg_send![&*number, unsignedIntValue];
            id as isize
        });
        // AppKit's y goes up from the main screen's bottom; flip it.
        let mut top_left = frame;
        top_left.origin.y = main_frame.size.height - bottom(frame);
        let above_dock = bottom(top_left) - (visible.origin.y - frame.origin.y);
        Some((top_left, above_dock, scale, display_id))
    }
}

/// The screen under the cursor, as the shared placement maths sees it (in
/// pixels, with Windows' DPI of 96 per point), and its pixels per point and
/// a log line describing the screen and bar. Main thread only.
pub fn cursor_anchor() -> Option<(OverlayAnchor, f64, String)> {
    let (screen, above_dock, scale, display_id) = cursor_screen()?;
    let bar_top = bottom_bar_top(screen);
    let usable_bottom = bar_top.map_or(above_dock, |top| top.min(above_dock));
    let px = |points: f64| (points * scale).round() as i32;
    let dpi = (96.0 * scale).round() as u32;
    let anchor = OverlayAnchor {
        monitor_id: display_id,
        center_x: px(screen.origin.x + screen.size.width / 2.0),
        bottom_y: overlay_bottom_anchor(px(bottom(screen)), px(usable_bottom), true, dpi),
        dpi,
    };
    let detail = format!(
        "display={display_id} screen=({}, {}) {}x{} scale={scale} above_dock={above_dock} bar_top={bar_top:?}",
        screen.origin.x, screen.origin.y, screen.size.width, screen.size.height
    );
    Some((anchor, scale, detail))
}

/// Where the pill window goes on `anchor`'s screen: its top-left corner in points.
pub fn pill_position(anchor: OverlayAnchor, scale: f64, layout: OverlayLayoutSpec) -> (f64, f64) {
    let placement = overlay_placement(anchor, layout);
    (placement.position.x as f64 / scale, placement.position.y as f64 / scale)
}

/// Lets the pill take the keyboard, or not, from now on.
pub fn set_pill_can_take_keyboard(allowed: bool) {
    PILL_CAN_TAKE_KEYBOARD.store(allowed, Ordering::Relaxed);
}

extern "C" fn pill_can_become_key(_panel: &AnyObject, _: Sel) -> Bool {
    Bool::new(PILL_CAN_TAKE_KEYBOARD.load(Ordering::Relaxed))
}

extern "C" fn pill_can_become_main(_panel: &AnyObject, _: Sel) -> Bool {
    Bool::NO
}

/// An NSPanel subclass whose keyboard focus follows PILL_CAN_TAKE_KEYBOARD.
/// It replaces Tauri's own window class, whose only other change is
/// drag-by-background, which the pill does not use. (Tauri's
/// `set_focusable` would no longer work on it; OpenWhisper never calls it.)
fn pill_panel_class() -> Option<&'static AnyClass> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    *CLASS.get_or_init(|| {
        let mut builder = ClassBuilder::new(c"OpenWhisperPillPanel", class!(NSPanel))?;
        unsafe {
            builder.add_method(
                sel!(canBecomeKeyWindow),
                pill_can_become_key as extern "C" fn(_, _) -> _,
            );
            builder.add_method(
                sel!(canBecomeMainWindow),
                pill_can_become_main as extern "C" fn(_, _) -> _,
            );
        }
        Some(builder.register())
    })
}

/// Makes the pill a non-activating panel above every other window, on every
/// Space and over full-screen apps, and brings it to the front of that level
/// when it is visible; a hidden pill stays hidden. A visible pill that may
/// take the keyboard (its menu is open) takes it. Runs on the main thread.
pub fn keep_pill_above_everything(window: &tauri::Window) {
    let target = window.clone();
    let _ = window.run_on_main_thread(move || {
        let Ok(ns_window) = target.ns_window() else {
            return;
        };
        let ns_window = unsafe { &*(ns_window as *const AnyObject) };
        let is_panel = match pill_panel_class() {
            Some(panel) if ns_window.class() != panel => unsafe {
                AnyObject::set_class(ns_window, panel);
                let style: usize = msg_send![ns_window, styleMask];
                let _: () = msg_send![ns_window, setStyleMask: style | NONACTIVATING_PANEL_STYLE];
                true
            },
            Some(_) => true,
            None => false,
        };
        let (level, behavior, style) = unsafe {
            let _: () = msg_send![ns_window, setLevel: PILL_WINDOW_LEVEL];
            let _: () = msg_send![ns_window, setCollectionBehavior: PILL_COLLECTION_BEHAVIOR];
            let visible: bool = msg_send![ns_window, isVisible];
            if visible {
                let _: () = msg_send![ns_window, orderFrontRegardless];
                let key: bool = msg_send![ns_window, isKeyWindow];
                if !key && PILL_CAN_TAKE_KEYBOARD.load(Ordering::Relaxed) {
                    let _: () = msg_send![ns_window, makeKeyWindow];
                }
            }
            let level: isize = msg_send![ns_window, level];
            let behavior: usize = msg_send![ns_window, collectionBehavior];
            let style: usize = msg_send![ns_window, styleMask];
            (level, behavior, style)
        };
        // Logged the first time, then only when macOS did not keep what was
        // set, so each reveal stays quiet.
        static LOGGED: std::sync::Once = std::sync::Once::new();
        let kept = is_panel
            && level == PILL_WINDOW_LEVEL
            && behavior & PILL_COLLECTION_BEHAVIOR == PILL_COLLECTION_BEHAVIOR
            && style & NONACTIVATING_PANEL_STYLE != 0;
        if !kept || !LOGGED.is_completed() {
            log_line!(
                "window",
                "pill above everything: panel={is_panel} level={level} behavior={behavior:#x} style={style:#x} kept={kept}"
            );
        }
        LOGGED.call_once(|| {});
    });
}

/// Gives the keyboard back to the app the user is in when the pill holds it
/// (its menu was open) and a dictation starts, so the transcript's Cmd+V
/// reaches that app. Ordering the panel out passes key status back; it is
/// shown again at once. Main thread.
pub fn give_keyboard_back(window: &tauri::Window) {
    set_pill_can_take_keyboard(false);
    let Ok(ns_window) = window.ns_window() else {
        return;
    };
    let ns_window = unsafe { &*(ns_window as *const AnyObject) };
    unsafe {
        let key: bool = msg_send![ns_window, isKeyWindow];
        if key {
            let _: () = msg_send![ns_window, orderOut: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![ns_window, orderFrontRegardless];
            log_line!("window", "pill gave the keyboard back for a dictation");
        }
    }
}
