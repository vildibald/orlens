//! Drawing the terminal grid: a snapshot of the visible cells, taken while
//! rendering, painted onto a `canvas` as background runs, text segments
//! placed at their columns, and the cursor.

use alacritty_terminal::Term;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use gpui_kit::*;

use crate::ui::theme::Tokens;

/// Colors the grid is drawn with.
#[derive(Clone, Copy)]
pub struct Palette {
    pub ansi: [Hsla; 16],
    pub fg: Hsla,
    pub bg: Hsla,
    pub selection: Hsla,
    pub cursor: Hsla,
}

impl Palette {
    pub fn new(t: &Tokens) -> Self {
        Self {
            ansi: t.ansi,
            fg: t.text,
            bg: t.island_bg,
            selection: t.accent.opacity(0.45),
            cursor: t.text,
        }
    }

    /// `c`, unless the shell redefined it (OSC 4/10/11).
    fn resolve(&self, c: Color, colors: &Colors) -> Hsla {
        match c {
            Color::Spec(rgb) => hsla_of(rgb),
            Color::Indexed(i) => colors[usize::from(i)].map_or_else(|| self.indexed(i), hsla_of),
            Color::Named(n) => colors[n].map_or_else(|| self.named(n), hsla_of),
        }
    }

    fn named(&self, n: NamedColor) -> Hsla {
        let i = n as usize;
        match n {
            _ if i < 16 => self.ansi[i],
            NamedColor::Background => self.bg,
            NamedColor::Foreground | NamedColor::BrightForeground => self.fg,
            NamedColor::Cursor => self.cursor,
            NamedColor::DimForeground => self.fg.opacity(DIM),
            // DimBlack..=DimWhite follow DimForeground's predecessors.
            _ => self.ansi[(i - NamedColor::DimBlack as usize) % 8].opacity(DIM),
        }
    }

    /// The 256-color palette: the 16 ANSI colors, a 6×6×6 cube, a gray ramp.
    fn indexed(&self, i: u8) -> Hsla {
        match i {
            0..16 => self.ansi[usize::from(i)],
            16..232 => {
                let n = i - 16;
                let level = |x: u8| if x == 0 { 0 } else { 55 + 40 * x };
                hsla_of(Rgb {
                    r: level(n / 36),
                    g: level((n / 6) % 6),
                    b: level(n % 6),
                })
            }
            232.. => {
                let v = 8 + 10 * (i - 232);
                hsla_of(Rgb { r: v, g: v, b: v })
            }
        }
    }

    /// `c` as the RGB a color query (OSC 10/11) gets back.
    pub fn rgb(c: Hsla) -> Rgb {
        let c = Rgba::from(c);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
        Rgb {
            r: byte(c.r),
            g: byte(c.g),
            b: byte(c.b),
        }
    }

    /// Color `i` of the terminal's palette (as alacritty numbers them).
    pub fn color(&self, i: usize) -> Hsla {
        match u8::try_from(i) {
            Ok(i) => self.indexed(i),
            Err(_) if i == NamedColor::Background as usize => self.bg,
            Err(_) if i == NamedColor::Cursor as usize => self.cursor,
            Err(_) => self.fg,
        }
    }
}

/// Opacity of dim (faint) text.
const DIM: f32 = 0.66;

fn hsla_of(c: Rgb) -> Hsla {
    rgb((u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)).into()
}

/// The font and the size of one cell.
#[derive(Clone)]
pub struct Metrics {
    pub font: Font,
    pub font_size: Pixels,
    pub cell: Size<Pixels>,
}

impl Metrics {
    pub fn measure(window: &Window, family: &'static str, font_size: Pixels) -> Self {
        let font = font(family);
        let ts = window.text_system();
        let width = ts
            .advance(ts.resolve_font(&font), font_size, 'm')
            .map_or(font_size * 0.6, |s| s.width);
        Self {
            font,
            font_size,
            cell: size(width, (font_size * 1.35).round()),
        }
    }

    /// Columns and rows that fit `bounds` (at least one of each).
    pub fn grid_size(&self, bounds: Bounds<Pixels>) -> (u16, u16) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let fit =
            |len: Pixels, cell: Pixels| (len / cell).floor().clamp(1., f32::from(u16::MAX)) as u16;
        (
            fit(bounds.size.width, self.cell.width),
            fit(bounds.size.height, self.cell.height),
        )
    }

    /// The cell at `pos` in a grid drawn in `bounds`, clamped to it, and
    /// whether `pos` is in its right half.
    pub fn cell_at(
        &self,
        bounds: Bounds<Pixels>,
        pos: Point<Pixels>,
        (cols, rows): (u16, u16),
    ) -> (usize, usize, bool) {
        let rel = pos - bounds.origin;
        let x = (rel.x / self.cell.width).max(0.);
        let y = (rel.y / self.cell.height).max(0.);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (col, row) = (x as usize, y as usize);
        (
            col.min(usize::from(cols).saturating_sub(1)),
            row.min(usize::from(rows).saturating_sub(1)),
            x.fract() >= 0.5,
        )
    }
}

/// What a cell's text looks like; runs of equal style are shaped together.
#[derive(Clone, Copy, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
struct Style {
    fg: Hsla,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

#[derive(Clone, Copy)]
struct CellView {
    c: char,
    style: Style,
    /// `None` for the default background, which is not painted.
    bg: Option<Hsla>,
    /// A double-width character (drawn on its own), or the cell it spills
    /// into (not drawn).
    wide: bool,
    spacer: bool,
}

/// A cursor drawn over the text (block cursors are drawn as the cell's
/// colors instead).
#[derive(Clone, Copy)]
struct Cursor {
    row: usize,
    col: usize,
    width: usize,
    shape: CursorShape,
    color: Hsla,
}

/// The visible grid, ready to paint.
pub struct Frame {
    rows: Vec<Vec<CellView>>,
    cursor: Option<Cursor>,
    metrics: Metrics,
}

/// Snapshot what `term` shows, with a solid block cursor if `focused` (an
/// outline otherwise).
pub fn snapshot<T: EventListener>(
    term: &Term<T>,
    p: &Palette,
    metrics: Metrics,
    focused: bool,
) -> Frame {
    let content = term.renderable_content();
    let lines = term.screen_lines();
    let mut rows: Vec<Vec<CellView>> = vec![Vec::with_capacity(term.columns()); lines];
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    let offset = content.display_offset as i32;
    for ind in content.display_iter {
        let Ok(row) = usize::try_from(ind.point.line.0 + offset) else {
            continue;
        };
        let Some(cells) = rows.get_mut(row) else {
            continue;
        };
        let cell = ind.cell;
        let flags = cell.flags;
        let mut fg = p.resolve(cell.fg, content.colors);
        let mut bg = p.resolve(cell.bg, content.colors);
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if flags.contains(Flags::DIM) {
            fg = fg.opacity(DIM);
        }
        if flags.contains(Flags::HIDDEN) {
            fg = bg;
        }
        let selected = content.selection.is_some_and(|s| s.contains(ind.point));
        let bg = if selected {
            Some(p.selection)
        } else {
            (bg != p.bg).then_some(bg)
        };
        cells.push(CellView {
            c: cell.c,
            style: Style {
                fg,
                bold: flags.contains(Flags::BOLD),
                italic: flags.contains(Flags::ITALIC),
                underline: flags.intersects(Flags::ALL_UNDERLINES),
                strike: flags.contains(Flags::STRIKEOUT),
            },
            bg,
            wide: flags.contains(Flags::WIDE_CHAR),
            spacer: flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER),
        });
    }

    let cur = content.cursor;
    let cursor = usize::try_from(cur.point.line.0 + offset)
        .ok()
        .filter(|_| cur.shape != CursorShape::Hidden)
        .and_then(|row| {
            let col = cur.point.column.0;
            let cell = rows.get_mut(row)?.get_mut(col)?;
            let width = if cell.wide { 2 } else { 1 };
            let shape = match cur.shape {
                CursorShape::Block if focused => {
                    // Drawn as the cell's colors, inverted.
                    cell.bg = Some(p.cursor);
                    cell.style.fg = p.bg;
                    return None;
                }
                CursorShape::Block => CursorShape::HollowBlock,
                s => s,
            };
            Some(Cursor {
                row,
                col,
                width,
                shape,
                color: p.cursor,
            })
        });
    Frame {
        rows,
        cursor,
        metrics,
    }
}

/// Paint `frame` with its top-left cell at `bounds.origin`.
pub fn paint(bounds: Bounds<Pixels>, frame: &Frame, window: &mut Window, cx: &mut App) {
    let Size {
        width: cw,
        height: lh,
    } = frame.metrics.cell;
    #[allow(clippy::cast_precision_loss)]
    let at = |col: usize, row: usize| bounds.origin + point(cw * col as f32, lh * row as f32);
    #[allow(clippy::cast_precision_loss)]
    let span = |cols: usize, height: Pixels| size(cw * cols as f32, height);

    for (r, row) in frame.rows.iter().enumerate() {
        let mut c = 0;
        while c < row.len() {
            let Some(bg) = row[c].bg else {
                c += 1;
                continue;
            };
            let start = c;
            while c < row.len() && row[c].bg == Some(bg) {
                c += 1;
            }
            window.paint_quad(fill(Bounds::new(at(start, r), span(c - start, lh)), bg));
        }

        let mut c = 0;
        while c < row.len() {
            let cell = row[c];
            let blank = cell.c == ' ' && !cell.style.underline && !cell.style.strike;
            if cell.spacer || blank {
                c += 1;
                continue;
            }
            let start = c;
            let mut text = String::new();
            if cell.wide {
                text.push(cell.c);
                c += 1;
            } else {
                while c < row.len() && !row[c].wide && !row[c].spacer && row[c].style == cell.style
                {
                    text.push(row[c].c);
                    c += 1;
                }
            }
            let text = text.trim_end();
            if text.is_empty() {
                continue;
            }
            paint_text(text, cell.style, &frame.metrics, at(start, r), window, cx);
        }
    }

    if let Some(cur) = frame.cursor {
        let origin = at(cur.col, cur.row);
        let thin = px(2.);
        let quad = match cur.shape {
            CursorShape::Beam => fill(Bounds::new(origin, size(thin, lh)), cur.color),
            CursorShape::Underline => fill(
                Bounds::new(origin + point(px(0.), lh - thin), span(cur.width, thin)),
                cur.color,
            ),
            _ => outline(
                Bounds::new(origin, span(cur.width, lh)),
                cur.color,
                BorderStyle::Solid,
            ),
        };
        window.paint_quad(quad);
    }
}

fn paint_text(
    text: &str,
    style: Style,
    m: &Metrics,
    origin: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let font = Font {
        weight: if style.bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        },
        style: if style.italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
        ..m.font.clone()
    };
    let run = TextRun {
        len: text.len(),
        font,
        color: style.fg,
        background_color: None,
        underline: style.underline.then_some(UnderlineStyle {
            thickness: px(1.),
            color: Some(style.fg),
            wavy: false,
        }),
        strikethrough: style.strike.then_some(StrikethroughStyle {
            thickness: px(1.),
            color: Some(style.fg),
        }),
    };
    let line = window
        .text_system()
        .shape_line(text.to_owned().into(), m.font_size, &[run], None);
    let _ = line.paint(origin, m.cell.height, TextAlign::Left, None, window, cx);
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's `test` macro would shadow the built-in one.
    use super::{Palette, Rgb};
    use gpui_kit::{Hsla, rgb};

    fn palette() -> Palette {
        let black: Hsla = rgb(0).into();
        Palette {
            ansi: [black; 16],
            fg: black,
            bg: black,
            selection: black,
            cursor: black,
        }
    }

    #[test]
    fn cube_and_gray_ramp() {
        let p = palette();
        assert_eq!(Palette::rgb(p.indexed(16)), Rgb { r: 0, g: 0, b: 0 });
        assert_eq!(Palette::rgb(p.indexed(196)), Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(Palette::rgb(p.indexed(232)), Rgb { r: 8, g: 8, b: 8 });
        assert_eq!(
            Palette::rgb(p.indexed(255)),
            Rgb {
                r: 238,
                g: 238,
                b: 238
            }
        );
    }
}
