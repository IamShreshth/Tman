use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionMode {
    Nav,
    Shell,
}

#[derive(Clone, Debug)]
pub struct ToggleKey {
    code: KeyCode,
    modifiers: KeyModifiers,
}

impl ToggleKey {
    pub fn parse(spec: &str) -> Result<Self, String> {
        let normalized = spec.trim().to_ascii_lowercase();
        let parts: Vec<_> = normalized.split('+').collect();
        let (key, modifiers) = parts
            .split_last()
            .ok_or_else(|| "key is empty".to_string())?;
        let mut flags = KeyModifiers::NONE;
        for modifier in modifiers {
            let flag = match *modifier {
                "ctrl" | "control" => KeyModifiers::CONTROL,
                "alt" | "option" => KeyModifiers::ALT,
                "shift" => KeyModifiers::SHIFT,
                other => return Err(format!("unsupported modifier '{other}'")),
            };
            if flags.contains(flag) {
                return Err(format!("duplicate modifier '{modifier}'"));
            }
            flags |= flag;
        }
        let code = match *key {
            "space" => KeyCode::Char(' '),
            "backslash" if flags.contains(KeyModifiers::CONTROL) => KeyCode::Char('4'),
            "backslash" => KeyCode::Char('\\'),
            "escape" | "esc" => KeyCode::Esc,
            "enter" | "return" => KeyCode::Enter,
            "tab" => KeyCode::Tab,
            key if key.len() == 1 => {
                let character = key.chars().next().unwrap();
                KeyCode::Char(if flags.contains(KeyModifiers::SHIFT) {
                    character.to_ascii_uppercase()
                } else {
                    character
                })
            }
            key if key.starts_with('f') => {
                let number = key[1..]
                    .parse::<u8>()
                    .map_err(|_| format!("invalid function key '{key}'"))?;
                match number {
                    1..=12 => KeyCode::F(number),
                    _ => return Err(format!("unsupported function key '{key}'")),
                }
            }
            other => return Err(format!("unsupported key '{other}'")),
        };
        Ok(Self {
            code,
            modifiers: flags,
        })
    }

    pub fn matches(&self, event: KeyEvent) -> bool {
        event.code == self.code && event.modifiers == self.modifiers
    }

    /// A toggle such as `shift+s` is also an ordinary character, so it can never be typed into the
    /// embedded shell (e.g. a capital S in a commit message flips focus to the HUD).
    pub fn steals_typing(&self) -> bool {
        matches!(self.code, KeyCode::Char(_))
            && !self.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    }
}

pub fn encode_key(event: KeyEvent, application_cursor: bool) -> Vec<u8> {
    let control = event.modifiers.contains(KeyModifiers::CONTROL);
    let alt = event.modifiers.contains(KeyModifiers::ALT);
    // xterm modifier parameter: 1 + Shift(1) + Alt(2) + Ctrl(4). Keys that have a CSI form carry
    // it there (Ctrl+Left = ESC[1;5D), so word-jumps and selections work in the embedded shell.
    let modifier = 1
        + u8::from(event.modifiers.contains(KeyModifiers::SHIFT))
        + 2 * u8::from(alt)
        + 4 * u8::from(control);
    let csi_letter = |letter: u8| -> Vec<u8> { format!("\x1b[1;{modifier}{}", letter as char).into_bytes() };
    let csi_tilde = |code: u8| -> Vec<u8> {
        if modifier > 1 { format!("\x1b[{code};{modifier}~") } else { format!("\x1b[{code}~") }.into_bytes()
    };
    let cursor_key = |letter: u8| -> Vec<u8> {
        if modifier > 1 { csi_letter(letter) } else { arrow(letter, application_cursor) }
    };
    let mut bytes = match event.code {
        KeyCode::Up => return cursor_key(b'A'),
        KeyCode::Down => return cursor_key(b'B'),
        KeyCode::Right => return cursor_key(b'C'),
        KeyCode::Left => return cursor_key(b'D'),
        KeyCode::Home if modifier > 1 => return csi_letter(b'H'),
        KeyCode::End if modifier > 1 => return csi_letter(b'F'),
        KeyCode::Home => return b"\x1b[H".to_vec(),
        KeyCode::End => return b"\x1b[F".to_vec(),
        KeyCode::PageUp => return csi_tilde(5),
        KeyCode::PageDown => return csi_tilde(6),
        KeyCode::Delete => return csi_tilde(3),
        KeyCode::Insert => return csi_tilde(2),
        KeyCode::F(number @ 1..=4) if modifier > 1 => return csi_letter(b'P' + number - 1),
        KeyCode::F(number @ 1..=4) => return vec![0x1b, b'O', b'P' + number - 1],
        KeyCode::F(number @ 5..=12) => {
            return csi_tilde(match number {
                5 => 15,
                6 => 17,
                7 => 18,
                8 => 19,
                9 => 20,
                10 => 21,
                11 => 23,
                12 => 24,
                _ => unreachable!(),
            });
        }
        KeyCode::Char(character) => {
            if control {
                control_character(character).into_iter().collect()
            } else {
                let mut encoded = [0; 4];
                character.encode_utf8(&mut encoded).as_bytes().to_vec()
            }
        }
        KeyCode::Enter => b"\r".to_vec(),
        // Ctrl+Backspace sends ^H like xterm, which shells commonly bind to delete-word.
        KeyCode::Backspace if control => vec![0x08],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Tab => b"\t".to_vec(),
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Esc => vec![0x1b],
        _ => Vec::new(),
    };
    if alt && !bytes.is_empty() {
        bytes.insert(0, 0x1b);
    }
    bytes
}

pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let mut bytes = b"\x1b[200~".to_vec();
        bytes.extend_from_slice(text.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        bytes
    } else {
        text.as_bytes().to_vec()
    }
}

pub fn encode_mouse(
    event: MouseEvent,
    encoding: vt100::MouseProtocolEncoding,
) -> Vec<u8> {
    let (mut code, released) = match event.kind {
        MouseEventKind::Down(button) => (mouse_button_code(button), false),
        MouseEventKind::Up(button) => (mouse_button_code(button), true),
        MouseEventKind::Drag(button) => (mouse_button_code(button) + 32, false),
        MouseEventKind::Moved => (35, false),
        MouseEventKind::ScrollUp => (64, false),
        MouseEventKind::ScrollDown => (65, false),
        MouseEventKind::ScrollLeft => (66, false),
        MouseEventKind::ScrollRight => (67, false),
    };
    if event.modifiers.contains(KeyModifiers::SHIFT) {
        code += 4;
    }
    if event.modifiers.contains(KeyModifiers::ALT) {
        code += 8;
    }
    if event.modifiers.contains(KeyModifiers::CONTROL) {
        code += 16;
    }
    let column = event.column.saturating_add(1);
    let row = event.row.saturating_add(1);
    match encoding {
        vt100::MouseProtocolEncoding::Sgr => format!(
            "\x1b[<{code};{column};{row}{}",
            if released { 'm' } else { 'M' }
        )
        .into_bytes(),
        vt100::MouseProtocolEncoding::Default => {
            let code = if released { 3 + (code & 28) } else { code };
            vec![
                0x1b,
                b'[',
                b'M',
                legacy_mouse_byte(code),
                legacy_mouse_byte(column),
                legacy_mouse_byte(row),
            ]
        }
        vt100::MouseProtocolEncoding::Utf8 => {
            let code = if released { 3 + (code & 28) } else { code };
            let mut bytes = b"\x1b[M".to_vec();
            push_mouse_utf8(&mut bytes, code.saturating_add(32));
            push_mouse_utf8(&mut bytes, column.saturating_add(32));
            push_mouse_utf8(&mut bytes, row.saturating_add(32));
            bytes
        }
    }
}

fn legacy_mouse_byte(value: u16) -> u8 {
    value.saturating_add(32).min(u16::from(u8::MAX)) as u8
}

fn mouse_button_code(button: MouseButton) -> u16 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

fn push_mouse_utf8(bytes: &mut Vec<u8>, value: u16) {
    if let Some(character) = char::from_u32(u32::from(value)) {
        let mut encoded = [0; 4];
        bytes.extend_from_slice(character.encode_utf8(&mut encoded).as_bytes());
    }
}

fn arrow(final_byte: u8, application_cursor: bool) -> Vec<u8> {
    if application_cursor {
        vec![0x1b, b'O', final_byte]
    } else {
        vec![0x1b, b'[', final_byte]
    }
}

fn control_character(character: char) -> Option<u8> {
    let character = character.to_ascii_lowercase();
    if character.is_ascii_lowercase() {
        Some((character as u8) & 0x1f)
    } else {
        match character {
            ' ' | '@' => Some(0x00),
            '[' => Some(0x1b),
            '4' => Some(0x1c),
            '5' => Some(0x1d),
            '6' => Some(0x1e),
            '7' => Some(0x1f),
            '\\' => Some(0x1c),
            ']' => Some(0x1d),
            '^' => Some(0x1e),
            '_' => Some(0x1f),
            '?' => Some(0x7f),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn parses_and_matches_default_toggle_key() {
        let toggle = ToggleKey::parse("shift+s").unwrap();
        assert!(toggle.matches(key(KeyCode::Char('S'), KeyModifiers::SHIFT)));
        assert!(!toggle.matches(key(KeyCode::Char('s'), KeyModifiers::NONE)));

        let custom = ToggleKey::parse("alt+space").unwrap();
        assert!(custom.matches(key(KeyCode::Char(' '), KeyModifiers::ALT)));

        let control_backslash = ToggleKey::parse("ctrl+backslash").unwrap();
        assert!(control_backslash.matches(key(KeyCode::Char('4'), KeyModifiers::CONTROL)));

        // crossterm reports the NUL byte terminals send for Ctrl+Space as Char(' ') + CONTROL.
        let control_space = ToggleKey::parse("ctrl+space").unwrap();
        assert!(control_space.matches(key(KeyCode::Char(' '), KeyModifiers::CONTROL)));
        assert!(!control_space.matches(key(KeyCode::Char(' '), KeyModifiers::NONE)));
    }

    #[test]
    fn flags_toggle_keys_that_collide_with_typing() {
        assert!(ToggleKey::parse("shift+s").unwrap().steals_typing());
        assert!(ToggleKey::parse("x").unwrap().steals_typing());
        assert!(!ToggleKey::parse("ctrl+space").unwrap().steals_typing());
        assert!(!ToggleKey::parse("alt+s").unwrap().steals_typing());
        assert!(!ToggleKey::parse("f12").unwrap().steals_typing());
    }

    #[test]
    fn encodes_control_alt_unicode_and_application_cursor_keys() {
        assert_eq!(
            encode_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL), false),
            b"\x03"
        );
        assert_eq!(
            encode_key(key(KeyCode::Char('4'), KeyModifiers::CONTROL), false),
            b"\x1c"
        );
        assert_eq!(
            encode_key(key(KeyCode::Char('x'), KeyModifiers::ALT), false),
            b"\x1bx"
        );
        assert_eq!(
            encode_key(key(KeyCode::Char('é'), KeyModifiers::NONE), false),
            "é".as_bytes()
        );
        assert_eq!(
            encode_key(key(KeyCode::Up, KeyModifiers::NONE), false),
            b"\x1b[A"
        );
        assert_eq!(
            encode_key(key(KeyCode::Up, KeyModifiers::NONE), true),
            b"\x1bOA"
        );
        assert_eq!(
            encode_key(key(KeyCode::F(12), KeyModifiers::NONE), false),
            b"\x1b[24~"
        );
    }

    #[test]
    fn keeps_modifiers_on_cursor_and_editing_keys() {
        let enc = |code, mods| encode_key(key(code, mods), false);
        assert_eq!(enc(KeyCode::Left, KeyModifiers::CONTROL), b"\x1b[1;5D");
        assert_eq!(enc(KeyCode::Right, KeyModifiers::ALT), b"\x1b[1;3C");
        assert_eq!(enc(KeyCode::Up, KeyModifiers::SHIFT), b"\x1b[1;2A");
        assert_eq!(enc(KeyCode::End, KeyModifiers::SHIFT | KeyModifiers::CONTROL), b"\x1b[1;6F");
        assert_eq!(enc(KeyCode::Delete, KeyModifiers::CONTROL), b"\x1b[3;5~");
        assert_eq!(enc(KeyCode::Delete, KeyModifiers::NONE), b"\x1b[3~");
        assert_eq!(enc(KeyCode::F(1), KeyModifiers::SHIFT), b"\x1b[1;2P");
        assert_eq!(enc(KeyCode::Backspace, KeyModifiers::CONTROL), b"\x08");
        assert_eq!(enc(KeyCode::Backspace, KeyModifiers::ALT), b"\x1b\x7f");
        // Modified cursor keys never use the application-cursor (SS3) form.
        assert_eq!(encode_key(key(KeyCode::Left, KeyModifiers::CONTROL), true), b"\x1b[1;5D");
    }

    #[test]
    fn wraps_paste_only_when_bracketed_mode_is_active() {
        assert_eq!(encode_paste("paste", false), b"paste");
        assert_eq!(encode_paste("paste", true), b"\x1b[200~paste\x1b[201~");
    }

    #[test]
    fn encodes_mouse_wheel_for_sgr_and_legacy_modes() {
        let event = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 4,
            row: 2,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            encode_mouse(event, vt100::MouseProtocolEncoding::Sgr),
            b"\x1b[<64;5;3M"
        );
        assert_eq!(
            encode_mouse(event, vt100::MouseProtocolEncoding::Default),
            b"\x1b[M`%#"
        );
    }
}
