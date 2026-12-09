//! Places the pill at the bottom centre of the screen under the cursor
//! (macOS), just above the Dock or any bar along the bottom edge, such as a
//! Windows-style taskbar app. The placement maths is the Windows one in
//! `overlay_geometry.rs`, fed with the screen's pixels.
//!
//! Every position returned is in macOS global points with the origin at the
//! main screen's top-left and y down, as Tauri's logical positions are.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSPoint, NSRect};
use openwhisper_core::overlay_geometry::{
    overlay_bottom_anchor, overlay_placement, OverlayAnchor, OverlayLayoutSpec,
};
use std::ffi::c_void;

type CFTypeRef = *const c_void;

const WINDOW_LIST_ON_SCREEN_ONLY: u32 = 1 << 0;
const WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
const CF_NUMBER_SINT64: isize = 4;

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

/// Whether another app's window is a bar along the screen's bottom edge: it
/// touches the edge, spans at least half the screen and is at most a quarter
/// of its height. Taskbar apps are; an app's maximised or ordinary window is
/// not. Both rectangles are in top-left points.
fn is_bottom_bar(screen: NSRect, window: NSRect) -> bool {
    let right = |rect: NSRect| rect.origin.x + rect.size.width;
    let overlap = right(window).min(right(screen)) - window.origin.x.max(screen.origin.x);
    (bottom(window) - bottom(screen)).abs() <= 2.0
        && overlap >= screen.size.width * 0.5
        && window.size.height > 0.0
        && window.size.height <= screen.size.height * 0.25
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
                && is_bottom_bar(screen, rect)
            {
                top = Some(top.map_or(rect.origin.y, |top| top.min(rect.origin.y)));
            }
        }
        CFRelease(windows);
    }
    top
}

/// The screen under the cursor (or the main one): its frame in top-left
/// points, its bottom edge above the Dock, and its pixels per point.
fn cursor_screen() -> Option<(NSRect, f64, f64)> {
    // AppKit reads screens from any thread; these are plain property reads.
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
        // AppKit's y goes up from the main screen's bottom; flip it.
        let mut top_left = frame;
        top_left.origin.y = main_frame.size.height - bottom(frame);
        let above_dock = bottom(top_left) - (visible.origin.y - frame.origin.y);
        Some((top_left, above_dock, scale))
    }
}

/// Where the pill window goes, in points: its top-left corner, and a log
/// line describing the screen and bar it was placed against.
pub fn pill_position(layout: OverlayLayoutSpec) -> Option<(f64, f64, String)> {
    let (screen, above_dock, scale) = cursor_screen()?;
    let bar_top = bottom_bar_top(screen);
    let usable_bottom = bar_top.map_or(above_dock, |top| top.min(above_dock));
    // The shared maths works in pixels, with Windows' DPI (96 per point).
    let px = |points: f64| (points * scale).round() as i32;
    let dpi = (96.0 * scale).round() as u32;
    let anchor = OverlayAnchor {
        monitor_id: 0,
        center_x: px(screen.origin.x + screen.size.width / 2.0),
        bottom_y: overlay_bottom_anchor(px(bottom(screen)), px(usable_bottom), true, dpi),
        dpi,
    };
    let placement = overlay_placement(anchor, layout);
    let (x, y) = (placement.position.x as f64 / scale, placement.position.y as f64 / scale);
    let detail = format!(
        "screen=({}, {}) {}x{} scale={scale} above_dock={above_dock} bar_top={bar_top:?} position=({x}, {y}) size={}x{}",
        screen.origin.x, screen.origin.y, screen.size.width, screen.size.height, layout.width, layout.height
    );
    Some((x, y, detail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSSize;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    #[test]
    fn a_taskbar_or_dock_is_a_bottom_bar_but_app_windows_are_not() {
        let screen = rect(0.0, 0.0, 1736.0, 1133.0);
        assert!(is_bottom_bar(screen, rect(0.0, 1085.0, 1736.0, 48.0)), "taskbar");
        assert!(is_bottom_bar(screen, rect(400.0, 1056.0, 936.0, 77.0)), "dock");
        assert!(!is_bottom_bar(screen, rect(0.0, 45.0, 1736.0, 1088.0)), "maximised window");
        assert!(!is_bottom_bar(screen, rect(0.0, 1000.0, 300.0, 133.0)), "small window");
        assert!(!is_bottom_bar(screen, rect(0.0, 900.0, 1736.0, 48.0)), "not at the edge");
    }
}
