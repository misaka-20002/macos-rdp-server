//! Writes an XPS document with one picture per page, which is what a Windows client prints.
//!
//! The format is ECMA-388 in the namespaces that Windows used first: a ZIP file with a few small XML parts.

use std::fmt::Write as _;
use std::io::Write as _;

use anyhow::{Context as _, Result};

const XPS: &str = "http://schemas.microsoft.com/xps/2005/06";

/// A page as a PNG or JPEG picture without a resolution of its own.
pub struct Page {
    /// Size of the paper in points, 1/72 inch.
    pub width: f64,
    pub height: f64,
    pub picture: Vec<u8>,
    pub pixels: (u32, u32),
}

/// A document that grows page by page.
#[derive(Default)]
pub struct Document {
    zip: Zip,
    pages: usize,
}

impl Document {
    pub fn add(&mut self, page: &Page) -> Result<()> {
        self.pages += 1;
        let n = self.pages;
        let kind = if page.picture.starts_with(b"\xff\xd8") {
            "jpg"
        } else {
            "png"
        };
        let picture = format!("Resources/{n}.{kind}");
        self.zip.add(&picture, &page.picture)?;
        // XPS counts in 1/96 inch, and so in pixels of a picture that states no resolution.
        let (w, h) = (page.width / 72.0 * 96.0, page.height / 72.0 * 96.0);
        let (px, py) = page.pixels;
        let fixed_page = format!(
            r#"<FixedPage xmlns="{XPS}" xml:lang="und" Width="{w:.2}" Height="{h:.2}"><Path Data="M 0,0 L {w:.2},0 {w:.2},{h:.2} 0,{h:.2} Z"><Path.Fill><ImageBrush ImageSource="/{picture}" Viewbox="0,0,{px},{py}" ViewboxUnits="Absolute" Viewport="0,0,{w:.2},{h:.2}" ViewportUnits="Absolute" TileMode="None"/></Path.Fill></Path></FixedPage>"#
        );
        self.zip
            .add(&format!("Pages/{n}.fpage"), fixed_page.as_bytes())?;
        let ticket = format!("Pages/{n}_ticket.xml");
        self.zip
            .add(&ticket, print_ticket(page.width, page.height).as_bytes())?;
        self.zip.add(
            &format!("Pages/_rels/{n}.fpage.rels"),
            relationships(&[
                ("required-resource", &picture),
                ("printticket", &ticket),
            ])
            .as_bytes(),
        )
    }

    pub fn finish(mut self) -> Result<Vec<u8>> {
        let mut document = format!(r#"<FixedDocument xmlns="{XPS}">"#);
        for n in 1..=self.pages {
            let _ = write!(document, r#"<PageContent Source="/Pages/{n}.fpage"/>"#);
        }
        document += "</FixedDocument>";
        let sequence = format!(
            r#"<FixedDocumentSequence xmlns="{XPS}"><DocumentReference Source="/Document.fdoc"/></FixedDocumentSequence>"#
        );
        self.zip.add("Document.fdoc", document.as_bytes())?;
        self.zip.add("Sequence.fdseq", sequence.as_bytes())?;
        self.zip.add(
            "_rels/.rels",
            relationships(&[("fixedrepresentation", "Sequence.fdseq")]).as_bytes(),
        )?;
        let mut types = String::from(
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
        );
        for (extension, kind) in [
            (
                "rels",
                "application/vnd.openxmlformats-package.relationships+xml",
            ),
            (
                "fdseq",
                "application/vnd.ms-package.xps-fixeddocumentsequence+xml",
            ),
            ("fdoc", "application/vnd.ms-package.xps-fixeddocument+xml"),
            ("fpage", "application/vnd.ms-package.xps-fixedpage+xml"),
            ("xml", "application/vnd.ms-printing.printticket+xml"),
            ("png", "image/png"),
            ("jpg", "image/jpeg"),
        ] {
            let _ = write!(
                types,
                r#"<Default Extension="{extension}" ContentType="{kind}"/>"#
            );
        }
        types += "</Types>";
        self.zip.add("[Content_Types].xml", types.as_bytes())?;
        self.zip.finish()
    }
}

fn relationships(targets: &[(&str, &str)]) -> String {
    let mut xml = String::from(
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
    );
    for (n, (kind, target)) in targets.iter().enumerate() {
        let _ = write!(
            xml,
            r#"<Relationship Id="R{n}" Type="{XPS}/{kind}" Target="/{target}"/>"#
        );
    }
    xml + "</Relationships>"
}

/// Tells the printer which paper a page wants and which way up. The rest is as set on the client.
fn print_ticket(width: f64, height: f64) -> String {
    let (short, long) = (width.min(height), width.max(height));
    let is = |w: f64, h: f64| (short - w).abs() < 3.0 && (long - h).abs() < 3.0;
    let paper = match () {
        () if is(612.0, 792.0) => "NorthAmericaLetter",
        () if is(612.0, 1008.0) => "NorthAmericaLegal",
        () if is(792.0, 1224.0) => "NorthAmericaTabloid",
        () if is(595.0, 842.0) => "ISOA4",
        () if is(842.0, 1191.0) => "ISOA3",
        () if is(420.0, 595.0) => "ISOA5",
        () => "CustomMediaSize",
    };
    let orientation = if width > height {
        "Landscape"
    } else {
        "Portrait"
    };
    let microns = |points: f64| (points / 72.0 * 25_400.0).round() as u32;
    format!(
        r#"<psf:PrintTicket xmlns:psf="http://schemas.microsoft.com/windows/2003/08/printing/printschemaframework" xmlns:psk="http://schemas.microsoft.com/windows/2003/08/printing/printschemakeywords" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:xsd="http://www.w3.org/2001/XMLSchema" version="1"><psf:Feature name="psk:PageMediaSize"><psf:Option name="psk:{paper}"><psf:ScoredProperty name="psk:MediaSizeWidth"><psf:Value xsi:type="xsd:integer">{}</psf:Value></psf:ScoredProperty><psf:ScoredProperty name="psk:MediaSizeHeight"><psf:Value xsi:type="xsd:integer">{}</psf:Value></psf:ScoredProperty></psf:Option></psf:Feature><psf:Feature name="psk:PageOrientation"><psf:Option name="psk:{orientation}"/></psf:Feature></psf:PrintTicket>"#,
        microns(short),
        microns(long)
    )
}

/// A ZIP file whose parts aren't compressed: the pictures already are, and the rest is small.
#[derive(Default)]
struct Zip {
    file: Vec<u8>,
    directory: Vec<u8>,
    parts: u16,
}

impl Zip {
    fn add(&mut self, name: &str, data: &[u8]) -> Result<()> {
        const TOO_BIG: &str = "the document is too big to print";
        let at = u32::try_from(self.file.len()).context(TOO_BIG)?;
        let size = u32::try_from(data.len()).context(TOO_BIG)?;
        self.parts = self.parts.checked_add(1).context(TOO_BIG)?;
        // Version 2.0, no flags, stored, 1980-01-01 00:00, CRC-32, both sizes, both lengths.
        let mut common = Vec::with_capacity(26);
        for field in [20u16, 0, 0, 0, 0x21] {
            common.extend(field.to_le_bytes());
        }
        for field in [crc32fast::hash(data), size, size, name.len() as u32] {
            common.extend(field.to_le_bytes());
        }
        self.file.write_all(b"PK\x03\x04")?;
        self.file.write_all(&common)?;
        self.file.write_all(name.as_bytes())?;
        self.file.write_all(data)?;

        self.directory.write_all(b"PK\x01\x02")?;
        self.directory.write_all(&20u16.to_le_bytes())?;
        self.directory.write_all(&common)?;
        // No comment, first disk, no attributes.
        self.directory.write_all(&[0; 10])?;
        self.directory.write_all(&at.to_le_bytes())?;
        self.directory.write_all(name.as_bytes())?;
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<u8>> {
        let at = u32::try_from(self.file.len()).context("the document is too big to print")?;
        let size = self.directory.len() as u32;
        self.file.append(&mut self.directory);
        self.file.write_all(b"PK\x05\x06\0\0\0\0")?;
        self.file.write_all(&self.parts.to_le_bytes())?;
        self.file.write_all(&self.parts.to_le_bytes())?;
        self.file.write_all(&size.to_le_bytes())?;
        self.file.write_all(&at.to_le_bytes())?;
        self.file.write_all(&[0, 0])?;
        Ok(self.file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(w: u32, h: u32, colour: [u8; 3]) -> Vec<u8> {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(w, h, image::Rgb(colour))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        png.into_inner()
    }

    /// Set `XPS_OUT` to keep the document and open it in a viewer.
    #[test]
    fn a_document_has_its_pages() {
        let mut document = Document::default();
        for (width, height, colour) in [(612.0, 792.0, [200, 0, 0]), (842.0, 595.0, [0, 0, 200])] {
            let page = Page {
                width,
                height,
                picture: picture(100, 80, colour),
                pixels: (100, 80),
            };
            document.add(&page).unwrap();
        }
        let xps = document.finish().unwrap();
        if let Ok(path) = std::env::var("XPS_OUT") {
            std::fs::write(path, &xps).unwrap();
        }
        let text = String::from_utf8_lossy(&xps);
        assert!(text.contains(r#"Width="816.00" Height="1056.00""#));
        assert!(text.contains(r#"<PageContent Source="/Pages/2.fpage"/></FixedDocument>"#));
        // 4 parts for each page and 4 for the document.
        assert_eq!(xps[xps.len() - 12..][..2], [12, 0]);
    }

    #[test]
    fn the_ticket_names_the_paper_and_its_direction() {
        let letter = print_ticket(612.0, 792.0);
        assert!(letter.contains("psk:NorthAmericaLetter") && letter.contains("psk:Portrait"));
        assert!(letter.contains(">215900<") && letter.contains(">279400<"));
        let a4 = print_ticket(841.89, 595.28);
        assert!(a4.contains("psk:ISOA4") && a4.contains("psk:Landscape"));
        assert!(print_ticket(300.0, 500.0).contains("psk:CustomMediaSize"));
    }
}
