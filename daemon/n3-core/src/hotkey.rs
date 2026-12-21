//! Chord parser for both Win32 Virtual Keys (`SendInput`) and USB HID Boot Keyboard
//! reports (V3 firmware `CRT\0\0KEY` hardware keyboard, Usage IDs `<= 0x65`).

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VkChord {
    pub modifiers: Vec<u16>,
    pub key: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidChord {
    pub modifier_mask: u8,
    pub usage_ids: Vec<u8>,
}

impl HidChord {
    /// Convert into an 8-byte standard USB HID Boot Keyboard report.
    pub fn to_boot_report(&self) -> [u8; 8] {
        let mut r = [0u8; 8];
        r[0] = self.modifier_mask;
        for (i, &u) in self.usage_ids.iter().take(6).enumerate() {
            r[2 + i] = u;
        }
        r
    }
}

// Win32 Virtual-Key constants (kept pure so n3-core builds cleanly on all targets)
pub const VK_BACK: u16 = 0x08;
pub const VK_TAB: u16 = 0x09;
pub const VK_RETURN: u16 = 0x0D;
pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12; // Alt
pub const VK_ESCAPE: u16 = 0x1B;
pub const VK_SPACE: u16 = 0x20;
pub const VK_PRIOR: u16 = 0x21; // PageUp
pub const VK_NEXT: u16 = 0x22; // PageDown
pub const VK_END: u16 = 0x23;
pub const VK_HOME: u16 = 0x24;
pub const VK_LEFT: u16 = 0x25;
pub const VK_UP: u16 = 0x26;
pub const VK_RIGHT: u16 = 0x27;
pub const VK_DOWN: u16 = 0x28;
pub const VK_SNAPSHOT: u16 = 0x2C; // PrintScreen
pub const VK_INSERT: u16 = 0x2D;
pub const VK_DELETE: u16 = 0x2E;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_VOLUME_MUTE: u16 = 0xAD;
pub const VK_VOLUME_DOWN: u16 = 0xAE;
pub const VK_VOLUME_UP: u16 = 0xAF;
pub const VK_MEDIA_NEXT_TRACK: u16 = 0xB0;
pub const VK_MEDIA_PREV_TRACK: u16 = 0xB1;
pub const VK_MEDIA_STOP: u16 = 0xB2;
pub const VK_MEDIA_PLAY_PAUSE: u16 = 0xB3;
pub const VK_OEM_PLUS: u16 = 0xBB;
pub const VK_OEM_COMMA: u16 = 0xBC;
pub const VK_OEM_MINUS: u16 = 0xBD;
pub const VK_OEM_PERIOD: u16 = 0xBE;
pub const VK_OEM_2: u16 = 0xBF; // /
pub const VK_OEM_3: u16 = 0xC0; // `
pub const VK_OEM_4: u16 = 0xDB; // [
pub const VK_OEM_5: u16 = 0xDC; // \
pub const VK_OEM_6: u16 = 0xDD; // ]
pub const VK_OEM_7: u16 = 0xDE; // '
pub const VK_OEM_1: u16 = 0xBA; // ;

/// Parse a human-friendly chord like `"Ctrl+Shift+Esc"`, `"Win+Shift+S"`, `"Left"`, `"F13"`.
pub fn parse_vk_chord(spec: &str) -> Result<VkChord, String> {
    let parts: Vec<&str> = spec
        .split('+')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err("empty hotkey".into());
    }

    let mut modifiers = Vec::new();
    let mut main_key: Option<u16> = None;

    for (idx, raw) in parts.iter().enumerate() {
        let lower = raw.to_ascii_lowercase();
        let is_last = idx + 1 == parts.len();

        if !is_last {
            if let Some(m) = parse_vk_modifier(&lower) {
                if !modifiers.contains(&m) {
                    modifiers.push(m);
                }
                continue;
            }
        }
        if let Some(k) = parse_vk_key(&lower) {
            if main_key.is_some() {
                return Err(format!("multiple main keys in chord '{spec}'"));
            }
            main_key = Some(k);
        } else if let Some(m) = parse_vk_modifier(&lower) {
            main_key = Some(m);
        } else {
            return Err(format!("unknown key token '{raw}' in '{spec}'"));
        }
    }

    let key = main_key.ok_or_else(|| format!("no main key in '{spec}'"))?;
    Ok(VkChord { modifiers, key })
}

fn parse_vk_modifier(tok: &str) -> Option<u16> {
    match tok {
        "ctrl" | "control" | "lctrl" | "rctrl" => Some(VK_CONTROL),
        "shift" | "lshift" | "rshift" => Some(VK_SHIFT),
        "alt" | "lalt" | "ralt" | "menu" => Some(VK_MENU),
        "win" | "lwin" | "meta" | "super" | "gui" => Some(VK_LWIN),
        _ => None,
    }
}

fn parse_vk_key(tok: &str) -> Option<u16> {
    if tok.len() == 1 {
        let b = tok.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return Some((b - b'a' + b'A') as u16);
        }
        if b.is_ascii_digit() {
            return Some(b as u16);
        }
        return match b as char {
            '-' => Some(VK_OEM_MINUS),
            '=' => Some(VK_OEM_PLUS),
            '[' => Some(VK_OEM_4),
            ']' => Some(VK_OEM_6),
            '\\' => Some(VK_OEM_5),
            ';' => Some(VK_OEM_1),
            '\'' => Some(VK_OEM_7),
            ',' => Some(VK_OEM_COMMA),
            '.' => Some(VK_OEM_PERIOD),
            '/' => Some(VK_OEM_2),
            '`' => Some(VK_OEM_3),
            _ => None,
        };
    }

    if let Some(rest) = tok.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u16>() {
            if (1..=24).contains(&n) {
                return Some(0x70 + (n - 1)); // VK_F1..VK_F24
            }
        }
    }

    if let Some(hex) = tok.strip_prefix("0x") {
        if let Ok(v) = u16::from_str_radix(hex, 16) {
            if (1..=0xFE).contains(&v) {
                return Some(v);
            }
        }
    }

    match tok {
        "plus" => Some(VK_OEM_PLUS),
        "minus" => Some(VK_OEM_MINUS),
        "esc" | "escape" => Some(VK_ESCAPE),
        "enter" | "return" => Some(VK_RETURN),
        "tab" => Some(VK_TAB),
        "space" => Some(VK_SPACE),
        "backspace" | "bksp" => Some(VK_BACK),
        "del" | "delete" => Some(VK_DELETE),
        "ins" | "insert" => Some(VK_INSERT),
        "home" => Some(VK_HOME),
        "end" => Some(VK_END),
        "pgup" | "pageup" => Some(VK_PRIOR),
        "pgdn" | "pagedown" => Some(VK_NEXT),
        "left" => Some(VK_LEFT),
        "up" => Some(VK_UP),
        "right" => Some(VK_RIGHT),
        "down" => Some(VK_DOWN),
        "printscreen" | "prtsc" => Some(VK_SNAPSHOT),
        "mediaplay" | "playpause" => Some(VK_MEDIA_PLAY_PAUSE),
        "medianext" | "nexttrack" => Some(VK_MEDIA_NEXT_TRACK),
        "mediaprev" | "prevtrack" => Some(VK_MEDIA_PREV_TRACK),
        "mediastop" => Some(VK_MEDIA_STOP),
        "volup" | "volumeup" => Some(VK_VOLUME_UP),
        "voldown" | "volumedown" => Some(VK_VOLUME_DOWN),
        "volmute" | "mute" => Some(VK_VOLUME_MUTE),
        _ => None,
    }
}

/// Parse a chord into a USB HID Boot Keyboard report (`Usage ID <= 0x65`, matching N3 EP2 descriptor).
pub fn parse_hid_chord(spec: &str) -> Result<HidChord, String> {
    let parts: Vec<&str> = spec
        .split('+')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err("empty hardware key chord".into());
    }

    let mut modifier_mask: u8 = 0;
    let mut usage_ids: Vec<u8> = Vec::new();

    for raw in parts {
        let lower = raw.to_ascii_lowercase();
        if let Some(bit) = parse_hid_modifier(&lower) {
            modifier_mask |= bit;
        } else if let Some(usage) = parse_hid_usage(&lower) {
            if usage > 0x65 {
                return Err(format!(
                    "HID usage 0x{usage:02X} ('{raw}') exceeds N3 boot keyboard max 0x65"
                ));
            }
            if !usage_ids.contains(&usage) {
                usage_ids.push(usage);
            }
        } else {
            return Err(format!("unknown HID key token '{raw}' in '{spec}'"));
        }
    }

    if modifier_mask == 0 && usage_ids.is_empty() {
        return Err(format!("no keys in '{spec}'"));
    }
    if usage_ids.len() > 6 {
        return Err(format!(
            "HID boot keyboard report supports at most 6 simultaneous keys (got {})",
            usage_ids.len()
        ));
    }
    Ok(HidChord {
        modifier_mask,
        usage_ids,
    })
}

fn parse_hid_modifier(tok: &str) -> Option<u8> {
    match tok {
        "ctrl" | "control" | "lctrl" => Some(0x01),
        "shift" | "lshift" => Some(0x02),
        "alt" | "lalt" => Some(0x04),
        "win" | "lwin" | "meta" | "super" | "gui" => Some(0x08),
        "rctrl" => Some(0x10),
        "rshift" => Some(0x20),
        "ralt" => Some(0x40),
        "rwin" | "rmeta" | "rgui" => Some(0x80),
        _ => None,
    }
}

fn parse_hid_usage(tok: &str) -> Option<u8> {
    if tok.len() == 1 {
        let b = tok.as_bytes()[0];
        if b.is_ascii_lowercase() {
            return Some(0x04 + (b - b'a'));
        }
        if (b'1'..=b'9').contains(&b) {
            return Some(0x1E + (b - b'1'));
        }
        return match b as char {
            '0' => Some(0x27),
            '-' => Some(0x2D),
            '=' => Some(0x2E),
            '[' => Some(0x2F),
            ']' => Some(0x30),
            '\\' => Some(0x31),
            ';' => Some(0x33),
            '\'' => Some(0x34),
            '`' => Some(0x35),
            ',' => Some(0x36),
            '.' => Some(0x37),
            '/' => Some(0x38),
            _ => None,
        };
    }

    if let Some(rest) = tok.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u8>() {
            if (1..=12).contains(&n) {
                return Some(0x3A + (n - 1)); // F1..F12 (0x3A..0x45)
            }
        }
    }

    if let Some(hex) = tok.strip_prefix("0x") {
        if let Ok(v) = u8::from_str_radix(hex, 16) {
            return Some(v);
        }
    }

    match tok {
        "plus" => Some(0x2E),
        "minus" => Some(0x2D),
        "enter" | "return" => Some(0x28),
        "esc" | "escape" => Some(0x29),
        "backspace" | "bksp" => Some(0x2A),
        "tab" => Some(0x2B),
        "space" => Some(0x2C),
        "capslock" => Some(0x39),
        "printscreen" | "prtsc" => Some(0x46),
        "scrolllock" => Some(0x47),
        "pause" => Some(0x48),
        "ins" | "insert" => Some(0x49),
        "home" => Some(0x4A),
        "pgup" | "pageup" => Some(0x4B),
        "del" | "delete" => Some(0x4C),
        "end" => Some(0x4D),
        "pgdn" | "pagedown" => Some(0x4E),
        "right" => Some(0x4F),
        "left" => Some(0x50),
        "down" => Some(0x51),
        "up" => Some(0x52),
        "menu" | "app" => Some(0x65),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vk_chords() {
        let c = parse_vk_chord("Ctrl+Shift+Esc").unwrap();
        assert_eq!(c.modifiers, vec![VK_CONTROL, VK_SHIFT]);
        assert_eq!(c.key, VK_ESCAPE);

        let s = parse_vk_chord("Win+Shift+S").unwrap();
        assert_eq!(s.modifiers, vec![VK_LWIN, VK_SHIFT]);
        assert_eq!(s.key, b'S' as u16);

        let f = parse_vk_chord("F13").unwrap();
        assert!(f.modifiers.is_empty());
        assert_eq!(f.key, 0x7C);
    }

    #[test]
    fn parses_hid_chords() {
        let c = parse_hid_chord("Ctrl+Shift+Esc").unwrap();
        assert_eq!(c.to_boot_report(), [0x03, 0x00, 0x29, 0, 0, 0, 0, 0]);

        let a = parse_hid_chord("Win+Shift+S").unwrap();
        assert_eq!(a.to_boot_report(), [0x0A, 0x00, 0x16, 0, 0, 0, 0, 0]);

        assert!(parse_hid_chord("0x68").is_err()); // > 0x65 rejected
    }
}
