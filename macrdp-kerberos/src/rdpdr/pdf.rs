//! Turns the PDF that macOS prints into pictures of its pages, for [`super::xps`].

use std::ffi::c_void;
use std::io::Cursor;

use anyhow::{bail, Context as _, Result};
use core_graphics::base::{kCGBitmapByteOrder32Big, kCGImageAlphaNoneSkipLast};
use core_graphics::color_space::CGColorSpace;
use core_graphics::context::CGContext;
use core_graphics::geometry::{CGAffineTransform, CGPoint, CGRect, CGSize};
use foreign_types::ForeignType as _;
use image::codecs::jpeg::{JpegEncoder, PixelDensity};

use super::xps::{Document, Page};

/// Pixels per inch, as office printers print text.
const RESOLUTION: f64 = 300.0;
/// A page with more pixels gets a lower resolution. A3 has 17 million.
const MAX_PIXELS: f64 = 36_000_000.0;
/// A page whose PNG is bigger, so one with photos, becomes a JPEG if that is smaller.
const BIG_PNG: usize = 1024 * 1024;

pub fn to_xps(pdf: &[u8]) -> Result<Vec<u8>> {
    let pdf = Pdf::open(pdf)?;
    let mut document = Document::default();
    for number in 1..=pdf.pages {
        let page = pdf.page(number).with_context(|| format!("page {number}"))?;
        document.add(&page)?;
    }
    document.finish()
}

struct Pdf {
    document: *mut c_void,
    pages: usize,
}

impl Pdf {
    fn open(data: &[u8]) -> Result<Self> {
        // SAFETY: CFData copies the bytes, each object is released once, and the document keeps
        // what it needs of the others.
        let document = unsafe {
            let data = core_foundation::data::CFDataCreate(std::ptr::null(), data.as_ptr(), data.len() as isize);
            let provider = CGDataProviderCreateWithCFData(data.cast());
            CFRelease(data.cast());
            if provider.is_null() {
                bail!("no memory for the job");
            }
            let document = CGPDFDocumentCreateWithProvider(provider);
            CGDataProviderRelease(provider);
            document
        };
        if document.is_null() {
            bail!("the job isn't a whole PDF document");
        }
        // SAFETY: the document is valid until it is dropped.
        let pages = unsafe { CGPDFDocumentGetNumberOfPages(document) };
        let pdf = Self { document, pages };
        if pages == 0 {
            bail!("the job has no pages");
        }
        Ok(pdf)
    }

    /// From 1.
    fn page(&self, number: usize) -> Result<Page> {
        const MEDIA_BOX: i32 = 0;
        // SAFETY: the page belongs to the document, which outlives it here.
        let (page, paper, turned) = unsafe {
            let page = CGPDFDocumentGetPage(self.document, number);
            if page.is_null() {
                bail!("not readable");
            }
            let turned = CGPDFPageGetRotationAngle(page).rem_euclid(180) == 90;
            (page, CGPDFPageGetBoxRect(page, MEDIA_BOX).size, turned)
        };
        let (width, height) = if turned {
            (paper.height, paper.width)
        } else {
            (paper.width, paper.height)
        };
        // From a stamp to 5 metres; also refuses what isn't a number.
        if !(10.0..=14_400.0).contains(&width) || !(10.0..=14_400.0).contains(&height) {
            bail!("paper of {width} x {height} points");
        }
        let most = (MAX_PIXELS / (width * height)).sqrt();
        let scale = (RESOLUTION / 72.0).min(most);
        let (w, h) = (
            (width * scale).round().max(1.0) as usize,
            (height * scale).round().max(1.0) as usize,
        );
        let mut context = CGContext::create_bitmap_context(
            None,
            w,
            h,
            8,
            w * 4,
            &CGColorSpace::create_device_rgb(),
            kCGImageAlphaNoneSkipLast | kCGBitmapByteOrder32Big,
        );
        let sheet = |w: f64, h: f64| CGRect::new(&CGPoint::new(0.0, 0.0), &CGSize::new(w, h));
        context.set_rgb_fill_color(1.0, 1.0, 1.0, 1.0);
        context.fill_rect(sheet(w as f64, h as f64));
        context.scale(w as f64 / width, h as f64 / height);
        // SAFETY: as above. The transform turns the page the way it is meant to be read.
        unsafe {
            context.concat_ctm(CGPDFPageGetDrawingTransform(
                page,
                MEDIA_BOX,
                sheet(width, height),
                0,
                true,
            ));
            CGContextDrawPDFPage(context.as_ptr().cast(), page);
        }
        context.flush();
        let row = context.bytes_per_row();
        let mut rgb = Vec::with_capacity(w * h * 3);
        for line in context.data().chunks_exact(row) {
            for pixel in line[..w * 4].chunks_exact(4) {
                rgb.extend_from_slice(&pixel[..3]);
            }
        }
        let image = image::RgbImage::from_raw(w as u32, h as u32, rgb).context("a picture of another size")?;
        Ok(Page {
            width,
            height,
            picture: encode(&image)?,
            pixels: image.dimensions(),
        })
    }
}

impl Drop for Pdf {
    fn drop(&mut self) {
        // SAFETY: created in `open` and released once.
        unsafe { CGPDFDocumentRelease(self.document) };
    }
}

fn encode(image: &image::RgbImage) -> Result<Vec<u8>> {
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png)?;
    let png = png.into_inner();
    if png.len() <= BIG_PNG {
        return Ok(png);
    }
    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, 90);
    // What XPS takes for a picture that states nothing, such as the PNG.
    encoder.set_pixel_density(PixelDensity::dpi(96));
    encoder.encode_image(image)?;
    Ok(if jpeg.len() < png.len() { jpeg } else { png })
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(object: *const c_void);
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGDataProviderCreateWithCFData(data: *const c_void) -> *mut c_void;
    fn CGDataProviderRelease(provider: *mut c_void);
    fn CGPDFDocumentCreateWithProvider(provider: *mut c_void) -> *mut c_void;
    fn CGPDFDocumentRelease(document: *mut c_void);
    fn CGPDFDocumentGetNumberOfPages(document: *mut c_void) -> usize;
    fn CGPDFDocumentGetPage(document: *mut c_void, number: usize) -> *mut c_void;
    fn CGPDFPageGetRotationAngle(page: *mut c_void) -> i32;
    fn CGPDFPageGetBoxRect(page: *mut c_void, kind: i32) -> CGRect;
    fn CGPDFPageGetDrawingTransform(
        page: *mut c_void,
        kind: i32,
        rect: CGRect,
        rotate: i32,
        keep_aspect: bool,
    ) -> CGAffineTransform;
    fn CGContextDrawPDFPage(context: *mut c_void, page: *mut c_void);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page of 200 x 100 points with a red square in its lower left corner, turned by `rotate`.
    fn pdf(rotate: u32) -> Vec<u8> {
        let content = "1 0 0 rg 0 0 50 50 re f";
        let mut pdf = String::from("%PDF-1.4\n");
        let mut at = Vec::new();
        for (n, object) in [
            "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
            "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_owned(),
            format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Rotate {rotate}/Contents 4 0 R/Resources<<>>>>"),
            format!("<</Length {}>>stream\n{content}\nendstream", content.len()),
        ]
        .iter()
        .enumerate()
        {
            at.push(pdf.len());
            pdf += &format!("{} 0 obj\n{object}\nendobj\n", n + 1);
        }
        let xref = pdf.len();
        pdf += "xref\n0 5\n0000000000 65535 f \n";
        for offset in at {
            pdf += &format!("{offset:010} 00000 n \n");
        }
        pdf += &format!("trailer<</Size 5/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF\n");
        pdf.into_bytes()
    }

    #[test]
    fn a_page_is_drawn_the_right_way_up() {
        let look = |rotate| {
            let pdf = Pdf::open(&pdf(rotate)).unwrap();
            assert_eq!(pdf.pages, 1);
            let page = pdf.page(1).unwrap();
            let image = image::load_from_memory(&page.picture).unwrap().to_rgb8();
            assert_eq!(image.dimensions(), page.pixels);
            ((page.width, page.height), image)
        };
        let red = image::Rgb([255, 0, 0]);
        let white = image::Rgb([255, 255, 255]);
        let is_red = |p: &image::Rgb<u8>| p[0] > 200 && p[1] < 80 && p[2] < 80;
        let (size, image) = look(0);
        assert_eq!((size, image.dimensions()), ((200.0, 100.0), (833, 417)));
        assert!(is_red(image.get_pixel(20, 400)), "{red:?}");
        assert_eq!(*image.get_pixel(20, 20), white);
        assert_eq!(*image.get_pixel(800, 400), white);
        // Turned clockwise, the lower left corner is the upper left one.
        let (size, image) = look(90);
        assert_eq!((size, image.dimensions()), ((100.0, 200.0), (417, 833)));
        assert!(is_red(image.get_pixel(20, 20)));
        assert_eq!(*image.get_pixel(20, 800), white);
    }

    #[test]
    fn half_a_document_is_refused() {
        assert!(to_xps(b"%PDF-1.4 and no more").is_err());
    }

    #[test]
    fn photos_become_jpeg() {
        let mut seed = 1u32;
        let noise = image::RgbImage::from_fn(900, 900, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            image::Rgb([(seed >> 24) as u8, (seed >> 16) as u8, (seed >> 8) as u8])
        });
        assert!(encode(&noise).unwrap().starts_with(b"\xff\xd8"));
        let blank = image::RgbImage::from_pixel(900, 900, image::Rgb([255; 3]));
        assert!(encode(&blank).unwrap().starts_with(b"\x89PNG"));
    }
}
