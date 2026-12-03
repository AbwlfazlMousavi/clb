//! The fixed set of keys that can be pressed in a session from outside (Telegram buttons,
//! `clb key`). Ctrl+C is deliberately not here: closing a session has its own command.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Digit(u8),
    Up,
    Down,
    Left,
    Right,
    Enter,
    Escape,
    Tab,
    ShiftTab,
    Space,
    Backspace,
    PageUp,
    PageDown,
    /// Ctrl+Home and Ctrl+End: the start of the conversation and its latest message, in Claude's
    /// full-screen mode (where Claude itself scrolls the conversation).
    Top,
    Bottom,
    /// Ctrl+X Ctrl+S: Claude sends the queued messages, and what is in the input box, right away
    /// instead of after the running step.
    SendNow,
}

impl Key {
    /// Every key there is. The page must offer each of them (a test checks that).
    pub fn all() -> Vec<Key> {
        let mut keys: Vec<Key> = (0..=9).map(Key::Digit).collect();
        keys.extend([
            Key::Up,
            Key::Down,
            Key::Left,
            Key::Right,
            Key::Enter,
            Key::Escape,
            Key::Tab,
            Key::ShiftTab,
            Key::Space,
            Key::Backspace,
            Key::PageUp,
            Key::PageDown,
            Key::Top,
            Key::Bottom,
            Key::SendNow,
        ]);
        keys
    }

    pub fn parse(s: &str) -> Option<Key> {
        let lower = s.to_ascii_lowercase();
        Some(match lower.as_str() {
            "up" => Key::Up,
            "down" => Key::Down,
            "left" => Key::Left,
            "right" => Key::Right,
            "enter" | "return" => Key::Enter,
            "esc" | "escape" => Key::Escape,
            "tab" => Key::Tab,
            "stab" | "shift-tab" | "shift+tab" | "btab" => Key::ShiftTab,
            "space" => Key::Space,
            "bs" | "backspace" => Key::Backspace,
            "pgup" | "pageup" => Key::PageUp,
            "pgdn" | "pagedown" => Key::PageDown,
            "top" | "start" | "home" => Key::Top,
            "bottom" | "latest" | "end" => Key::Bottom,
            "now" | "sendnow" | "send-now" => Key::SendNow,
            d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => Key::Digit(d.as_bytes()[0] - b'0'),
            _ => return None,
        })
    }

    /// The short name used in button data and in the event file.
    pub fn code(&self) -> String {
        match self {
            Key::Digit(d) => d.to_string(),
            Key::Up => "up".into(),
            Key::Down => "down".into(),
            Key::Left => "left".into(),
            Key::Right => "right".into(),
            Key::Enter => "enter".into(),
            Key::Escape => "esc".into(),
            Key::Tab => "tab".into(),
            Key::ShiftTab => "stab".into(),
            Key::Space => "space".into(),
            Key::Backspace => "bs".into(),
            Key::PageUp => "pgup".into(),
            Key::PageDown => "pgdn".into(),
            Key::Top => "top".into(),
            Key::Bottom => "bottom".into(),
            Key::SendNow => "now".into(),
        }
    }

    /// What is pressed for the key, in tmux's names: one key, or two for `SendNow`.
    pub fn presses(&self) -> Vec<String> {
        match self {
            Key::SendNow => vec!["C-x".into(), "C-s".into()],
            other => vec![other.tmux()],
        }
    }

    /// The name tmux knows the key by (the first one, for a key that is two presses).
    pub fn tmux(&self) -> String {
        match self {
            Key::Digit(d) => d.to_string(),
            Key::Up => "Up".into(),
            Key::Down => "Down".into(),
            Key::Left => "Left".into(),
            Key::Right => "Right".into(),
            Key::Enter => "Enter".into(),
            Key::Escape => "Escape".into(),
            Key::Tab => "Tab".into(),
            Key::ShiftTab => "BTab".into(),
            Key::Space => "Space".into(),
            Key::Backspace => "BSpace".into(),
            Key::PageUp => "PPage".into(),
            Key::PageDown => "NPage".into(),
            Key::Top => "C-Home".into(),
            Key::Bottom => "C-End".into(),
            Key::SendNow => "C-x".into(),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Key::Digit(d) => d.to_string(),
            Key::Up => "↑".into(),
            Key::Down => "↓".into(),
            Key::Left => "←".into(),
            Key::Right => "→".into(),
            Key::Enter => "Enter".into(),
            Key::Escape => "Esc".into(),
            Key::Tab => "Tab".into(),
            Key::ShiftTab => "⇧Tab".into(),
            Key::Space => "Space".into(),
            Key::Backspace => "⌫".into(),
            Key::PageUp => "PgUp".into(),
            Key::PageDown => "PgDn".into(),
            Key::Top => "Start".into(),
            Key::Bottom => "Latest".into(),
            Key::SendNow => "Send now".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip() {
        assert_eq!(Key::all().len(), 25);
        for key in Key::all() {
            assert_eq!(Key::parse(&key.code()), Some(key));
        }
    }

    #[test]
    fn nothing_else_is_a_key() {
        for bad in ["C-c", "ctrl+c", "12", "", "kill-server", "Enter;", "a"] {
            assert_eq!(Key::parse(bad), None, "{bad}");
        }
    }
}
