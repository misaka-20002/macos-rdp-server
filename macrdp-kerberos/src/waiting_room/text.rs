//! Text for [`super`], drawn by CoreText, which needs no login session. Nothing is drawn off macOS.

use super::{Canvas, Rect};

/// Draws `text` in `rect`, in several lines if it is too long: from the top left, or in the middle.
#[cfg(not(target_os = "macos"))]
pub fn draw(_canvas: &mut Canvas, _rect: Rect, _text: &str, _size: f64, _bold: bool, _color: [u8; 3], _middle: bool) {}

#[cfg(target_os = "macos")]
pub fn draw(canvas: &mut Canvas, rect: Rect, text: &str, size: f64, bold: bool, color: [u8; 3], middle: bool) {
    use std::ffi::c_void;

    use core_foundation::base::{CFRange, CFRelease, CFType, CFTypeRef, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::string::{CFString, CFStringRef};
    use core_graphics::base::{kCGBitmapByteOrder32Little, kCGImageAlphaNoneSkipFirst};
    use core_graphics::color_space::CGColorSpace;
    use core_graphics::context::CGContext;
    use core_graphics::geometry::{CGPoint, CGRect, CGSize};
    use core_graphics::path::CGPath;
    use foreign_types::ForeignType as _;

    #[link(name = "CoreText", kind = "framework")]
    extern "C" {
        static kCTFontAttributeName: CFStringRef;
        static kCTForegroundColorFromContextAttributeName: CFStringRef;
        fn CTFontCreateUIFontForLanguage(kind: u32, size: f64, language: CFStringRef) -> CFTypeRef;
        fn CTFramesetterCreateWithAttributedString(text: CFTypeRef) -> CFTypeRef;
        fn CTFramesetterSuggestFrameSizeWithConstraints(
            setter: CFTypeRef,
            range: CFRange,
            attributes: CFDictionaryRef,
            constraints: CGSize,
            fit: *mut CFRange,
        ) -> CGSize;
        fn CTFramesetterCreateFrame(
            setter: CFTypeRef,
            range: CFRange,
            path: *const c_void,
            attributes: CFDictionaryRef,
        ) -> CFTypeRef;
        fn CTFrameDraw(frame: CFTypeRef, context: *mut c_void);
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFAttributedStringCreate(allocator: CFTypeRef, text: CFStringRef, attributes: CFDictionaryRef) -> CFTypeRef;
    }
    const SYSTEM_FONT: u32 = 2;
    const EMPHASIZED_SYSTEM_FONT: u32 = 3;

    let (width, height) = (canvas.width, canvas.height);
    // SAFETY: the buffer has `height` rows of `width` pixels of 4 bytes, and outlives the context.
    let context = CGContext::create_bitmap_context(
        Some(canvas.pixels.as_mut_ptr().cast()),
        width,
        height,
        8,
        width * 4,
        &CGColorSpace::create_device_rgb(),
        kCGImageAlphaNoneSkipFirst | kCGBitmapByteOrder32Little,
    );
    let [r, g, b] = color.map(|c| f64::from(c) / 255.0);
    context.set_rgb_fill_color(r, g, b, 1.0);
    let whole = CFRange { location: 0, length: 0 };
    // SAFETY: Create functions return null or an object that `wrap_under_create_rule` or `CFRelease` lets go, and
    // everything they are given is alive during the call.
    unsafe {
        let font = CTFontCreateUIFontForLanguage(
            if bold { EMPHASIZED_SYSTEM_FONT } else { SYSTEM_FONT },
            size,
            std::ptr::null(),
        );
        if font.is_null() {
            return;
        }
        let font: CFType = TCFType::wrap_under_create_rule(font);
        let attributes = CFDictionary::from_CFType_pairs(&[
            (CFString::wrap_under_get_rule(kCTFontAttributeName), font),
            (
                CFString::wrap_under_get_rule(kCTForegroundColorFromContextAttributeName),
                CFBoolean::true_value().as_CFType(),
            ),
        ]);
        let string = CFAttributedStringCreate(
            std::ptr::null(),
            CFString::new(text).as_concrete_TypeRef(),
            attributes.as_concrete_TypeRef() as CFDictionaryRef,
        );
        if string.is_null() {
            return;
        }
        let setter = CTFramesetterCreateWithAttributedString(string);
        CFRelease(string);
        if setter.is_null() {
            return;
        }
        let (x, y, w, h) = (rect.x as f64, rect.y as f64, rect.w as f64, rect.h as f64);
        let mut place = CGRect::new(&CGPoint::new(x, height as f64 - y - h), &CGSize::new(w, h));
        if middle {
            let mut fit = whole;
            let needed = CTFramesetterSuggestFrameSizeWithConstraints(
                setter,
                whole,
                std::ptr::null(),
                CGSize::new(w, h),
                &mut fit,
            );
            // A little wider than suggested, or the last letter can go to a second line.
            let (nw, nh) = ((needed.width.ceil() + 2.0).min(w), needed.height.ceil().min(h));
            place = CGRect::new(
                &CGPoint::new(place.origin.x + (w - nw) / 2.0, place.origin.y + (h - nh) / 2.0),
                &CGSize::new(nw, nh),
            );
        }
        let path = CGPath::from_rect(place, None);
        let frame = CTFramesetterCreateFrame(setter, whole, path.as_ptr() as *const c_void, std::ptr::null());
        if !frame.is_null() {
            CTFrameDraw(frame, context.as_ptr() as *mut c_void);
            CFRelease(frame);
        }
        CFRelease(setter);
    }
    context.flush();
}
