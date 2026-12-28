#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Space,
    Escape,
    Enter,
    Arrow,
    Reload,
    Fullscreen,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeyEvent {
    pub key: Key,
    pub down: bool,
    pub modified: bool,
    pub own_replay: bool,
    pub origin: isize,
    pub tick: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Toggle,
    CloseAfterHold,
    Close,
    Open,
    Switch,
    Reload,
    Fullscreen,
}

#[derive(Default)]
pub struct Keyboard {
    sequence: u64,
    origin: isize,
    held: u8,
    armed: u8,
    space_down: Option<u32>,
}

impl Keyboard {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn reset_before(&mut self, sequence: u64) {
        self.reset();
        self.sequence = sequence;
    }

    pub fn observe_ordered(
        &mut self,
        sequence: u64,
        event: KeyEvent,
        close_on_hold: bool,
    ) -> Option<Action> {
        if sequence <= self.sequence {
            return None;
        }
        self.sequence = sequence;
        self.observe(event, close_on_hold)
    }

    pub fn observe(&mut self, event: KeyEvent, close_on_hold: bool) -> Option<Action> {
        if event.own_replay {
            return None;
        }
        if self.origin != event.origin {
            // A held key can auto-repeat after the preview takes focus. Only a
            // physical release may turn that repeat into a fresh command.
            self.armed = 0;
            self.space_down = None;
            self.origin = event.origin;
        }
        let bit = 1 << event.key as u8;
        if event.down {
            let repeat = self.held & bit != 0;
            self.held |= bit;
            if event.modified || event.origin == 0 {
                self.armed &= !bit;
                return None;
            }
            if repeat {
                return None;
            }
            self.armed |= bit;
        } else {
            self.held &= !bit;
            let armed = self.armed & bit != 0;
            self.armed &= !bit;
            if !armed || event.modified {
                if event.key == Key::Space {
                    self.space_down = None;
                }
                return None;
            }
        }
        match (event.key, event.down) {
            (Key::Space, true) => {
                self.space_down = Some(event.tick);
                Some(Action::Toggle)
            }
            (Key::Space, false) => {
                let start = self.space_down.take()?;
                (close_on_hold && event.tick.wrapping_sub(start) >= 500)
                    .then_some(Action::CloseAfterHold)
            }
            (Key::Escape, false) => Some(Action::Close),
            (Key::Enter, true) => Some(Action::Open),
            (Key::Arrow, false) => Some(Action::Switch),
            (Key::Reload, true) => Some(Action::Reload),
            (Key::Fullscreen, true) => Some(Action::Fullscreen),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn space(down: bool, tick: u32) -> KeyEvent {
        KeyEvent {
            key: Key::Space,
            down,
            modified: false,
            own_replay: false,
            origin: 10,
            tick,
        }
    }

    #[test]
    fn hold_threshold_repeat_and_wrap() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keyboard.observe(space(true, 1), true), Some(Action::Toggle));
        assert_eq!(keyboard.observe(space(true, 400), true), None);
        assert_eq!(keyboard.observe(space(false, 500), true), None);
        assert_eq!(
            keyboard.observe(space(true, u32::MAX - 400), true),
            Some(Action::Toggle)
        );
        assert_eq!(
            keyboard.observe(space(false, 99), true),
            Some(Action::CloseAfterHold)
        );
    }

    #[test]
    fn focus_changes_and_modifiers_cannot_reuse_an_old_hold() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keyboard.observe(space(true, 1), true), Some(Action::Toggle));
        let release = KeyEvent {
            origin: 11,
            ..space(false, 900)
        };
        assert_eq!(keyboard.observe(release, true), None);
        let modified = KeyEvent {
            modified: true,
            ..space(true, 1000)
        };
        assert_eq!(keyboard.observe(modified, true), None);
        assert_eq!(keyboard.observe(space(false, 1800), true), None);
    }

    #[test]
    fn modified_press_and_repeats_across_focus_do_not_become_commands() {
        let mut state = Keyboard::default();
        for key in [
            Key::Space,
            Key::Enter,
            Key::Arrow,
            Key::Escape,
            Key::Reload,
            Key::Fullscreen,
        ] {
            let press = KeyEvent {
                key,
                modified: true,
                ..space(true, 0)
            };
            assert_eq!(state.observe(press, true), None);
            let repeat = KeyEvent {
                modified: false,
                ..press
            };
            assert_eq!(state.observe(repeat, true), None);
            assert_eq!(
                state.observe(
                    KeyEvent {
                        down: false,
                        ..repeat
                    },
                    true
                ),
                None
            );
            state.observe(repeat, true);
            let elsewhere = KeyEvent {
                origin: 11,
                ..repeat
            };
            assert_eq!(state.observe(elsewhere, true), None);
            assert_eq!(
                state.observe(
                    KeyEvent {
                        down: false,
                        tick: 900,
                        ..elsewhere
                    },
                    true
                ),
                None
            );
        }
    }

    #[test]
    fn replay_repeat_and_session_reset_preserve_one_action_per_press() {
        for (key, down, up) in [
            (Key::Enter, Some(Action::Open), None),
            (Key::Escape, None, Some(Action::Close)),
            (Key::Arrow, None, Some(Action::Switch)),
            (Key::Reload, Some(Action::Reload), None),
            (Key::Fullscreen, Some(Action::Fullscreen), None),
            (
                Key::Space,
                Some(Action::Toggle),
                Some(Action::CloseAfterHold),
            ),
        ] {
            let mut state = Keyboard::default();
            let press = KeyEvent {
                key,
                ..space(true, 10)
            };
            let release = KeyEvent {
                key,
                ..space(false, 760)
            };
            assert_eq!(
                state.observe(
                    KeyEvent {
                        own_replay: true,
                        ..press
                    },
                    true
                ),
                None
            );
            assert_eq!(state.observe(press, true), down);
            assert_eq!(
                state.observe(
                    KeyEvent {
                        own_replay: true,
                        origin: 99,
                        ..release
                    },
                    true
                ),
                None
            );
            assert_eq!(state.observe(press, true), None);
            assert_eq!(state.observe(release, true), up);
            assert_eq!(state.observe(release, true), None);
            assert_eq!(state.observe(press, true), down);
            state.reset();
            assert_eq!(state.observe(release, true), None);
            assert_eq!(state.observe(press, true), down);
            assert_eq!(
                state.observe(
                    KeyEvent {
                        modified: true,
                        ..release
                    },
                    true
                ),
                None
            );
        }
    }

    #[test]
    fn disabled_hold_and_unknown_foreground_never_trigger_release() {
        let mut state = Keyboard::default();
        assert_eq!(
            state.observe(
                KeyEvent {
                    origin: 0,
                    ..space(true, 0)
                },
                true
            ),
            None
        );
        assert_eq!(state.observe(space(false, 1000), true), None);
        assert_eq!(
            state.observe(space(true, 2000), false),
            Some(Action::Toggle)
        );
        assert_eq!(state.observe(space(false, 4000), false), None);
    }

    #[test]
    fn session_boundary_rejects_queued_and_duplicate_keys() {
        let mut state = Keyboard::default();
        state.reset_before(5);
        assert_eq!(state.observe_ordered(3, space(true, 1), true), None);
        assert_eq!(
            state.observe_ordered(6, space(true, 2), true),
            Some(Action::Toggle)
        );
        assert_eq!(state.observe_ordered(6, space(false, 900), true), None);
        state.reset_before(9);
        assert_eq!(state.observe_ordered(8, space(false, 901), true), None);
        assert_eq!(state.observe_ordered(10, space(false, 902), true), None);
    }
}
