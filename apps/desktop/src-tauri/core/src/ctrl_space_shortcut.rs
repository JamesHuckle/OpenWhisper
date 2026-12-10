//! The Ctrl+Space gesture shared by the Windows keyboard hook and the macOS
//! event tap: hold to talk, or toggle when hold-to-talk is off. Each hook
//! reports Ctrl and Space to `CTRL_SPACE` and swallows Space when told to.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::OnceLock;

/// A Ctrl+Space action seen by the keyboard hook or event tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    /// Ctrl+Space went down with hold-to-talk on.
    HoldStart,
    /// The held Space (`by_space`) or Ctrl was released.
    HoldStop { by_space: bool },
    /// Ctrl+Space went down with hold-to-talk off.
    Toggle,
}

/// The gesture's state. Only atomics, so the hooks stay small enough that
/// the system never times them out.
pub struct CtrlSpaceGesture {
    ctrl_held: AtomicBool,
    hold_to_talk_enabled: AtomicBool,
    press_to_talk_active: AtomicBool,
    space_swallowed: AtomicBool,
    /// Carries each action to the dispatcher thread in `run()`, in the order
    /// the keys were pressed, so a quick release and re-press is never
    /// reversed or merged.
    shortcuts: OnceLock<Sender<Shortcut>>,
}

/// The one gesture the app's hook reports to.
pub static CTRL_SPACE: CtrlSpaceGesture = CtrlSpaceGesture::new();

impl CtrlSpaceGesture {
    pub const fn new() -> Self {
        Self {
            ctrl_held: AtomicBool::new(false),
            hold_to_talk_enabled: AtomicBool::new(true),
            press_to_talk_active: AtomicBool::new(false),
            space_swallowed: AtomicBool::new(false),
            shortcuts: OnceLock::new(),
        }
    }

    pub fn set_sender(&self, shortcuts: Sender<Shortcut>) {
        let _ = self.shortcuts.set(shortcuts);
    }

    pub fn set_hold_to_talk_enabled(&self, enabled: bool) {
        self.hold_to_talk_enabled.store(enabled, Ordering::SeqCst);
    }

    fn send(&self, shortcut: Shortcut) {
        if let Some(shortcuts) = self.shortcuts.get() {
            let _ = shortcuts.send(shortcut);
        }
    }

    /// Ctrl went down or up. Releasing it ends a hold.
    pub fn ctrl_changed(&self, held: bool) {
        self.ctrl_held.store(held, Ordering::SeqCst);
        if !held && self.press_to_talk_active.swap(false, Ordering::SeqCst) {
            self.send(Shortcut::HoldStop { by_space: false });
        }
    }

    /// Space went down or up; `ctrl_on_event` is Ctrl as the event itself
    /// reports it (macOS), on top of the last `ctrl_changed`. Returns true
    /// when Space belongs to the gesture and must be swallowed.
    pub fn space_key(&self, down: bool, ctrl_on_event: bool) -> bool {
        if down {
            // Key repeat while the gesture is active.
            if self.space_swallowed.load(Ordering::SeqCst) {
                return true;
            }
            if !(ctrl_on_event || self.ctrl_held.load(Ordering::SeqCst)) {
                return false;
            }
            self.space_swallowed.store(true, Ordering::SeqCst);
            if self.hold_to_talk_enabled.load(Ordering::SeqCst) {
                if !self.press_to_talk_active.swap(true, Ordering::SeqCst) {
                    self.send(Shortcut::HoldStart);
                }
            } else {
                self.send(Shortcut::Toggle);
            }
            return true;
        }
        if !self.space_swallowed.swap(false, Ordering::SeqCst) {
            return false;
        }
        if self.press_to_talk_active.swap(false, Ordering::SeqCst) {
            self.send(Shortcut::HoldStop { by_space: true });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gesture() -> (CtrlSpaceGesture, std::sync::mpsc::Receiver<Shortcut>) {
        let (sender, shortcuts) = std::sync::mpsc::channel();
        let gesture = CtrlSpaceGesture::new();
        gesture.set_sender(sender);
        (gesture, shortcuts)
    }

    #[test]
    fn shortcuts_reach_the_dispatcher_in_key_order_without_merging() {
        let (gesture, shortcuts) = gesture();
        let tap_space = || [true, false].map(|down| gesture.space_key(down, false));
        gesture.ctrl_changed(true);
        // A quick release and re-press of Space: the stop comes before the
        // next start, and auto-repeat sends nothing.
        assert_eq!(tap_space(), [true, true]);
        assert!(gesture.space_key(true, false));
        assert!(gesture.space_key(true, false));
        gesture.ctrl_changed(false);
        assert!(gesture.space_key(false, false));
        // Two toggle presses stay two toggles.
        gesture.set_hold_to_talk_enabled(false);
        gesture.ctrl_changed(true);
        tap_space();
        tap_space();
        gesture.ctrl_changed(false);
        // Space without Ctrl is typed as usual.
        assert_eq!(tap_space(), [false, false]);
        assert_eq!(
            shortcuts.try_iter().collect::<Vec<_>>(),
            [
                Shortcut::HoldStart,
                Shortcut::HoldStop { by_space: true },
                Shortcut::HoldStart,
                Shortcut::HoldStop { by_space: false },
                Shortcut::Toggle,
                Shortcut::Toggle,
            ]
        );
    }

    #[test]
    fn ctrl_on_the_space_event_starts_a_hold_without_an_earlier_ctrl_change() {
        // macOS: the tap may miss Ctrl's own flags-changed event.
        let (gesture, shortcuts) = gesture();
        assert!(gesture.space_key(true, true));
        assert!(gesture.space_key(false, true));
        assert_eq!(
            shortcuts.try_iter().collect::<Vec<_>>(),
            [Shortcut::HoldStart, Shortcut::HoldStop { by_space: true }]
        );
    }
}
