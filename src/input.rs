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
    origin: isize,
    held: u8,
    space_down: Option<u32>,
}

impl Keyboard {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn observe(&mut self, event: KeyEvent, close_on_hold: bool) -> Option<Action> {
        if event.own_replay {
            return None;
        }
        if self.origin != event.origin {
            self.reset();
            self.origin = event.origin;
        }
        let bit = 1 << event.key as u8;
        if event.down {
            if self.held & bit != 0 || event.modified {
                return None;
            }
            self.held |= bit;
        } else {
            let was_held = self.held & bit != 0;
            self.held &= !bit;
            if !was_held {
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
                (close_on_hold && event.tick.wrapping_sub(start) >= 750)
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
        assert_eq!(keyboard.observe(space(true, 700), true), None);
        assert_eq!(keyboard.observe(space(false, 750), true), None);
        assert_eq!(
            keyboard.observe(space(true, u32::MAX - 500), true),
            Some(Action::Toggle)
        );
        assert_eq!(
            keyboard.observe(space(false, 249), true),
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
}
