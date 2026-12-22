//! A child window of the host's X11 window, drawn with plain Xlib (text in the server's
//! core fonts, Latin-1). libX11 is opened at run time (`x11-dl`), so the plugin needs no X
//! library to load and scan on a machine without a display. X11 works in physical pixels,
//! the panel in logical ones, so coordinates are divided by the scale the host reports.
//!
//! The window has its own connection to the X server; its events are read, and the window
//! redrawn, when the editor idles. Everything here runs inside Nova's calls (`resized`,
//! `idle`): X calls nothing back, so there is no boundary of the view's own for a panic to
//! cross.

use std::ffi::{CString, c_char};
use std::os::raw::{c_int, c_uint, c_ulong};
use std::ptr::null;

use nova::plugin::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use nova::prelude::{EditorWindow, LogicalSize, ParentWindow};
use x11_dl::xlib::{self, Xlib};

use super::panel::{Color, Label, Panel, Rect};

/// Two presses closer than this are a double click.
const DOUBLE_CLICK_MS: c_ulong = 400;

pub(crate) struct View {
    xlib: Xlib,
    display: *mut xlib::Display,
    window: xlib::Window,
    gc: xlib::GC,
    panel: Panel,
    /// Physical pixels per logical pixel.
    scale: f64,
    /// In physical pixels.
    size: (u32, u32),
    /// When the left button last went down (the server's time), for double clicks.
    last_press: Option<c_ulong>,
    /// The fonts loaded so far, by pixel size (null where none could be).
    fonts: Vec<(c_uint, *mut xlib::XFontStruct)>,
}

impl View {
    pub(crate) fn open(
        parent: &ParentWindow,
        size: LogicalSize<f64>,
        scale: f64,
        panel: Panel,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let parent = match parent
            .window_handle()
            .map_err(|error| error.to_string())?
            .as_raw()
        {
            RawWindowHandle::Xcb(handle) => xlib::Window::from(handle.window.get()),
            RawWindowHandle::Xlib(handle) => handle.window,
            _ => return Err("the host's parent isn't an X11 window".into()),
        };
        let xlib = Xlib::open()?;
        let (width, height) = (physical(size.width, scale), physical(size.height, scale));
        // SAFETY: Xlib calls on a connection this view opens and owns; `Drop` frees what
        // is made here.
        unsafe {
            let display = (xlib.XOpenDisplay)(null());
            if display.is_null() {
                return Err("no X11 display".into());
            }
            let window = (xlib.XCreateSimpleWindow)(display, parent, 0, 0, width, height, 0, 0, 0);
            (xlib.XSelectInput)(
                display,
                window,
                xlib::ExposureMask
                    | xlib::ButtonPressMask
                    | xlib::ButtonReleaseMask
                    | xlib::Button1MotionMask,
            );
            let gc = (xlib.XCreateGC)(display, window, 0, std::ptr::null_mut());
            (xlib.XMapRaised)(display, window);
            (xlib.XFlush)(display);
            Ok(Self {
                xlib,
                display,
                window,
                gc,
                panel,
                scale,
                size: (width, height),
                last_press: None,
                fonts: Vec::new(),
            })
        }
    }

    fn paint(&mut self) {
        let scale = self.scale;
        let (width, height) = self.size;
        let scene = self
            .panel
            .paint(f64::from(width) / scale, f64::from(height) / scale);
        for (rect, color) in scene.fills {
            let area = self.physical_rect(rect);
            // SAFETY: drawing on our own window with our own GC.
            unsafe {
                (self.xlib.XSetForeground)(self.display, self.gc, pixel(color));
                (self.xlib.XFillRectangle)(
                    self.display,
                    self.window,
                    self.gc,
                    area.x.into(),
                    area.y.into(),
                    area.width.into(),
                    area.height.into(),
                );
            }
        }
        for label in &scene.labels {
            self.draw_label(label);
        }
        // SAFETY: our connection.
        unsafe { (self.xlib.XFlush)(self.display) };
    }

    fn physical_rect(&self, rect: Rect) -> xlib::XRectangle {
        let scale = self.scale;
        xlib::XRectangle {
            x: (rect.x * scale).round() as i16,
            y: (rect.y * scale).round() as i16,
            width: physical(rect.width, scale) as u16,
            height: physical(rect.height, scale) as u16,
        }
    }

    /// A core font of about `size` logical pixels: Helvetica where the server has it, else
    /// `fixed`, which every X server has. Null when neither loads.
    fn font(&mut self, size: f64) -> *mut xlib::XFontStruct {
        let pixels = physical(size, self.scale);
        if let Some(&(_, font)) = self.fonts.iter().find(|(loaded, _)| *loaded == pixels) {
            return font;
        }
        let names = [
            format!("-*-helvetica-medium-r-normal--{pixels}-*-*-*-p-*-iso8859-1"),
            "fixed".to_string(),
        ];
        let font = names
            .into_iter()
            .filter_map(|name| CString::new(name).ok())
            // SAFETY: our connection and a NUL-terminated name.
            .map(|name| unsafe { (self.xlib.XLoadQueryFont)(self.display, name.as_ptr()) })
            .find(|font| !font.is_null())
            .unwrap_or(std::ptr::null_mut());
        self.fonts.push((pixels, font));
        font
    }

    /// Draws `label` wrapped at spaces to its rectangle's width (whole lines only), or
    /// centred on one line, clipped to the rectangle.
    fn draw_label(&mut self, label: &Label) {
        let font = self.font(label.size);
        if font.is_null() {
            return;
        }
        let mut area = self.physical_rect(label.rect);
        let text = latin1(&label.text);
        // SAFETY: a font this view loaded, our window and GC; the clip is reset before
        // returning.
        unsafe {
            let (ascent, descent) = ((*font).ascent, (*font).descent);
            let width = |bytes: &[u8]| {
                (self.xlib.XTextWidth)(font, bytes.as_ptr().cast(), bytes.len() as c_int)
            };
            let lines: Vec<(c_int, &[u8])> = if label.centered {
                vec![(
                    c_int::from(area.x) + (c_int::from(area.width) - width(&text)) / 2,
                    &text,
                )]
            } else {
                let fit = (c_int::from(area.height) / (ascent + descent).max(1)).max(0) as usize;
                wrap(&text, c_int::from(area.width), width)
                    .into_iter()
                    .take(fit)
                    .map(|line| (c_int::from(area.x), line))
                    .collect()
            };
            let top = if label.centered {
                c_int::from(area.y) + (c_int::from(area.height) - ascent - descent) / 2
            } else {
                c_int::from(area.y)
            };
            (self.xlib.XSetForeground)(self.display, self.gc, pixel(label.color));
            (self.xlib.XSetFont)(self.display, self.gc, (*font).fid);
            (self.xlib.XSetClipRectangles)(
                self.display,
                self.gc,
                0,
                0,
                &mut area,
                1,
                xlib::Unsorted,
            );
            for (index, (x, line)) in lines.into_iter().enumerate() {
                (self.xlib.XDrawString)(
                    self.display,
                    self.window,
                    self.gc,
                    x,
                    top + ascent + index as c_int * (ascent + descent),
                    line.as_ptr().cast::<c_char>(),
                    line.len() as c_int,
                );
            }
            (self.xlib.XSetClipMask)(self.display, self.gc, 0);
        }
    }

    /// Handles the window's pending events; true when it needs redrawing.
    fn read_events(&mut self) -> bool {
        let scale = self.scale;
        let width = f64::from(self.size.0) / scale;
        let mut redraw = false;
        // SAFETY: events from our own connection; each union field is read for its type.
        unsafe {
            while (self.xlib.XPending)(self.display) > 0 {
                let mut event: xlib::XEvent = std::mem::zeroed();
                (self.xlib.XNextEvent)(self.display, &mut event);
                match event.get_type() {
                    xlib::Expose => redraw = true,
                    xlib::ButtonPress if event.button.button == xlib::Button1 => {
                        let time = event.button.time;
                        let double = self
                            .last_press
                            .replace(time)
                            .is_some_and(|last| time.saturating_sub(last) < DOUBLE_CLICK_MS);
                        let (x, y) = (
                            f64::from(event.button.x) / scale,
                            f64::from(event.button.y) / scale,
                        );
                        if double {
                            self.last_press = None;
                            self.panel.reset(x, y, width);
                            redraw = true;
                        } else {
                            self.panel.press(x, y, width);
                        }
                    }
                    xlib::MotionNotify => {
                        let height = f64::from(self.size.1) / scale;
                        if self
                            .panel
                            .drag_to(f64::from(event.motion.y) / scale, height)
                        {
                            redraw = true;
                        }
                    }
                    xlib::ButtonRelease if event.button.button == xlib::Button1 => {
                        self.panel.release();
                    }
                    xlib::ButtonRelease if event.button.button == xlib::Button3 => {
                        self.panel.context_menu(
                            f64::from(event.button.x) / scale,
                            f64::from(event.button.y) / scale,
                            width,
                        );
                    }
                    _ => {}
                }
            }
        }
        redraw
    }
}

impl EditorWindow for View {
    fn resized(&mut self, size: LogicalSize<f64>, scale: f64) {
        self.scale = scale;
        self.size = (physical(size.width, scale), physical(size.height, scale));
        // SAFETY: our window.
        unsafe {
            (self.xlib.XResizeWindow)(self.display, self.window, self.size.0, self.size.1);
        }
        self.paint();
    }

    fn idle(&mut self) {
        let events = self.read_events();
        if self.panel.idle() || events {
            self.paint();
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: what `open` and `font` made, freed once.
        unsafe {
            for &(_, font) in &self.fonts {
                if !font.is_null() {
                    (self.xlib.XFreeFont)(self.display, font);
                }
            }
            (self.xlib.XFreeGC)(self.display, self.gc);
            (self.xlib.XDestroyWindow)(self.display, self.window);
            (self.xlib.XCloseDisplay)(self.display);
        }
    }
}

fn physical(logical: f64, scale: f64) -> c_uint {
    (logical * scale).round().max(1.0) as c_uint
}

/// A 24-bit TrueColor pixel, the default visual of the X servers DAWs run on.
fn pixel(Color(red, green, blue): Color) -> c_ulong {
    let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as c_ulong;
    channel(red) << 16 | channel(green) << 8 | channel(blue)
}

/// `text` in Latin-1, the core fonts' encoding: other characters become `?`.
fn latin1(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect()
}

/// `text` broken at spaces into lines no wider than `limit` as `width` measures them; a
/// word wider than the limit gets a line of its own.
fn wrap(text: &[u8], limit: c_int, width: impl Fn(&[u8]) -> c_int) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    // The line being filled, up to the end of its last word.
    let (mut start, mut end) = (0, 0);
    let mut position = 0;
    for word in text.split(|&byte| byte == b' ') {
        let (word_start, word_end) = (position, position + word.len());
        position = word_end + 1;
        if end > start && width(&text[start..word_end]) > limit {
            lines.push(&text[start..end]);
            start = word_start;
        }
        end = word_end;
    }
    if end > start {
        lines.push(&text[start..end]);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_wraps_at_spaces_and_a_long_word_gets_its_own_line() {
        let width = |bytes: &[u8]| bytes.len() as c_int;
        let lines = wrap(b"audio muted after an internal error", 12, width);
        assert_eq!(
            lines,
            [&b"audio muted"[..], b"after an", b"internal", b"error"]
        );
        assert_eq!(
            wrap(b"a overlongword b", 4, width),
            [&b"a"[..], b"overlongword", b"b"]
        );
        assert!(wrap(b"", 4, width).is_empty());
        assert_eq!(latin1("caf\u{e9} \u{2192}"), b"caf\xe9 ?");
    }
}
