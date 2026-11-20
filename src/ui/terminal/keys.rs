//! Keystrokes to the bytes an xterm-compatible terminal sends.

use alacritty_terminal::term::TermMode;
use gpui_kit::Keystroke;

/// The xterm modifier parameter (`1 + shift + 2·alt + 4·ctrl`), or `None`
/// without modifiers.
fn modifier_param(ks: &Keystroke) -> Option<u8> {
    let m = &ks.modifiers;
    let p = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control);
    (p > 1).then_some(p)
}

/// `CSI 1;{mod}{c}` with modifiers, else `SS3 {c}` in application cursor
/// mode or `CSI {c}`.
fn cursor_key(c: char, ks: &Keystroke, app_cursor: bool) -> String {
    match modifier_param(ks) {
        Some(m) => format!("\x1b[1;{m}{c}"),
        None if app_cursor => format!("\x1bO{c}"),
        None => format!("\x1b[{c}"),
    }
}

/// `CSI {n}~`, or `CSI {n};{mod}~` with modifiers.
fn tilde_key(n: u8, ks: &Keystroke) -> String {
    modifier_param(ks).map_or_else(|| format!("\x1b[{n}~"), |m| format!("\x1b[{n};{m}~"))
}

/// `SS3 {c}` (F1–F4), or `CSI 1;{mod}{c}` with modifiers.
fn ss3_key(c: char, ks: &Keystroke) -> String {
    modifier_param(ks).map_or_else(|| format!("\x1bO{c}"), |m| format!("\x1b[1;{m}{c}"))
}

/// The control code of `key` held with ctrl (`a` → `0x01`, `[` → ESC).
fn control_code(key: &str) -> Option<u8> {
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    Some(match c.to_ascii_lowercase() {
        c @ 'a'..='z' => c as u8 & 0x1f,
        '@' | '2' | ' ' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '-' | '/' | '7' => 0x1f,
        '8' | '?' => 0x7f,
        _ => return None,
    })
}

/// What `ks` sends to the shell in `mode`; `None` for keys the terminal
/// does not handle (e.g. ones with the platform key held).
pub fn to_bytes(ks: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let m = &ks.modifiers;
    if m.platform || m.function && ks.key.is_empty() {
        return None;
    }
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let esc = |s: &str| {
        let mut v = Vec::with_capacity(s.len() + 1);
        if m.alt {
            v.push(0x1b);
        }
        v.extend_from_slice(s.as_bytes());
        v
    };
    let named = match ks.key.as_str() {
        "enter" => Some(esc("\r")),
        "backspace" if m.control => Some(esc("\x08")),
        "backspace" => Some(esc("\x7f")),
        "tab" if m.shift => Some(b"\x1b[Z".to_vec()),
        "tab" => Some(esc("\t")),
        "escape" => Some(esc("\x1b")),
        "space" if m.control => Some(esc("\0")),
        "space" => Some(esc(" ")),
        "up" => Some(cursor_key('A', ks, app_cursor).into_bytes()),
        "down" => Some(cursor_key('B', ks, app_cursor).into_bytes()),
        "right" => Some(cursor_key('C', ks, app_cursor).into_bytes()),
        "left" => Some(cursor_key('D', ks, app_cursor).into_bytes()),
        "home" => Some(cursor_key('H', ks, app_cursor).into_bytes()),
        "end" => Some(cursor_key('F', ks, app_cursor).into_bytes()),
        "insert" => Some(tilde_key(2, ks).into_bytes()),
        "delete" => Some(tilde_key(3, ks).into_bytes()),
        "pageup" => Some(tilde_key(5, ks).into_bytes()),
        "pagedown" => Some(tilde_key(6, ks).into_bytes()),
        "f1" => Some(ss3_key('P', ks).into_bytes()),
        "f2" => Some(ss3_key('Q', ks).into_bytes()),
        "f3" => Some(ss3_key('R', ks).into_bytes()),
        "f4" => Some(ss3_key('S', ks).into_bytes()),
        "f5" => Some(tilde_key(15, ks).into_bytes()),
        "f6" => Some(tilde_key(17, ks).into_bytes()),
        "f7" => Some(tilde_key(18, ks).into_bytes()),
        "f8" => Some(tilde_key(19, ks).into_bytes()),
        "f9" => Some(tilde_key(20, ks).into_bytes()),
        "f10" => Some(tilde_key(21, ks).into_bytes()),
        "f11" => Some(tilde_key(23, ks).into_bytes()),
        "f12" => Some(tilde_key(24, ks).into_bytes()),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    if m.control {
        return control_code(&ks.key).map(|c| {
            let mut v = if m.alt { vec![0x1b] } else { Vec::new() };
            v.push(c);
            v
        });
    }
    // Alt sends ESC before the unmodified key (macOS's Option would
    // otherwise give a composed character).
    if m.alt && ks.key.chars().count() == 1 {
        let key = if m.shift {
            ks.key.to_uppercase()
        } else {
            ks.key.clone()
        };
        return Some(esc(&key));
    }
    ks.key_char
        .as_ref()
        .filter(|s| !s.is_empty())
        .map(|s| s.as_bytes().to_vec())
}

/// `text` as pasted: line breaks as carriage returns, and wrapped in
/// bracketed-paste markers when the shell asked for them (minus any markers
/// inside, so pasted text cannot end the paste early).
pub fn paste(text: &str, mode: TermMode) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let inner = text.replace("\x1b[201~", "").replace("\x1b[200~", "");
        format!("\x1b[200~{inner}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ks(s: &'static str) -> Keystroke {
        Keystroke::parse(s).unwrap()
    }

    fn bytes(s: &'static str, mode: TermMode) -> Vec<u8> {
        to_bytes(&ks(s), mode).unwrap_or_default()
    }

    #[test]
    fn plain_and_named_keys() {
        let mut k = ks("a");
        k.key_char = Some("a".into());
        assert_eq!(to_bytes(&k, TermMode::NONE).unwrap(), b"a");
        assert_eq!(bytes("enter", TermMode::NONE), b"\r");
        assert_eq!(bytes("backspace", TermMode::NONE), b"\x7f");
        assert_eq!(bytes("tab", TermMode::NONE), b"\t");
        assert_eq!(bytes("shift-tab", TermMode::NONE), b"\x1b[Z");
        assert_eq!(bytes("escape", TermMode::NONE), b"\x1b");
        assert_eq!(bytes("delete", TermMode::NONE), b"\x1b[3~");
        assert_eq!(bytes("f1", TermMode::NONE), b"\x1bOP");
        assert_eq!(bytes("f5", TermMode::NONE), b"\x1b[15~");
        assert_eq!(bytes("f12", TermMode::NONE), b"\x1b[24~");
    }

    #[test]
    fn cursor_keys_follow_mode_and_modifiers() {
        assert_eq!(bytes("up", TermMode::NONE), b"\x1b[A");
        assert_eq!(bytes("up", TermMode::APP_CURSOR), b"\x1bOA");
        assert_eq!(bytes("ctrl-left", TermMode::APP_CURSOR), b"\x1b[1;5D");
        assert_eq!(bytes("shift-end", TermMode::NONE), b"\x1b[1;2F");
        assert_eq!(bytes("ctrl-pageup", TermMode::NONE), b"\x1b[5;5~");
    }

    #[test]
    fn control_and_alt() {
        assert_eq!(bytes("ctrl-c", TermMode::NONE), [0x03]);
        assert_eq!(bytes("ctrl-d", TermMode::NONE), [0x04]);
        assert_eq!(bytes("ctrl-[", TermMode::NONE), [0x1b]);
        assert_eq!(bytes("ctrl-space", TermMode::NONE), [0]);
        assert_eq!(bytes("ctrl-alt-a", TermMode::NONE), [0x1b, 0x01]);
        assert_eq!(bytes("alt-b", TermMode::NONE), b"\x1bb");
        assert_eq!(bytes("alt-enter", TermMode::NONE), b"\x1b\r");
        assert!(to_bytes(&ks("cmd-c"), TermMode::NONE).is_none());
    }

    #[test]
    fn paste_brackets_when_asked() {
        assert_eq!(paste("a\nb", TermMode::NONE), b"a\rb");
        assert_eq!(
            paste("x\x1b[201~y", TermMode::BRACKETED_PASTE),
            b"\x1b[200~xy\x1b[201~"
        );
    }
}
