//! Pure input gesture state shared by the UI shell and unit tests.

/// Distinguishes a standalone modifier press-and-release (tap) from a chord
/// such as `Alt+C`.
///
/// Feed raw input events in arrival order:
/// * target key / modifier down -> [`Self::key_down`]
/// * any other key, text, click or wheel while held -> [`Self::other_input`]
/// * target key / modifier up -> [`Self::key_up`] (returns `true` for a tap)
/// * focus loss or modal change -> [`Self::cancel`]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModifierTapTracker {
    down: bool,
    chord_used: bool,
}

impl ModifierTapTracker {
    pub const fn new() -> Self {
        Self {
            down: false,
            chord_used: false,
        }
    }

    /// Record the target modifier/key being pressed. Repeated key-down events
    /// while held do not clear the chord flag.
    pub fn key_down(&mut self) {
        if !self.down {
            self.down = true;
            self.chord_used = false;
        }
    }

    /// Record any other input that turns the held modifier into a chord.
    pub fn other_input(&mut self) {
        if self.down {
            self.chord_used = true;
        }
    }

    /// Record release of the target. Returns `true` only when it was pressed
    /// and released without any chord input in between.
    pub fn key_up(&mut self) -> bool {
        let fired = self.down && !self.chord_used;
        self.down = false;
        self.chord_used = false;
        fired
    }

    pub fn cancel(&mut self) {
        self.down = false;
        self.chord_used = false;
    }

    pub const fn is_down(&self) -> bool {
        self.down
    }

    pub const fn is_chord_used(&self) -> bool {
        self.chord_used
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_press_and_release_triggers_once() {
        let mut tracker = ModifierTapTracker::new();
        tracker.key_down();
        assert!(tracker.is_down());
        assert!(!tracker.is_chord_used());
        assert!(tracker.key_up());
        assert!(!tracker.is_down());
        // A stray release must not trigger again.
        assert!(!tracker.key_up());
    }

    #[test]
    fn alt_plus_combination_does_not_trigger_on_release() {
        let mut tracker = ModifierTapTracker::new();
        tracker.key_down();
        tracker.other_input(); // e.g. C pressed while Alt is held
        assert!(tracker.is_chord_used());
        assert!(!tracker.key_up());
        assert!(!tracker.is_down());
    }

    #[test]
    fn repeated_key_down_preserves_chord_flag() {
        let mut tracker = ModifierTapTracker::new();
        tracker.key_down();
        tracker.other_input();
        tracker.key_down(); // auto-repeat should not reset chord state
        assert!(tracker.is_chord_used());
        assert!(!tracker.key_up());
    }

    #[test]
    fn cancel_prevents_trigger_and_next_tap_still_works() {
        let mut tracker = ModifierTapTracker::new();
        tracker.key_down();
        tracker.cancel();
        assert!(!tracker.key_up());
        tracker.key_down();
        assert!(tracker.key_up());
    }
}
