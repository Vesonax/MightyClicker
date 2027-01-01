//! Virtual-key names: mapping between Win32 virtual-key codes and the human-readable
//! names used in the configuration file and the UI.
//!
//! Letters and digits use their literal character (`E`, `5`); everything else has a
//! stable ASCII name (`F2`, `Space`, `LBracket`, `Num0`, ...). Parsing is case-insensitive.

pub type Vk = u32;

pub const VK_BACK: Vk = 0x08;
pub const VK_TAB: Vk = 0x09;
pub const VK_RETURN: Vk = 0x0D;
pub const VK_SHIFT: Vk = 0x10;
pub const VK_CONTROL: Vk = 0x11;
pub const VK_MENU: Vk = 0x12;
pub const VK_PAUSE: Vk = 0x13;
pub const VK_CAPITAL: Vk = 0x14;
pub const VK_ESCAPE: Vk = 0x1B;
pub const VK_SPACE: Vk = 0x20;
pub const VK_LWIN: Vk = 0x5B;
pub const VK_RWIN: Vk = 0x5C;
pub const VK_NUMPAD0: Vk = 0x60;
pub const VK_F1: Vk = 0x70;
pub const VK_F24: Vk = 0x87;
pub const VK_NUMLOCK: Vk = 0x90;
pub const VK_LSHIFT: Vk = 0xA0;
pub const VK_OEM_1: Vk = 0xBA;

/// Named keys: (virtual-key code, config name, display name).
const NAMED: &[(Vk, &str, &str)] = &[
    (VK_BACK, "Backspace", "Backspace"),
    (VK_TAB, "Tab", "Tab"),
    (VK_RETURN, "Enter", "Enter"),
    (VK_SHIFT, "Shift", "Shift"),
    (VK_CONTROL, "Ctrl", "Ctrl"),
    (VK_MENU, "Alt", "Alt"),
    (VK_PAUSE, "Pause", "Pause"),
    (VK_CAPITAL, "CapsLock", "Caps Lock"),
    (VK_ESCAPE, "Esc", "Esc"),
    (VK_SPACE, "Space", "Space"),
    (0x21, "PageUp", "Page Up"),
    (0x22, "PageDown", "Page Down"),
    (0x23, "End", "End"),
    (0x24, "Home", "Home"),
    (0x25, "Left", "Left"),
    (0x26, "Up", "Up"),
    (0x27, "Right", "Right"),
    (0x28, "Down", "Down"),
    (0x2C, "PrintScreen", "PrtScn"),
    (0x2D, "Insert", "Ins"),
    (0x2E, "Delete", "Del"),
    (VK_LWIN, "LWin", "L Win"),
    (VK_RWIN, "RWin", "R Win"),
    (0x5D, "Menu", "Menu"),
    (0x6A, "NumMultiply", "Num *"),
    (0x6B, "NumAdd", "Num +"),
    (0x6D, "NumSubtract", "Num -"),
    (0x6E, "NumDecimal", "Num ."),
    (0x6F, "NumDivide", "Num /"),
    (VK_NUMLOCK, "NumLock", "Num Lock"),
    (0x91, "ScrollLock", "Scroll Lock"),
    (VK_LSHIFT, "LShift", "L Shift"),
    (0xA1, "RShift", "R Shift"),
    (0xA2, "LCtrl", "L Ctrl"),
    (0xA3, "RCtrl", "R Ctrl"),
    (0xA4, "LAlt", "L Alt"),
    (0xA5, "RAlt", "R Alt"),
    (VK_OEM_1, "Semicolon", ";"),
    (0xBB, "Equal", "="),
    (0xBC, "Comma", ","),
    (0xBD, "Minus", "-"),
    (0xBE, "Period", "."),
    (0xBF, "Slash", "/"),
    (0xC0, "Backquote", "`"),
    (0xDB, "LBracket", "["),
    (0xDC, "Backslash", "\\"),
    (0xDD, "RBracket", "]"),
    (0xDE, "Quote", "'"),
    (0xE2, "Oem102", "<>"),
];

fn named_index(vk: Vk) -> Option<usize> {
    NAMED.iter().position(|&(k, _, _)| k == vk)
}

/// Canonical configuration name for a virtual-key code, e.g. `F2`, `E`, `LBracket`.
pub fn config_name(vk: Vk) -> String {
    match vk {
        0x30..=0x39 => ((b'0' + (vk - 0x30) as u8) as char).to_string(),
        0x41..=0x5A => ((b'A' + (vk - 0x41) as u8) as char).to_string(),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        VK_F1..=VK_F24 => format!("F{}", vk - VK_F1 + 1),
        _ => named_index(vk)
            .map(|i| NAMED[i].1.to_string())
            .unwrap_or_else(|| format!("VK_{:#04X}", vk)),
    }
}

/// Short label for the UI, e.g. `Esc`, `;`, `Num 5`.
pub fn display_name(vk: Vk) -> String {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => config_name(vk),
        0x60..=0x69 => format!("Num {}", vk - 0x60),
        _ => named_index(vk)
            .map(|i| NAMED[i].2.to_string())
            .unwrap_or_else(|| config_name(vk)),
    }
}

fn from_letter_digit(s: &str) -> Option<Vk> {
    let mut chars = s.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let c = c.to_ascii_uppercase();
    match c {
        '0'..='9' => Some(0x30 + (c as u8 - b'0') as Vk),
        'A'..='Z' => Some(0x41 + (c as u8 - b'A') as Vk),
        _ => None,
    }
}

/// Parses a key name from the configuration. Accepts canonical names, the alternative
/// aliases listed above (`Escape`, `Return`, `Numpad0`, `Win`, ...) and raw `0xNN` codes.
pub fn parse(name: &str) -> Option<Vk> {
    let s = name.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(vk) = from_letter_digit(s) {
        return Some(vk);
    }
    let lower = s.to_ascii_lowercase();
    if let Some(hex) = lower
        .strip_prefix("0x")
        .or_else(|| lower.strip_prefix("vk_0x"))
    {
        return u32::from_str_radix(hex, 16)
            .ok()
            .filter(|&v| v > 0 && v < 256);
    }
    if let Some(f) = lower.strip_prefix('f') {
        if let Ok(n) = f.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(VK_F1 + n - 1);
            }
        }
    }
    for &(vk, cfg, display) in NAMED {
        if cfg.eq_ignore_ascii_case(s) || display.eq_ignore_ascii_case(s) {
            return Some(vk);
        }
    }
    // Common aliases.
    Some(match lower.as_str() {
        "escape" => VK_ESCAPE,
        "return" => VK_RETURN,
        "control" => VK_CONTROL,
        "win" | "windows" => VK_LWIN,
        "lwindows" => VK_LWIN,
        "rwindows" => VK_RWIN,
        "printscreen" => 0x2C,
        "del" => 0x2E,
        "ins" => 0x2D,
        "pgup" => 0x21,
        "pgdn" | "pgdown" => 0x22,
        "apps" => 0x5D,
        "multiply" => 0x6A,
        "add" => 0x6B,
        "subtract" => 0x6D,
        "decimal" => 0x6E,
        "divide" => 0x6F,
        "numlock" => VK_NUMLOCK,
        "num+" => 0x6B,
        "num-" => 0x6D,
        "num*" => 0x6A,
        "num/" => 0x6F,
        "num." => 0x6E,
        _ => {
            if let Some(rest) = lower.strip_prefix("numpad") {
                if let Ok(n) = rest.parse::<u32>() {
                    if n <= 9 {
                        return Some(VK_NUMPAD0 + n);
                    }
                }
            }
            if let Some(rest) = lower.strip_prefix("num") {
                if let Ok(n) = rest.parse::<u32>() {
                    if n <= 9 {
                        return Some(VK_NUMPAD0 + n);
                    }
                }
            }
            return None;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_all_keys() {
        for vk in 1..=255 {
            let name = config_name(vk);
            assert_eq!(parse(&name), Some(vk), "{name}");
        }
    }

    #[test]
    fn aliases_and_symbols() {
        assert_eq!(parse("escape"), Some(VK_ESCAPE));
        assert_eq!(parse("Escape"), Some(VK_ESCAPE));
        assert_eq!(parse("f12"), Some(0x7B));
        assert_eq!(parse(";"), Some(VK_OEM_1));
        assert_eq!(parse("numpad5"), Some(0x65));
        assert_eq!(parse("0x5A"), Some(0x5A));
        assert_eq!(parse(""), None);
        assert_eq!(parse("nope"), None);
    }

    #[test]
    fn display_names() {
        assert_eq!(display_name(VK_ESCAPE), "Esc");
        assert_eq!(display_name(VK_OEM_1), ";");
        assert_eq!(display_name(0x65), "Num 5");
    }
}
