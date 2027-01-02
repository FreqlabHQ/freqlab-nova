//! Drawing the menu bar and open menus: text through Xft (libXft, opened at run time) in
//! the desktop's sans-serif font, or, without it, the server's core `fixed` font, and
//! ticks and arrows as shapes, which need no font.

use std::ffi::{CString, c_int, c_uint, c_ulong};

use x11_dl::xft::{self, Xft};
use x11_dl::xlib;
use x11_dl::xrender::XRenderColor;

use super::x11::Connection;
use crate::drawn_menu::{BarLayout, Metrics, Panel, Rect, Row};

/// Colours, as 24-bit TrueColor pixels: the editor's dark theme.
pub(super) const BAR: c_ulong = 0x1d1e25;
pub(super) const MENU: c_ulong = 0x23242c;
const HIGHLIGHT: c_ulong = 0x3a3d4d;
const BORDER: c_ulong = 0x3a3c46;
const SEPARATOR: c_ulong = 0x34363f;
const TEXT: c_ulong = 0xd8d9e3;
const GREYED: c_ulong = 0x70727e;

/// An Xft font with the text's colours.
struct XftText {
    xft: Xft,
    font: *mut xft::XftFont,
    text: xft::XftColor,
    greyed: xft::XftColor,
}

/// The text's font: Xft's, or the core font's.
enum Font {
    Xft(Box<XftText>),
    Core(*mut xlib::XFontStruct),
    None,
}

/// A window being drawn, with Xft's handle on it when text goes through Xft.
#[derive(Clone, Copy)]
struct Canvas {
    window: xlib::Window,
    draw: Option<*mut xft::XftDraw>,
}

pub(super) struct Painter {
    font: Font,
    pub(super) metrics: Metrics,
}

fn render_color(pixel: c_ulong) -> XRenderColor {
    let channel = |shift: u32| (((pixel >> shift) & 0xff) as u16) * 0x101;
    XRenderColor {
        red: channel(16),
        green: channel(8),
        blue: channel(0),
        alpha: 0xffff,
    }
}

impl Painter {
    pub(super) fn new(x: &Connection, metrics: Metrics) -> Self {
        let font = open_xft(x, metrics).unwrap_or_else(|| {
            // SAFETY: the open connection; the name is NUL-terminated.
            let core = unsafe { (x.xlib.XLoadQueryFont)(x.display, c"fixed".as_ptr()) };
            if core.is_null() {
                log::warn!("no font for the menus");
                Font::None
            } else {
                // SAFETY: a font `XLoadQueryFont` answered.
                unsafe { (x.xlib.XSetFont)(x.display, x.gc, (*core).fid) };
                Font::Core(core)
            }
        });
        Self { font, metrics }
    }

    /// `text`'s width in pixels.
    pub(super) fn measure(&self, x: &Connection, text: &str) -> i32 {
        match &self.font {
            Font::Xft(xft_text) => {
                let XftText { xft, font, .. } = &**xft_text;
                // SAFETY: plain data for Xft to fill.
                let mut extents: x11_dl::xrender::XGlyphInfo = unsafe { std::mem::zeroed() };
                // SAFETY: the open connection, its font and the text's bytes.
                unsafe {
                    (xft.XftTextExtentsUtf8)(
                        x.display,
                        *font,
                        text.as_ptr(),
                        text.len() as c_int,
                        &mut extents,
                    );
                }
                i32::from(extents.xOff)
            }
            Font::Core(font) => {
                let text = core_text(text);
                // SAFETY: a loaded font and the text's bytes.
                unsafe { (x.xlib.XTextWidth)(*font, text.as_ptr().cast(), text.len() as c_int) }
            }
            Font::None => 0,
        }
    }

    /// The font's height above and below the baseline.
    fn ascent_descent(&self) -> (i32, i32) {
        // SAFETY: fonts opened in `new`, alive with the painter.
        unsafe {
            match &self.font {
                Font::Xft(xft_text) => ((*xft_text.font).ascent, (*xft_text.font).descent),
                Font::Core(font) => ((**font).ascent, (**font).descent),
                Font::None => (0, 0),
            }
        }
    }

    fn fill(&self, x: &Connection, window: xlib::Window, rect: Rect, pixel: c_ulong) {
        // SAFETY: the open connection, its GC and one of its windows.
        unsafe {
            (x.xlib.XSetForeground)(x.display, x.gc, pixel);
            (x.xlib.XFillRectangle)(
                x.display,
                window,
                x.gc,
                rect.x,
                rect.y,
                rect.width.max(0) as c_uint,
                rect.height.max(0) as c_uint,
            );
        }
    }

    /// `text` with its left at `left`, centred in `row` vertically.
    fn text(&self, x: &Connection, canvas: Canvas, text: &str, left: i32, row: Rect, greyed: bool) {
        let (ascent, descent) = self.ascent_descent();
        let baseline = row.y + (row.height + ascent - descent) / 2;
        match (&self.font, canvas.draw) {
            (Font::Xft(xft_text), Some(draw)) => {
                let colour = if greyed {
                    &xft_text.greyed
                } else {
                    &xft_text.text
                };
                // SAFETY: a draw for the window, the font and colours opened in `new`, and
                // the text's bytes.
                unsafe {
                    (xft_text.xft.XftDrawStringUtf8)(
                        draw,
                        colour,
                        xft_text.font,
                        left,
                        baseline,
                        text.as_ptr(),
                        text.len() as c_int,
                    );
                }
            }
            (Font::Core(_), _) => {
                let text = core_text(text);
                // SAFETY: the open connection, its GC (with the font set) and a window.
                unsafe {
                    (x.xlib.XSetForeground)(x.display, x.gc, if greyed { GREYED } else { TEXT });
                    (x.xlib.XDrawString)(
                        x.display,
                        canvas.window,
                        x.gc,
                        left,
                        baseline,
                        text.as_ptr().cast(),
                        text.len() as c_int,
                    );
                }
            }
            _ => {}
        }
    }

    /// Starts drawing `window`.
    fn canvas(&self, x: &Connection, window: xlib::Window) -> Canvas {
        let draw = match &self.font {
            Font::Xft(xft_text) => {
                // SAFETY: the open connection and one of its windows, on the default
                // visual.
                let draw = unsafe {
                    (xft_text.xft.XftDrawCreate)(
                        x.display,
                        window,
                        (x.xlib.XDefaultVisual)(x.display, x.screen),
                        (x.xlib.XDefaultColormap)(x.display, x.screen),
                    )
                };
                (!draw.is_null()).then_some(draw)
            }
            _ => None,
        };
        Canvas { window, draw }
    }

    fn end(&self, canvas: Canvas) {
        if let (Font::Xft(xft_text), Some(draw)) = (&self.font, canvas.draw) {
            // SAFETY: a draw `canvas` made, destroyed once.
            unsafe { (xft_text.xft.XftDrawDestroy)(draw) };
        }
    }

    /// The bar `width` wide, the `open` menu's title highlighted.
    pub(super) fn bar(
        &self,
        x: &Connection,
        window: xlib::Window,
        layout: &BarLayout,
        width: i32,
        open: Option<usize>,
    ) {
        let height = self.metrics.bar_height();
        self.fill(
            x,
            window,
            Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            BAR,
        );
        self.fill(
            x,
            window,
            Rect {
                x: 0,
                y: height - 1,
                width,
                height: 1,
            },
            SEPARATOR,
        );
        let canvas = self.canvas(x, window);
        for (index, (title, rect)) in layout.titles.iter().enumerate() {
            if open == Some(index) {
                self.fill(x, window, *rect, HIGHLIGHT);
            }
            self.text(
                x,
                canvas,
                title,
                rect.x + self.metrics.padding(),
                *rect,
                false,
            );
        }
        self.end(canvas);
    }

    /// An open menu, in its own window.
    pub(super) fn panel<A>(&self, x: &Connection, window: xlib::Window, panel: &Panel<A>) {
        let frame = Rect {
            x: 0,
            y: 0,
            ..panel.frame
        };
        self.fill(x, window, frame, BORDER);
        self.fill(
            x,
            window,
            Rect {
                x: 1,
                y: 1,
                width: frame.width - 2,
                height: frame.height - 2,
            },
            MENU,
        );
        let metrics = self.metrics;
        let canvas = self.canvas(x, window);
        for (index, (row, rect)) in panel.rows.iter().zip(&panel.row_rects).enumerate() {
            let rect = *rect;
            let text_left = rect.x + metrics.check_width();
            match row {
                Row::Separator => {
                    let middle = rect.y + rect.height / 2;
                    self.fill(
                        x,
                        window,
                        Rect {
                            x: rect.x + metrics.padding() / 2,
                            y: middle,
                            width: rect.width - metrics.padding(),
                            height: 1,
                        },
                        SEPARATOR,
                    );
                }
                Row::Text(text) => self.text(x, canvas, text, text_left, rect, false),
                Row::Item {
                    title,
                    shortcut,
                    checked,
                    action,
                } => {
                    if panel.hovered == Some(index) {
                        self.fill(x, window, rect, HIGHLIGHT);
                    }
                    let greyed = action.is_none();
                    if *checked {
                        self.tick(
                            x,
                            window,
                            Rect {
                                width: metrics.check_width(),
                                ..rect
                            },
                            greyed,
                        );
                    }
                    self.text(x, canvas, title, text_left, rect, greyed);
                    if let Some(shortcut) = shortcut {
                        let left =
                            rect.x + rect.width - metrics.padding() - self.measure(x, shortcut);
                        self.text(x, canvas, shortcut, left, rect, true);
                    }
                }
                Row::Submenu { title, .. } => {
                    if panel.hovered == Some(index) {
                        self.fill(x, window, rect, HIGHLIGHT);
                    }
                    self.text(x, canvas, title, text_left, rect, false);
                    self.arrow(
                        x,
                        window,
                        Rect {
                            x: rect.x + rect.width - metrics.arrow_width(),
                            width: metrics.arrow_width(),
                            ..rect
                        },
                    );
                }
            }
        }
        self.end(canvas);
    }

    /// A tick centred in `cell`.
    fn tick(&self, x: &Connection, window: xlib::Window, cell: Rect, greyed: bool) {
        let unit = f64::from(cell.height) / 24.0;
        let at = |dx: f64, dy: f64| xlib::XPoint {
            x: (f64::from(cell.x + cell.width / 2) + dx * unit) as i16,
            y: (f64::from(cell.y + cell.height / 2) + dy * unit) as i16,
        };
        let mut points = [at(-5.0, 0.0), at(-1.5, 3.5), at(5.0, -4.0)];
        // SAFETY: the open connection, its GC and a window; the points are on the stack.
        unsafe {
            (x.xlib.XSetForeground)(x.display, x.gc, if greyed { GREYED } else { TEXT });
            (x.xlib.XSetLineAttributes)(
                x.display,
                x.gc,
                (2.0 * unit).round().max(1.0) as c_uint,
                xlib::LineSolid,
                xlib::CapRound,
                xlib::JoinRound,
            );
            (x.xlib.XDrawLines)(
                x.display,
                window,
                x.gc,
                points.as_mut_ptr(),
                points.len() as c_int,
                xlib::CoordModeOrigin,
            );
            (x.xlib.XSetLineAttributes)(
                x.display,
                x.gc,
                0,
                xlib::LineSolid,
                xlib::CapRound,
                xlib::JoinRound,
            );
        }
    }

    /// A submenu's arrow, pointing right, centred in `cell`.
    fn arrow(&self, x: &Connection, window: xlib::Window, cell: Rect) {
        let unit = f64::from(cell.height) / 24.0;
        let at = |dx: f64, dy: f64| xlib::XPoint {
            x: (f64::from(cell.x + cell.width / 2) + dx * unit) as i16,
            y: (f64::from(cell.y + cell.height / 2) + dy * unit) as i16,
        };
        let mut points = [at(-2.0, -4.0), at(3.0, 0.0), at(-2.0, 4.0)];
        // SAFETY: the open connection, its GC and a window; the points are on the stack.
        unsafe {
            (x.xlib.XSetForeground)(x.display, x.gc, GREYED);
            (x.xlib.XFillPolygon)(
                x.display,
                window,
                x.gc,
                points.as_mut_ptr(),
                points.len() as c_int,
                xlib::Convex,
                xlib::CoordModeOrigin,
            );
        }
    }

    /// Frees the fonts and colours.
    pub(super) fn close(&mut self, x: &Connection) {
        match std::mem::replace(&mut self.font, Font::None) {
            Font::Xft(xft_text) => {
                let XftText {
                    xft,
                    font,
                    mut text,
                    mut greyed,
                } = *xft_text;
                // SAFETY: what `open_xft` made on this connection, freed once.
                unsafe {
                    let visual = (x.xlib.XDefaultVisual)(x.display, x.screen);
                    let colormap = (x.xlib.XDefaultColormap)(x.display, x.screen);
                    (xft.XftColorFree)(x.display, visual, colormap, &mut text);
                    (xft.XftColorFree)(x.display, visual, colormap, &mut greyed);
                    (xft.XftFontClose)(x.display, font);
                }
            }
            // SAFETY: the font `new` loaded, freed once.
            Font::Core(font) => unsafe {
                (x.xlib.XFreeFont)(x.display, font);
            },
            Font::None => {}
        }
    }
}

/// The desktop's sans-serif font at the menus' size, with the text colours.
fn open_xft(x: &Connection, metrics: Metrics) -> Option<Font> {
    let xft = Xft::open()
        .map_err(|error| log::info!("menus in the core font: no libXft ({error})"))
        .ok()?;
    let name = CString::new(format!("sans-serif:pixelsize={}", metrics.font_pixels())).ok()?;
    // SAFETY: the open connection and its default screen; the name is NUL-terminated.
    let font = unsafe { (xft.XftFontOpenName)(x.display, x.screen, name.as_ptr()) };
    if font.is_null() {
        return None;
    }
    let colour = |pixel| {
        // SAFETY: plain data for Xft to fill.
        let mut colour: xft::XftColor = unsafe { std::mem::zeroed() };
        // SAFETY: the open connection, its default visual and colormap.
        let allocated = unsafe {
            (xft.XftColorAllocValue)(
                x.display,
                (x.xlib.XDefaultVisual)(x.display, x.screen),
                (x.xlib.XDefaultColormap)(x.display, x.screen),
                &render_color(pixel),
                &mut colour,
            )
        };
        (allocated != 0).then_some(colour)
    };
    let (Some(text), Some(greyed)) = (colour(TEXT), colour(GREYED)) else {
        // SAFETY: the font just opened, closed once.
        unsafe { (xft.XftFontClose)(x.display, font) };
        return None;
    };
    Some(Font::Xft(Box::new(XftText {
        xft,
        font,
        text,
        greyed,
    })))
}

/// `text` for a core font, which draws Latin-1 bytes: other characters become `?`.
fn core_text(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_widen_each_channel_to_16_bits() {
        let colour = render_color(0x15_80_ff);
        assert_eq!(
            (colour.red, colour.green, colour.blue, colour.alpha),
            (0x1515, 0x8080, 0xffff, 0xffff)
        );
    }

    #[test]
    fn a_core_font_gets_latin_1_and_question_marks() {
        assert_eq!(core_text("Añ→b"), b"A\xf1?b");
    }
}
