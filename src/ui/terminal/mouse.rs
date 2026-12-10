//! Mouse events to the reports an xterm-compatible terminal sends to a
//! program that turned on mouse tracking (e.g. a full-screen TUI that does
//! its own selection and scrolling).

use alacritty_terminal::term::TermMode;
use gpui_kit::{Modifiers, MouseButton};

/// A button as the program sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

impl Button {
    /// The reported button of a pointer button; `None` for back/forward.
    pub const fn from_gpui(b: MouseButton) -> Option<Self> {
        match b {
            MouseButton::Left => Some(Self::Left),
            MouseButton::Middle => Some(Self::Middle),
            MouseButton::Right => Some(Self::Right),
            MouseButton::Navigate(_) => None,
        }
    }

    const fn code(self) -> u8 {
        match self {
            Self::Left => 0,
            Self::Middle => 1,
            Self::Right => 2,
            Self::WheelUp => 64,
            Self::WheelDown => 65,
        }
    }
}

/// What happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Press,
    Release,
    /// Motion with the button held.
    Drag,
    /// Motion with no button held.
    Move,
}

/// Whether the program wants mouse reports at all.
pub const fn tracking(mode: TermMode) -> bool {
    mode.intersects(TermMode::MOUSE_MODE)
}

/// The report of `kind` of `button` at viewport cell `(col, line)` (from
/// 0), or `None` when the program's mode does not ask for it or the cell
/// cannot be encoded.
pub fn report(
    button: Button,
    kind: Kind,
    (col, line): (usize, usize),
    keys: Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    let wanted = match kind {
        Kind::Press | Kind::Release => tracking(mode),
        Kind::Drag => mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION),
        Kind::Move => mode.contains(TermMode::MOUSE_MOTION),
    };
    let wheel = matches!(button, Button::WheelUp | Button::WheelDown);
    if !wanted || wheel && kind == Kind::Release {
        return None;
    }
    let sgr = mode.contains(TermMode::SGR_MOUSE);
    let mut code = match kind {
        // Legacy encodings cannot say which button went up.
        Kind::Release if !sgr => 3,
        Kind::Move => 3 + 32,
        Kind::Drag => button.code() + 32,
        Kind::Press | Kind::Release => button.code(),
    };
    code += 4 * u8::from(keys.shift) + 8 * u8::from(keys.alt) + 16 * u8::from(keys.control);
    let (x, y) = (col + 1, line + 1);
    if sgr {
        let end = if kind == Kind::Release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{code};{x};{y}{end}").into_bytes());
    }
    let mut out = b"\x1b[M".to_vec();
    if mode.contains(TermMode::UTF8_MOUSE) {
        for v in [usize::from(code), x, y] {
            let c = char::from_u32(u32::try_from(32 + v).ok()?).filter(|_| v <= 2015)?;
            let mut buf = [0; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
    } else {
        for v in [usize::from(code), x, y] {
            out.push(u8::try_from(32 + v).ok()?);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRAG_SGR: TermMode = TermMode::MOUSE_DRAG.union(TermMode::SGR_MOUSE);

    fn none() -> Modifiers {
        Modifiers::none()
    }

    fn sgr(button: Button, kind: Kind, keys: Modifiers) -> String {
        String::from_utf8(report(button, kind, (4, 9), keys, DRAG_SGR).unwrap()).unwrap()
    }

    #[test]
    fn sgr_reports() {
        assert_eq!(sgr(Button::Left, Kind::Press, none()), "\x1b[<0;5;10M");
        assert_eq!(sgr(Button::Left, Kind::Release, none()), "\x1b[<0;5;10m");
        assert_eq!(sgr(Button::Left, Kind::Drag, none()), "\x1b[<32;5;10M");
        assert_eq!(sgr(Button::Right, Kind::Press, none()), "\x1b[<2;5;10M");
        assert_eq!(sgr(Button::WheelUp, Kind::Press, none()), "\x1b[<64;5;10M");
        assert_eq!(
            sgr(Button::WheelDown, Kind::Press, none()),
            "\x1b[<65;5;10M"
        );
        let ctrl_alt = Modifiers {
            control: true,
            alt: true,
            ..none()
        };
        assert_eq!(sgr(Button::Left, Kind::Press, ctrl_alt), "\x1b[<24;5;10M");
    }

    #[test]
    fn filtered_by_mode() {
        let at = (0, 0);
        let click = TermMode::MOUSE_REPORT_CLICK;
        assert!(report(Button::Left, Kind::Press, at, none(), click).is_some());
        assert!(report(Button::Left, Kind::Drag, at, none(), click).is_none());
        assert!(report(Button::Left, Kind::Drag, at, none(), DRAG_SGR).is_some());
        assert!(report(Button::Left, Kind::Move, at, none(), DRAG_SGR).is_none());
        let motion = TermMode::MOUSE_MOTION;
        assert!(report(Button::Left, Kind::Move, at, none(), motion).is_some());
        assert!(report(Button::Left, Kind::Press, at, none(), TermMode::NONE).is_none());
        assert!(report(Button::WheelUp, Kind::Release, at, none(), DRAG_SGR).is_none());
        assert!(!tracking(TermMode::SGR_MOUSE));
    }

    #[test]
    fn legacy_encodings() {
        let mode = TermMode::MOUSE_DRAG;
        let at = (2, 3);
        assert_eq!(
            report(Button::Left, Kind::Press, at, none(), mode).unwrap(),
            [0x1b, b'[', b'M', 32, 35, 36]
        );
        assert_eq!(
            report(Button::Left, Kind::Release, at, none(), mode).unwrap(),
            [0x1b, b'[', b'M', 35, 35, 36]
        );
        // Past what one byte holds: X10 drops it, UTF-8 encodes it.
        assert!(report(Button::Left, Kind::Press, (300, 0), none(), mode).is_none());
        let utf8 = mode | TermMode::UTF8_MOUSE;
        let bytes = report(Button::Left, Kind::Press, (300, 0), none(), utf8).unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), "\x1b[M \u{14d}!");
    }
}
