//! A CoreGraphics canvas over a wl_shm buffer (ARGB8888 = premultiplied BGRA in memory) with
//! CoreText for text. Coordinates are logical, origin top left; the canvas scales to the buffer.

use std::ffi::c_void;

type Ref = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: Ref);
    fn CFStringCreateWithBytes(alloc: Ref, bytes: *const u8, length: isize, encoding: u32, external: u8) -> Ref;
    fn CFDictionaryCreate(
        alloc: Ref,
        keys: *const Ref,
        values: *const Ref,
        count: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> Ref;
    fn CFAttributedStringCreate(alloc: Ref, string: Ref, attributes: Ref) -> Ref;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> Ref;
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: Ref,
        info: u32,
    ) -> Ref;
    fn CGContextScaleCTM(context: Ref, sx: f64, sy: f64);
    fn CGContextSetRGBFillColor(context: Ref, red: f64, green: f64, blue: f64, alpha: f64);
    fn CGContextFillRect(context: Ref, rect: Rect);
    fn CGPathCreateWithRoundedRect(rect: Rect, corner_width: f64, corner_height: f64, transform: *const c_void) -> Ref;
    fn CGContextAddPath(context: Ref, path: Ref);
    fn CGContextFillPath(context: Ref);
    fn CGContextSetTextPosition(context: Ref, x: f64, y: f64);
    fn CGContextFlush(context: Ref);
    fn CGColorCreateSRGB(red: f64, green: f64, blue: f64, alpha: f64) -> Ref;
}

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontCreateUIFontForLanguage(kind: u32, size: f64, language: Ref) -> Ref;
    fn CTLineCreateWithAttributedString(string: Ref) -> Ref;
    fn CTLineDraw(line: Ref, context: Ref);
    fn CTLineGetTypographicBounds(line: Ref, ascent: *mut f64, descent: *mut f64, leading: *mut f64) -> f64;
    static kCTFontAttributeName: Ref;
    static kCTForegroundColorAttributeName: Ref;
}

const UTF8: u32 = 0x0800_0100;
/// kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little: BGRA bytes, as wl_shm ARGB8888.
const BGRA_PREMULTIPLIED: u32 = 2 | (2 << 12);
const UI_FONT_SYSTEM: u32 = 2;
const UI_FONT_EMPHASIZED: u32 = 3;

/// An owned Core Foundation reference.
struct Owned(Ref);

impl Owned {
    fn new(object: Ref, what: &str) -> Self {
        assert!(!object.is_null(), "{what} returned NULL");
        Self(object)
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

#[derive(Clone, Copy)]
pub struct Color(pub f64, pub f64, pub f64, pub f64);

impl Color {
    pub const fn rgb(hex: u32) -> Self {
        const fn channel(hex: u32, shift: u32) -> f64 {
            ((hex >> shift) & 0xff) as f64 / 255.0
        }
        Self(channel(hex, 16), channel(hex, 8), channel(hex, 0), 1.0)
    }
}

pub struct Canvas {
    context: Owned,
    /// Logical height: CoreGraphics counts y upwards.
    height: f64,
}

impl Canvas {
    /// `memory` must hold `width * 4 * height` bytes and outlive the canvas.
    pub fn new(memory: *mut u8, width: usize, height: usize, scale: f64) -> Self {
        let space = Owned::new(unsafe { CGColorSpaceCreateDeviceRGB() }, "CGColorSpaceCreateDeviceRGB");
        let context = Owned::new(
            unsafe { CGBitmapContextCreate(memory.cast(), width, height, 8, width * 4, space.0, BGRA_PREMULTIPLIED) },
            "CGBitmapContextCreate",
        );
        unsafe { CGContextScaleCTM(context.0, scale, scale) };
        Self {
            context,
            height: height as f64 / scale,
        }
    }

    fn flip(&self, y: f64, height: f64) -> f64 {
        self.height - y - height
    }

    pub fn fill(&self, x: f64, y: f64, width: f64, height: f64, color: Color) {
        unsafe {
            CGContextSetRGBFillColor(self.context.0, color.0, color.1, color.2, color.3);
            CGContextFillRect(
                self.context.0,
                Rect {
                    x,
                    y: self.flip(y, height),
                    width,
                    height,
                },
            );
        }
    }

    pub fn rounded(&self, x: f64, y: f64, width: f64, height: f64, radius: f64, color: Color) {
        let rect = Rect {
            x,
            y: self.flip(y, height),
            width,
            height,
        };
        let path = Owned::new(
            unsafe { CGPathCreateWithRoundedRect(rect, radius, radius, std::ptr::null()) },
            "CGPathCreateWithRoundedRect",
        );
        unsafe {
            CGContextSetRGBFillColor(self.context.0, color.0, color.1, color.2, color.3);
            CGContextAddPath(self.context.0, path.0);
            CGContextFillPath(self.context.0);
        }
    }

    /// Draws `text` with its baseline at `baseline`; returns the width.
    pub fn text(&self, x: f64, baseline: f64, text: &str, size: f64, bold: bool, color: Color) -> f64 {
        let line = line(text, size, bold, color);
        unsafe {
            CGContextSetTextPosition(self.context.0, x, self.height - baseline);
            CTLineDraw(line.0, self.context.0);
        }
        width(&line)
    }

    pub fn text_centered(&self, center: f64, baseline: f64, text: &str, size: f64, bold: bool, color: Color) {
        let x = center - measure(text, size, bold) / 2.0;
        self.text(x, baseline, text, size, bold, color);
    }

    pub fn finish(self) {
        unsafe { CGContextFlush(self.context.0) };
    }
}

fn line(text: &str, size: f64, bold: bool, color: Color) -> Owned {
    unsafe {
        let string = Owned::new(
            CFStringCreateWithBytes(std::ptr::null_mut(), text.as_ptr(), text.len() as isize, UTF8, 0),
            "CFStringCreateWithBytes",
        );
        let kind = if bold { UI_FONT_EMPHASIZED } else { UI_FONT_SYSTEM };
        let font = Owned::new(
            CTFontCreateUIFontForLanguage(kind, size, std::ptr::null_mut()),
            "CTFont",
        );
        let color = Owned::new(
            CGColorCreateSRGB(color.0, color.1, color.2, color.3),
            "CGColorCreateSRGB",
        );
        let keys = [kCTFontAttributeName, kCTForegroundColorAttributeName];
        let values = [font.0, color.0];
        let attributes = Owned::new(
            CFDictionaryCreate(
                std::ptr::null_mut(),
                keys.as_ptr(),
                values.as_ptr(),
                2,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            ),
            "CFDictionaryCreate",
        );
        let attributed = Owned::new(
            CFAttributedStringCreate(std::ptr::null_mut(), string.0, attributes.0),
            "CFAttributedStringCreate",
        );
        Owned::new(
            CTLineCreateWithAttributedString(attributed.0),
            "CTLineCreateWithAttributedString",
        )
    }
}

fn width(line: &Owned) -> f64 {
    unsafe { CTLineGetTypographicBounds(line.0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }
}

pub fn measure(text: &str, size: f64, bold: bool) -> f64 {
    width(&line(text, size, bold, Color::rgb(0)))
}
