//! Where the pill window goes: its anchor at the bottom centre of a monitor,
//! its size and position in physical pixels at that monitor's DPI, when a
//! move to another monitor is committed and how it is made while hidden,
//! when a cursor move should wake the thread that follows the cursor, and
//! whether showing it takes focus.
//! The Win32 calls that apply a placement are in `overlay_positioner.rs`;
//! the macOS ones in `mac_overlay_positioner.rs`.

use std::sync::atomic::{AtomicIsize, Ordering};

/// A window position in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub x: i32,
    pub y: i32,
}

/// A window size in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

const SECONDARY_MONITOR_VERTICAL_OFFSET_LOGICAL: f64 = 2.0;

pub fn overlay_bottom_anchor(
    monitor_bottom: i32,
    work_bottom: i32,
    is_primary: bool,
    dpi: u32,
) -> i32 {
    const BOTTOM_MARGIN: i32 = 10;
    let vertical_offset = if is_primary {
        0
    } else {
        (SECONDARY_MONITOR_VERTICAL_OFFSET_LOGICAL * dpi as f64 / 96.0).round() as i32
    };
    work_bottom
        .saturating_sub(BOTTOM_MARGIN)
        .saturating_add(vertical_offset)
        .min(monitor_bottom.saturating_sub(BOTTOM_MARGIN))
}

/// A screen or window rectangle in macOS points, y down from the top.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl ScreenRect {
    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }
}

/// Whether another app's window is a bar along the screen's bottom edge
/// (macOS), which the pill sits above: it touches the edge, spans at least
/// half the screen and is at most a quarter of its height. Taskbar apps and
/// a visible Dock are; an app's maximised or ordinary window is not.
pub fn is_bottom_bar(screen: ScreenRect, window: ScreenRect) -> bool {
    let overlap = (window.x + window.width).min(screen.x + screen.width) - window.x.max(screen.x);
    (window.bottom() - screen.bottom()).abs() <= 2.0
        && overlap >= screen.width * 0.5
        && window.height > 0.0
        && window.height <= screen.height * 0.25
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayAnchor {
    pub monitor_id: isize,
    pub center_x: i32,
    pub bottom_y: i32,
    pub dpi: u32,
}

/// The pill window's logical size: physical pixels = logical × DPI / 96.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayLayoutSpec {
    pub width: f64,
    pub height: f64,
}

impl OverlayLayoutSpec {
    /// The logical size of a window that shows `width` × `height` CSS pixels
    /// of the page, at the page's `device_pixel_ratio` on a window at `dpi`.
    /// WebView2 draws a CSS pixel at the monitor's scale times Windows' text
    /// size (Settings > Accessibility > Text size), so with text at 114% on a
    /// 200% monitor a CSS pixel is 2.28 physical pixels, not 2. Sizing the
    /// window by the DPI alone left it 14% too small, and the centred 312 px
    /// menu lost 19 px off each side. Rounded up to whole physical pixels so
    /// the page never gets less than it asked for.
    pub fn from_css_pixels(width: f64, height: f64, device_pixel_ratio: f64, dpi: u32) -> Self {
        let monitor_scale = dpi as f64 / 96.0;
        if !(device_pixel_ratio.is_finite() && device_pixel_ratio > 0.0 && monitor_scale > 0.0) {
            return Self { width, height };
        }
        // The small allowance keeps float noise (624.0000001) from adding a pixel.
        let logical = |css: f64| (css * device_pixel_ratio - 0.01).ceil() / monitor_scale;
        Self {
            width: logical(width),
            height: logical(height),
        }
    }
}

/// How far below the anchor the window's bottom edge sits, in logical pixels.
/// The page adds the same padding (`WINDOW_BOTTOM_PADDING` in
/// `src/overlay-layout.ts`) to the window height. Being constant, it keeps the
/// pinned bottom edge, and so the bottom-anchored CSS pill, fixed in every
/// state; expansion grows upward from that edge.
const WINDOW_BOTTOM_PADDING_LOGICAL: f64 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayPlacement {
    pub position: Position,
    pub size: Size,
    pub dpi: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementVisibility {
    Keep,
    HideWithoutRedraw,
    Show,
}

/// Consecutive same-monitor checks needed before the pill moves.
const MONITOR_SWITCH_STABLE_SAMPLES: u8 = 2;

#[derive(Default)]
pub struct MonitorTransitionDebouncer {
    candidate: Option<OverlayAnchor>,
    samples: u8,
}

impl MonitorTransitionDebouncer {
    pub fn observe(
        &mut self,
        committed: Option<OverlayAnchor>,
        observed: OverlayAnchor,
    ) -> Option<OverlayAnchor> {
        if committed == Some(observed) {
            self.reset();
            return None;
        }
        if self.candidate == Some(observed) {
            self.samples = self.samples.saturating_add(1);
        } else {
            self.candidate = Some(observed);
            self.samples = 1;
        }
        (self.samples >= MONITOR_SWITCH_STABLE_SAMPLES).then_some(observed)
    }

    pub fn reset(&mut self) {
        self.candidate = None;
        self.samples = 0;
    }
}

/// Called by the mouse hook on every cursor move with the monitor under the
/// cursor (0 when it is between displays). Remembers it in `last` and says
/// whether the cursor has just entered a monitor other than the one it was
/// last on, which is the only time the pill may need to move. Moves on the
/// same monitor, the large majority, must not wake anything.
pub fn cursor_entered_new_monitor(last: &AtomicIsize, monitor: isize) -> bool {
    last.swap(monitor, Ordering::Relaxed) != monitor && monitor != 0
}

fn physical_dimension(logical: f64, dpi: u32) -> u32 {
    (logical * dpi as f64 / 96.0).round().max(1.0) as u32
}

pub fn overlay_placement(anchor: OverlayAnchor, layout: OverlayLayoutSpec) -> OverlayPlacement {
    let size = Size {
        width: physical_dimension(layout.width, anchor.dpi),
        height: physical_dimension(layout.height, anchor.dpi),
    };
    let offset = (WINDOW_BOTTOM_PADDING_LOGICAL * anchor.dpi as f64 / 96.0).round() as i32;
    OverlayPlacement {
        // Bottom centre on the anchor, then moved down by the offset.
        position: Position {
            x: anchor.center_x.saturating_sub(size.width as i32 / 2),
            y: anchor
                .bottom_y
                .saturating_sub(size.height as i32)
                .saturating_add(offset),
        },
        size,
        dpi: anchor.dpi,
    }
}

/// Moves the pill to `target` on another monitor. A monitor move can
/// dispatch WM_DPICHANGED after SetWindowPos returns, so every in-between
/// rectangle is kept hidden and non-redrawing, and only one already-settled
/// rectangle is shown. `commit` applies a placement, `matches` says whether
/// the window is at a placement, and `wait` pauses between checks.
///
/// `restore` is the pill's last good placement when it was visible before
/// the move, and `None` when it was hidden. A visible pill is shown at
/// `target` once it settles; if any step fails after the pill was hidden, it
/// is shown again at `restore` and the move's error is returned, so a failed
/// move never leaves a visible pill hidden. A hidden pill is never shown.
/// Returns how many times Windows moved the pill off `target` while hidden.
pub fn move_overlay_hidden(
    target: OverlayPlacement,
    restore: Option<OverlayPlacement>,
    mut commit: impl FnMut(OverlayPlacement, PlacementVisibility) -> Result<(), String>,
    mut matches: impl FnMut(OverlayPlacement) -> Result<bool, String>,
    mut wait: impl FnMut(),
) -> Result<u8, String> {
    let moved =
        settle_hidden(target, &mut commit, &mut matches, &mut wait).and_then(|corrections| {
            let corrections = corrections.ok_or_else(|| {
                "Windows did not settle the overlay at its committed DPI placement".to_string()
            })?;
            if restore.is_some() {
                commit(target, PlacementVisibility::Show)?;
            }
            Ok(corrections)
        });
    match (moved, restore) {
        (Err(err), Some(restore)) => Err(match commit(restore, PlacementVisibility::Show) {
            Ok(()) => err,
            Err(restore_err) => format!("{err}; showing the pill again also failed: {restore_err}"),
        }),
        (moved, _) => moved,
    }
}

/// Commits `target` hidden and without redraw, then checks it up to 12
/// times, `wait`ing before each check and committing it hidden again
/// whenever Windows moved it, until two checks in a row find it in place.
/// Returns how many times it was committed again, or `None` if two checks in
/// a row never found it in place; each caller words that error itself.
pub fn settle_hidden(
    target: OverlayPlacement,
    mut commit: impl FnMut(OverlayPlacement, PlacementVisibility) -> Result<(), String>,
    mut matches: impl FnMut(OverlayPlacement) -> Result<bool, String>,
    mut wait: impl FnMut(),
) -> Result<Option<u8>, String> {
    commit(target, PlacementVisibility::HideWithoutRedraw)?;
    let mut stable_samples = 0u8;
    let mut correction_count = 0u8;
    for _ in 0..12 {
        wait();
        if matches(target)? {
            stable_samples = stable_samples.saturating_add(1);
            if stable_samples >= 2 {
                break;
            }
        } else {
            stable_samples = 0;
            correction_count = correction_count.saturating_add(1);
            commit(target, PlacementVisibility::HideWithoutRedraw)?;
        }
    }
    // One last match after Windows moved it again is not settled yet.
    Ok((stable_samples >= 2 && matches(target)?).then_some(correction_count))
}

/// Whether showing the pill may take keyboard focus, and whether it opens
/// the settings menu (the tray's Settings item).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverlayRevealIntent {
    Passive,
    Interactive,
    Settings,
}

impl OverlayRevealIntent {
    pub fn should_focus(self) -> bool {
        matches!(self, Self::Interactive | Self::Settings)
    }

    pub fn opens_settings(self) -> bool {
        matches!(self, Self::Settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taskbar_or_dock_is_a_bottom_bar_but_app_windows_are_not() {
        let rect = |x, y, width, height| ScreenRect {
            x,
            y,
            width,
            height,
        };
        let screen = rect(0.0, 0.0, 1736.0, 1133.0);
        assert!(
            is_bottom_bar(screen, rect(0.0, 1085.0, 1736.0, 48.0)),
            "taskbar"
        );
        assert!(
            is_bottom_bar(screen, rect(400.0, 1056.0, 936.0, 77.0)),
            "dock"
        );
        assert!(
            !is_bottom_bar(screen, rect(0.0, 45.0, 1736.0, 1088.0)),
            "maximised window"
        );
        assert!(
            !is_bottom_bar(screen, rect(0.0, 1000.0, 300.0, 133.0)),
            "small window"
        );
        assert!(
            !is_bottom_bar(screen, rect(0.0, 900.0, 1736.0, 48.0)),
            "not at the edge"
        );
    }

    fn test_anchor(monitor_id: isize, center_x: i32, bottom_y: i32, dpi: u32) -> OverlayAnchor {
        OverlayAnchor {
            monitor_id,
            center_x,
            bottom_y,
            dpi,
        }
    }

    /// Where `overlay_placement` puts a pill of this logical size; at 96 DPI
    /// logical and physical pixels are the same, so its bottom edge is
    /// 2 pixels below the anchor.
    fn position_at(anchor: OverlayAnchor, width: f64, height: f64) -> Position {
        overlay_placement(anchor, OverlayLayoutSpec { width, height }).position
    }

    #[test]
    fn overlay_geometry_keeps_bottom_center_anchor_on_negative_monitor() {
        let anchor = test_anchor(1, -1280, 1430, 96);

        let collapsed = position_at(anchor, 100.0, 28.0);
        let expanded = position_at(anchor, 360.0, 520.0);

        assert_eq!(collapsed, Position { x: -1330, y: 1404 });
        assert_eq!(expanded, Position { x: -1460, y: 912 });
        assert_eq!(collapsed.x + 50, anchor.center_x);
        assert_eq!(expanded.x + 180, anchor.center_x);
        assert_eq!(collapsed.y + 28, anchor.bottom_y + 2);
        assert_eq!(expanded.y + 520, anchor.bottom_y + 2);
    }

    #[test]
    fn overlay_geometry_handles_monitor_above_primary() {
        let anchor = test_anchor(1, 960, -10, 96);
        assert_eq!(
            position_at(anchor, 188.0, 72.0),
            Position { x: 866, y: -80 }
        );
    }

    #[test]
    fn destination_dpi_alone_determines_physical_size_and_position() {
        let layout = OverlayLayoutSpec {
            width: 92.0,
            height: 28.0,
        };
        let at_125 = overlay_placement(test_anchor(1, 1000, 900, 120), layout);
        let at_200 = overlay_placement(test_anchor(2, 2000, 1700, 192), layout);

        assert_eq!(
            at_125.size,
            Size {
                width: 115,
                height: 35
            }
        );
        assert_eq!(at_125.position, Position { x: 943, y: 868 });
        assert_eq!(
            at_200.size,
            Size {
                width: 184,
                height: 56
            }
        );
        assert_eq!(at_200.position, Position { x: 1908, y: 1648 });
    }

    #[test]
    fn windows_text_size_grows_the_window_to_the_pages_css_size() {
        let at_200 = test_anchor(1, 1920, 2054, 192);
        let size = |device_pixel_ratio: f64| {
            overlay_placement(
                at_200,
                OverlayLayoutSpec::from_css_pixels(312.0, 430.0, device_pixel_ratio, 192),
            )
            .size
        };

        // Text size 114% on a 200% monitor (WINDOWS-DKODV5G, 10 Dec 2026):
        // the page measured devicePixelRatio 2.2799999713897705. The window was
        // 624x860, 274x378 CSS pixels, and the 312 px menu lost 19 px each side.
        let text_114 = size(2.2799999713897705);
        assert_eq!(
            text_114,
            Size {
                width: 712,
                height: 981
            }
        );
        assert!(text_114.width as f64 / 2.28 >= 312.0);
        assert!(text_114.height as f64 / 2.28 >= 430.0);

        // Text size 100%: unchanged.
        assert_eq!(
            size(2.0),
            Size {
                width: 624,
                height: 860
            }
        );
        assert_eq!(
            OverlayLayoutSpec::from_css_pixels(92.0, 28.0, 1.25, 120),
            OverlayLayoutSpec {
                width: 92.0,
                height: 28.0
            }
        );
        // No usable ratio from the page: the CSS size as before.
        assert_eq!(
            size(0.0),
            Size {
                width: 624,
                height: 860
            }
        );
    }

    #[test]
    fn expanded_layout_grows_up_from_the_compact_bottom_edge() {
        let anchor = test_anchor(1, 960, 1070, 96);
        let compact = position_at(anchor, 38.0, 14.0);
        let expanded = position_at(anchor, 92.0, 26.0);

        assert_eq!(compact.x + 19, expanded.x + 46);
        assert_eq!(compact.y + 14, expanded.y + 26);
        assert_eq!(expanded.y + 26, anchor.bottom_y + 2);
    }

    #[test]
    fn position_saturates_before_the_offset_is_added() {
        // The height is taken off the anchor first, saturating at i32::MIN,
        // and only then is the offset added, so the pill keeps its offset.
        let anchor = test_anchor(1, i32::MIN + 10, i32::MIN + 10, 96);

        assert_eq!(
            position_at(anchor, 100.0, 28.0),
            Position {
                x: i32::MIN,
                y: i32::MIN + 2
            }
        );
    }

    #[test]
    fn secondary_monitor_anchor_applies_configured_offset() {
        assert_eq!(overlay_bottom_anchor(1800, 1704, true, 192), 1694);
        assert_eq!(overlay_bottom_anchor(0, -60, false, 120), -67);
        assert_eq!(overlay_bottom_anchor(1080, 1080, false, 144), 1070);
    }

    #[test]
    fn passive_overlay_reveals_never_take_keyboard_focus() {
        assert!(!OverlayRevealIntent::Passive.should_focus());
        assert!(OverlayRevealIntent::Interactive.should_focus());
        assert!(OverlayRevealIntent::Settings.should_focus());
        assert!(OverlayRevealIntent::Settings.opens_settings());
        assert!(!OverlayRevealIntent::Interactive.opens_settings());
    }

    #[test]
    fn cursor_moves_wake_the_follower_only_when_entering_another_monitor() {
        let last = AtomicIsize::new(0);
        let wakes = |moves: &[isize]| {
            moves
                .iter()
                .filter(|&&monitor| cursor_entered_new_monitor(&last, monitor))
                .count()
        };

        // The first move tells the follower where the cursor is.
        assert_eq!(wakes(&[1]), 1);
        // Moving about on the same monitor never wakes it.
        assert_eq!(wakes(&[1; 1000]), 0);
        // Entering another monitor wakes it once, however long it stays.
        assert_eq!(wakes(&[2; 1000]), 1);
        // Crossing a gap between displays wakes it only on arrival.
        assert_eq!(wakes(&[0, 0, 3, 3]), 1);
        // A gap, then the same monitor again, wakes it once more, so a
        // follower that stopped while the cursor was in the gap catches up.
        assert_eq!(wakes(&[0, 3]), 1);
    }

    #[test]
    fn repeated_entries_from_every_direction_commit_once_to_one_fixed_placement() {
        let center = test_anchor(1, 960, 1070, 96);
        let destinations = [
            test_anchor(2, -960, 1070, 120), // enter from the left
            test_anchor(3, 2880, 1430, 144), // enter from the right
            test_anchor(4, 960, -10, 192),   // enter from above
            test_anchor(5, 960, 3230, 168),  // enter from below
        ];
        let layout = OverlayLayoutSpec {
            width: 92.0,
            height: 28.0,
        };

        for destination in destinations {
            let expected = overlay_placement(destination, layout);
            let mut committed = Some(center);
            let mut transition = MonitorTransitionDebouncer::default();
            let mut destination_commits = Vec::new();

            for _ in 0..50 {
                // Approach noise from either side of the monitor boundary must
                // not move the already-visible pill.
                for observed in [destination, center, destination, center] {
                    assert_eq!(transition.observe(committed, observed), None);
                }

                let mut commits_this_entry = 0;
                for _ in 0..MONITOR_SWITCH_STABLE_SAMPLES {
                    if let Some(target) = transition.observe(committed, destination) {
                        commits_this_entry += 1;
                        destination_commits.push(overlay_placement(target, layout));
                        committed = Some(target);
                        transition.reset();
                    }
                }
                for _ in 0..20 {
                    assert_eq!(transition.observe(committed, destination), None);
                }
                assert_eq!(commits_this_entry, 1);

                for _ in 0..MONITOR_SWITCH_STABLE_SAMPLES {
                    if let Some(target) = transition.observe(committed, center) {
                        committed = Some(target);
                        transition.reset();
                    }
                }
                assert_eq!(committed, Some(center));
            }

            assert_eq!(destination_commits.len(), 50);
            assert!(destination_commits
                .iter()
                .all(|placement| *placement == expected));
        }
    }

    /// A pill window that moves where it is told, except that Windows moves
    /// it off its placement on the next `drifts` checks (as WM_DPICHANGED
    /// does), and the step named in `fails` returns an error.
    struct FakeWindow {
        placement: OverlayPlacement,
        visible: bool,
        drifts: usize,
        fails: Option<FakeFailure>,
        shows: Vec<OverlayPlacement>,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum FakeFailure {
        Hide,
        Check,
        Show,
        Every,
    }

    fn placement_at(x: i32, dpi: u32) -> OverlayPlacement {
        OverlayPlacement {
            position: Position { x, y: 900 },
            size: Size {
                width: 100,
                height: 28,
            },
            dpi,
        }
    }

    fn move_fake(
        visible: bool,
        drifts: usize,
        fails: Option<FakeFailure>,
    ) -> (
        Result<u8, String>,
        FakeWindow,
        OverlayPlacement,
        OverlayPlacement,
    ) {
        let last_good = placement_at(0, 96);
        let target = placement_at(2000, 144);
        let window = std::cell::RefCell::new(FakeWindow {
            placement: last_good,
            visible,
            drifts,
            fails,
            shows: Vec::new(),
        });
        let moved = move_overlay_hidden(
            target,
            visible.then_some(last_good),
            |placement, visibility| {
                let mut window = window.borrow_mut();
                let failing = match visibility {
                    PlacementVisibility::HideWithoutRedraw => FakeFailure::Hide,
                    _ => FakeFailure::Show,
                };
                if window.fails == Some(failing) || window.fails == Some(FakeFailure::Every) {
                    return Err(format!("SetWindowPos failed ({failing:?})"));
                }
                window.placement = placement;
                match visibility {
                    PlacementVisibility::Keep => {}
                    PlacementVisibility::HideWithoutRedraw => window.visible = false,
                    PlacementVisibility::Show => {
                        window.visible = true;
                        window.shows.push(placement);
                    }
                }
                Ok(())
            },
            |placement| {
                let mut window = window.borrow_mut();
                if window.fails == Some(FakeFailure::Check) {
                    return Err(
                        "GetWindowRect failed while verifying overlay placement".to_string()
                    );
                }
                if window.drifts > 0 {
                    window.drifts -= 1;
                    window.placement.size = Size {
                        width: 150,
                        height: 42,
                    };
                }
                Ok(window.placement == placement)
            },
            || {},
        );
        (moved, window.into_inner(), last_good, target)
    }

    #[test]
    fn visible_pill_is_shown_once_at_its_settled_target() {
        let (moved, window, _, target) = move_fake(true, 3, None);

        assert_eq!(moved, Ok(3));
        assert!(window.visible);
        assert_eq!(window.placement, target);
        assert_eq!(window.shows, vec![target]);
    }

    #[test]
    fn pill_hidden_on_purpose_stays_hidden_after_a_move() {
        let (moved, window, _, target) = move_fake(false, 1, None);

        assert_eq!(moved, Ok(1));
        assert!(!window.visible);
        assert_eq!(window.placement, target);
        assert!(window.shows.is_empty());
    }

    #[test]
    fn visible_pill_comes_back_at_its_last_good_placement_when_a_move_fails() {
        // Bug: a visible pill that failed to settle on another monitor was
        // left hidden, and the retry then treated it as hidden on purpose.
        let failures = [
            (
                usize::MAX,
                None,
                "Windows did not settle the overlay at its committed DPI placement",
            ),
            (
                12,
                None,
                "Windows did not settle the overlay at its committed DPI placement",
            ),
            (0, Some(FakeFailure::Hide), "SetWindowPos failed (Hide)"),
            (
                0,
                Some(FakeFailure::Check),
                "GetWindowRect failed while verifying overlay placement",
            ),
        ];
        for (drifts, fails, error) in failures {
            let (moved, window, last_good, _) = move_fake(true, drifts, fails);

            assert_eq!(moved, Err(error.to_string()), "{fails:?}");
            assert!(window.visible, "{fails:?}");
            assert_eq!(window.placement, last_good, "{fails:?}");
            assert_eq!(window.shows, vec![last_good], "{fails:?}");
        }
    }

    #[test]
    fn pill_hidden_on_purpose_is_never_shown_when_a_move_fails() {
        let failures = [
            (usize::MAX, None),
            (0, Some(FakeFailure::Hide)),
            (0, Some(FakeFailure::Check)),
            (0, Some(FakeFailure::Every)),
        ];
        for (drifts, fails) in failures {
            let (moved, window, _, _) = move_fake(false, drifts, fails);

            assert!(moved.is_err(), "{fails:?}");
            assert!(!window.visible, "{fails:?}");
            assert!(window.shows.is_empty(), "{fails:?}");
        }
    }

    #[test]
    fn failed_show_at_the_target_and_failed_restore_are_both_reported() {
        let (moved, window, _, target) = move_fake(true, 0, Some(FakeFailure::Show));

        assert_eq!(
            moved,
            Err("SetWindowPos failed (Show); showing the pill again also failed: SetWindowPos failed (Show)".to_string())
        );
        assert_eq!(window.placement, target);
        assert!(window.shows.is_empty());
    }

    /// Settles a fake window that Windows moves off its placement on the
    /// next `drifts` checks, recording each commit and each wait.
    fn settle_fake(drifts: usize) -> (Result<Option<u8>, String>, Vec<PlacementVisibility>, usize) {
        let target = placement_at(2000, 144);
        let placement = std::cell::Cell::new(placement_at(0, 96));
        let drifts = std::cell::Cell::new(drifts);
        let mut commits = Vec::new();
        let mut waits = 0;
        let settled = settle_hidden(
            target,
            |next, visibility| {
                placement.set(next);
                commits.push(visibility);
                Ok(())
            },
            |expected| {
                if drifts.get() > 0 {
                    drifts.set(drifts.get() - 1);
                    placement.set(placement_at(2000, 96));
                }
                Ok(placement.get() == expected)
            },
            || waits += 1,
        );
        (settled, commits, waits)
    }

    #[test]
    fn settling_commits_hidden_again_until_two_checks_in_a_row_match() {
        let (settled, commits, waits) = settle_fake(3);

        assert_eq!(settled, Ok(Some(3)));
        assert_eq!(commits, vec![PlacementVisibility::HideWithoutRedraw; 4]);
        assert_eq!(waits, 5);
    }

    #[test]
    fn settling_fails_when_the_window_only_matches_after_the_last_check() {
        // Bug: twelve moved checks, then one match after the last commit,
        // counted as settled without the two matching checks in a row.
        let (settled, commits, waits) = settle_fake(12);

        assert_eq!(settled, Ok(None));
        assert_eq!(commits, vec![PlacementVisibility::HideWithoutRedraw; 13]);
        assert_eq!(waits, 12);
    }

    #[test]
    fn settling_gives_up_after_twelve_checks_without_showing_the_window() {
        // Each caller turns `None` into its own error and never shows the
        // window: a pill revealed from hidden stays hidden.
        let (settled, commits, waits) = settle_fake(usize::MAX);

        assert_eq!(settled, Ok(None));
        assert_eq!(commits, vec![PlacementVisibility::HideWithoutRedraw; 13]);
        assert_eq!(waits, 12);
    }
}
