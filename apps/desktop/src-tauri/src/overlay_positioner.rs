//! Where the pill is (`PillPlacement`), on the monitor under the cursor, and
//! the Win32 calls that place it (Windows only). The placement maths is in
//! `overlay_geometry.rs`. Callers pass and get window and monitor handles as
//! `isize`; they become `HWND` and `HMONITOR` only here.

use openwhisper_core::overlay_geometry::{
    move_overlay_hidden, overlay_bottom_anchor, overlay_placement, settle_hidden,
    MonitorTransitionDebouncer, OverlayAnchor, OverlayLayoutSpec, OverlayPlacement,
    PlacementVisibility, Position, Size,
};
use openwhisper_core::{log_line, sync::lock};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{
    mpsc::{Receiver, RecvTimeoutError},
    Mutex,
};
use std::time::Duration;
use tauri::{AppHandle, Manager, WebviewWindow, Window};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONULL,
    MONITOR_DEFAULTTOPRIMARY, MONITOR_FROM_FLAGS,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, SetWindowPos, HWND_TOPMOST, MONITORINFOF_PRIMARY,
    SET_WINDOW_POS_FLAGS, SWP_DEFERERASE, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOCOPYBITS,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOREDRAW, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
};

/// How often the pill checks which monitor the cursor is on while it is
/// moving to another one.
const MONITOR_FOLLOW_INTERVAL: Duration = Duration::from_millis(100);

/// The longest the pill waits between checks when the mouse hook reports no
/// monitor change: it catches display changes the hook cannot see (a new
/// resolution or scaling, a monitor plugged in or removed).
const MONITOR_FALLBACK_INTERVAL: Duration = Duration::from_secs(5);

/// How long the pill waits after a failed move to another monitor before
/// it tries again.
const MONITOR_RETRY_AFTER_FAILURE: Duration = Duration::from_secs(1);

/// The pill's monitor and the page's last committed layout.
#[derive(Default)]
pub struct PillPlacement {
    anchor: Mutex<Option<OverlayAnchor>>,
    layout: Mutex<Option<OverlayLayoutSpec>>,
    // Held while the pill is placed. A page layout or a reveal waits for it;
    // a monitor move skips its turn and tries again.
    placing: tokio::sync::Mutex<()>,
}

impl PillPlacement {
    fn resolve_anchor(&self) -> Option<OverlayAnchor> {
        let mut anchor = lock(&self.anchor);
        if anchor.is_none() {
            *anchor = cursor_monitor_anchor().or_else(primary_monitor_anchor);
        }
        *anchor
    }

    /// The pill's monitor, and where the pill goes on it, once the page has
    /// committed a layout.
    fn current_placement(&self) -> Option<(OverlayAnchor, OverlayPlacement)> {
        let anchor = self.resolve_anchor()?;
        let layout = (*lock(&self.layout))?;
        Some((anchor, overlay_placement(anchor, layout)))
    }

    /// Stores the page's layout (CSS pixels at the page's device pixel ratio)
    /// and places the pill for it; false with no monitor.
    pub async fn apply_layout(
        &self,
        window: &Window,
        width: f64,
        height: f64,
        device_pixel_ratio: f64,
        visible: bool,
    ) -> Result<bool, String> {
        let _placing = self.placing.lock().await;
        let hwnd = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
        let window_dpi = unsafe { GetDpiForWindow(to_hwnd(hwnd)) };
        let layout =
            OverlayLayoutSpec::from_css_pixels(width, height, device_pixel_ratio, window_dpi);
        *lock(&self.layout) = Some(layout);

        let Some((anchor, placement)) = self.current_placement() else {
            return Ok(false);
        };
        let was_visible = window.is_visible().map_err(|e| e.to_string())?;
        log_line!(
            "layout",
            "commit css={}x{} device_pixel_ratio={} logical={}x{} anchor=({}, {}) dpi={} physical={}x{} position=({}, {}) visible={}",
            width,
            height,
            device_pixel_ratio,
            layout.width,
            layout.height,
            anchor.center_x,
            anchor.bottom_y,
            anchor.dpi,
            placement.size.width,
            placement.size.height,
            placement.position.x,
            placement.position.y,
            was_visible
        );
        if visible && !was_visible {
            // A hidden pill is shown only once Windows has settled it at
            // its placement. The checks sleep (at most about 100 ms), so
            // they run off the async runtime's threads.
            tauri::async_runtime::spawn_blocking(move || {
                settle_hidden_at(hwnd, placement)?
                    .ok_or_else(|| "Initial overlay placement did not settle".to_string())?;
                set_window_placement(hwnd, placement, PlacementVisibility::Show)
            })
            .await
            .map_err(|e| e.to_string())??;
        } else {
            let visibility = if visible {
                PlacementVisibility::Keep
            } else {
                PlacementVisibility::HideWithoutRedraw
            };
            set_window_placement(hwnd, placement, visibility)?;
        }
        // The recording pill can appear while the window is already up (an
        // idle→recording transition is a Keep, not a Show). Re-raise it to
        // the top of the topmost band on every visible layout commit so the
        // active listening pill is never occluded by other topmost windows.
        if visible {
            reassert_topmost(hwnd);
        }
        Ok(true)
    }

    /// Moves the pill to `anchor`'s monitor; false when it cannot try yet.
    fn move_to_monitor(&self, app: &AppHandle, anchor: OverlayAnchor) -> Result<bool, String> {
        let Ok(_placing) = self.placing.try_lock() else {
            return Ok(false);
        };

        let previous = *lock(&self.anchor);
        if previous == Some(anchor) {
            return Ok(true);
        }
        let Some(layout) = *lock(&self.layout) else {
            return Ok(false);
        };
        let Some(window) = app.get_webview_window("main") else {
            return Ok(false);
        };
        let hwnd = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
        let placement = overlay_placement(anchor, layout);
        let was_visible = window.is_visible().map_err(|e| e.to_string())?;

        // A pill that was visible comes back at its last good placement if the
        // move fails, so a failed move never hides it for good.
        let restore = was_visible
            .then(|| previous.map_or(placement, |previous| overlay_placement(previous, layout)));
        let moved = move_hidden(hwnd, placement, restore);
        if was_visible {
            reassert_topmost(hwnd);
        }
        let correction_count = moved?;
        log_line!(
            "window",
            "monitor commit id={} anchor=({}, {}) dpi={} position=({}, {}) size={}x{} hidden_corrections={}",
            anchor.monitor_id,
            anchor.center_x,
            anchor.bottom_y,
            anchor.dpi,
            placement.position.x,
            placement.position.y,
            placement.size.width,
            placement.size.height,
            correction_count
        );

        *lock(&self.anchor) = Some(anchor);
        Ok(true)
    }

    /// Runs `reveal` while no monitor move or page layout places the pill, so
    /// a reveal never puts it back on the monitor a move is leaving. Waits for
    /// one in progress, so never on the main thread: their Win32 calls need it.
    pub fn while_placing<T>(&self, reveal: impl FnOnce() -> T) -> T {
        let _placing = self.placing.blocking_lock();
        reveal()
    }

    /// Places the pill before it is shown, inside `while_placing`; false
    /// until a layout is committed.
    pub fn place_before_reveal(&self, window: &WebviewWindow) -> Result<bool, String> {
        let Some((_, placement)) = self.current_placement() else {
            return Ok(false);
        };
        set_window_placement(
            window.hwnd().map_err(|e| e.to_string())?.0 as isize,
            placement,
            PlacementVisibility::Keep,
        )?;
        Ok(true)
    }

    /// Moves the pill to the cursor's monitor, forever, on its own thread so a
    /// move never delays a shortcut. It sleeps until the mouse hook sees the
    /// cursor enter another monitor, or for at most MONITOR_FALLBACK_INTERVAL.
    pub fn follow_cursor_monitor(&self, app: &AppHandle, woken: Receiver<()>) {
        let mut monitor_transition = MonitorTransitionDebouncer::default();
        loop {
            if let Err(RecvTimeoutError::Disconnected) =
                woken.recv_timeout(MONITOR_FALLBACK_INTERVAL)
            {
                // The hook thread has gone: check on a timer instead.
                std::thread::sleep(MONITOR_FOLLOW_INTERVAL);
            }
            // Crossing several monitors sends several wake-ups; one check
            // below covers them all.
            while woken.try_recv().is_ok() {}

            monitor_transition.reset();
            // Follow the cursor until the pill is on its monitor.
            while let Some(cursor_anchor) = cursor_monitor_anchor() {
                let current_anchor = *lock(&self.anchor);
                if current_anchor == Some(cursor_anchor) {
                    break;
                }

                // Require two consecutive 100 ms observations before
                // gathering and committing the destination geometry.
                if let Some(target) = monitor_transition.observe(current_anchor, cursor_anchor) {
                    match self.move_to_monitor(app, target) {
                        Ok(true) => break,
                        Ok(false) => {}
                        Err(err) => {
                            log_line!("window", "monitor switch failed: {err}");
                            // A failed move shows the pill again where it
                            // was; wait before the next try so it does not
                            // flicker between attempts.
                            std::thread::sleep(MONITOR_RETRY_AFTER_FAILURE);
                        }
                    }
                }
                std::thread::sleep(MONITOR_FOLLOW_INTERVAL);
            }
        }
    }
}

pub(crate) fn to_hwnd(handle: isize) -> HWND {
    HWND(handle as *mut c_void)
}

fn monitor_anchor_at(point: POINT, fallback: MONITOR_FROM_FLAGS) -> Option<OverlayAnchor> {
    let monitor = unsafe { MonitorFromPoint(point, fallback) };
    if monitor.0.is_null() {
        return None;
    }

    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return None;
    }

    let mut dpi_x = 96;
    let mut dpi_y = 96;
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_err() {
        dpi_x = 96;
    }

    Some(OverlayAnchor {
        monitor_id: monitor.0 as isize,
        center_x: (info.rcWork.left + info.rcWork.right) / 2,
        bottom_y: overlay_bottom_anchor(
            info.rcMonitor.bottom,
            info.rcWork.bottom,
            info.dwFlags & MONITORINFOF_PRIMARY != 0,
            dpi_x,
        ),
        dpi: dpi_x,
    })
}

fn primary_monitor_anchor() -> Option<OverlayAnchor> {
    monitor_anchor_at(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
}

fn cursor_monitor_anchor() -> Option<OverlayAnchor> {
    let mut cursor = POINT::default();
    unsafe { GetCursorPos(&mut cursor) }.ok()?;
    // A cursor crossing a physical gap between displays belongs to no
    // monitor yet. Keep the committed placement until it is truly on one.
    monitor_anchor_at(cursor, MONITOR_DEFAULTTONULL)
}

/// The monitor under a screen point, or 0 between displays. One cheap call,
/// so the mouse hook can make it on every cursor move.
pub fn monitor_at(x: i32, y: i32) -> isize {
    unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) }.0 as isize
}

fn set_window_placement(
    hwnd: isize,
    placement: OverlayPlacement,
    visibility: PlacementVisibility,
) -> Result<(), String> {
    let visibility_flags = match visibility {
        PlacementVisibility::Keep => SET_WINDOW_POS_FLAGS(0),
        PlacementVisibility::HideWithoutRedraw => {
            SWP_HIDEWINDOW | SWP_NOREDRAW | SWP_NOCOPYBITS | SWP_DEFERERASE
        }
        PlacementVisibility::Show => SWP_SHOWWINDOW,
    };
    let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | visibility_flags;
    unsafe {
        SetWindowPos(
            to_hwnd(hwnd),
            None,
            placement.position.x,
            placement.position.y,
            placement.size.width as i32,
            placement.size.height as i32,
            flags,
        )
    }
    .map_err(|_| "SetWindowPos failed while committing overlay placement".to_string())
}

/// Re-insert the overlay at the very top of the always-on-top band.
///
/// The window is created WS_EX_TOPMOST, but that only guarantees it sits
/// above *non*-topmost windows — other topmost windows created after it
/// (or brought forward later) can still stack on top. Every placement
/// commit uses SWP_NOZORDER to avoid disturbing z-order during the hidden
/// settling loop, so nothing otherwise re-raises the pill. The active
/// listening pill must never be occluded, so we re-assert HWND_TOPMOST
/// whenever the pill is shown or updated while visible. SWP_NOACTIVATE
/// keeps it from stealing keyboard focus from the user's real window.
pub fn reassert_topmost(hwnd: isize) {
    let _ = unsafe {
        SetWindowPos(
            to_hwnd(hwnd),
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        )
    };
}

/// Whether the window is at `expected`: its position, size and DPI.
fn placement_matches(hwnd: isize, expected: OverlayPlacement) -> Result<bool, String> {
    let hwnd = to_hwnd(hwnd);
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }
        .map_err(|_| "GetWindowRect failed while verifying overlay placement".to_string())?;
    Ok(Position {
        x: rect.left,
        y: rect.top,
    } == expected.position
        && Size {
            width: rect.right.saturating_sub(rect.left) as u32,
            height: rect.bottom.saturating_sub(rect.top) as u32,
        } == expected.size
        && unsafe { GetDpiForWindow(hwnd) } == expected.dpi)
}

/// The pause between checks while Windows settles a hidden placement.
fn wait_for_placement_to_settle() {
    std::thread::sleep(Duration::from_millis(8));
}

/// `settle_hidden` on the real window. Sleeps between checks (at most about
/// 100 ms), so async callers run it off the runtime's threads.
fn settle_hidden_at(hwnd: isize, target: OverlayPlacement) -> Result<Option<u8>, String> {
    settle_hidden(
        target,
        |placement, visibility| set_window_placement(hwnd, placement, visibility),
        |placement| placement_matches(hwnd, placement),
        wait_for_placement_to_settle,
    )
}

/// `move_overlay_hidden` on the real window.
fn move_hidden(
    hwnd: isize,
    target: OverlayPlacement,
    restore: Option<OverlayPlacement>,
) -> Result<u8, String> {
    move_overlay_hidden(
        target,
        restore,
        |placement, visibility| set_window_placement(hwnd, placement, visibility),
        |placement| placement_matches(hwnd, placement),
        wait_for_placement_to_settle,
    )
}
