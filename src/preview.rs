//! The preview pane: shows the file under the cursor (image, text, or a summary).
//!
//! Files are read on one background worker that always skips to the newest request,
//! so holding an arrow key through a folder of large photos never queues work up.

use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use egui::{ColorImage, RichText, TextureHandle, TextureOptions, Ui};
use image::{DynamicImage, GrayImage, RgbImage};
use jpeg_decoder::PixelFormat;
use pdfium_render::prelude::{PdfRenderConfig, Pdfium, PdfiumError};

use crate::archive;
use crate::format::{format_size, format_time, path_label};

/// How much of a text file is shown.
const TEXT_LIMIT: usize = 64 * 1024;
/// Bytes inspected for NUL characters to tell binary files from text.
const BINARY_SNIFF: usize = 8 * 1024;
/// Images larger than this on disk are not decoded (to bound memory and time).
const MAX_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
/// Decoded images are scaled down to fit in this many pixels per side.
const MAX_IMAGE_SIDE: u32 = 1024;
/// File extensions decoded as images (lower case).
const IMAGE_EXTENSIONS: [&str; 7] = ["png", "jpg", "jpeg", "gif", "bmp", "webp", "ico"];

/// What the worker produced for one path (plain data, safe to send between threads).
#[derive(Debug, Clone, PartialEq)]
pub enum Loaded {
    /// A decoded, possibly downscaled image.
    Image(ColorImage),
    /// The start of a text file, and whether it was cut off.
    Text {
        /// The text shown.
        text: String,
        /// The file is longer than what is shown.
        truncated: bool,
    },
    /// A file that is not text (contains NUL bytes) or an unsupported format.
    Binary,
    /// A folder and the number of items in it.
    Folder(usize),
    /// The item could not be read.
    Error(String),
}

/// Read `path` for previewing. Runs on the worker thread.
///
/// # Arguments
///
/// * `path` - File or folder to preview (on disk, or inside an archive).
///
/// # Returns
///
/// The preview content; failures are reported as [`Loaded::Error`].
pub fn load(path: &Path) -> Loaded {
    let kind = visual_kind(path);
    // Text needs only its start; pictures need the whole file.
    let read_limit = kind.map_or(TEXT_LIMIT as u64 + 1, |_| MAX_IMAGE_BYTES);
    let (contents, size) = match open(path, read_limit) {
        Ok(Opened::File(contents, size)) => (contents, size),
        Ok(Opened::Folder(count)) => return Loaded::Folder(count),
        Err(error) => return Loaded::Error(error),
    };
    match kind {
        Some(Visual::Image) if size <= MAX_IMAGE_BYTES => match contents.image() {
            Ok(image) => Loaded::Image(to_color_image(image, MAX_IMAGE_SIDE)),
            Err(error) => Loaded::Error(format!("cannot decode image: {error}")),
        },
        Some(Visual::Pdf) => load_pdf(&contents),
        Some(Visual::Image) | None => contents.text_start(),
    }
}

/// What [`open`] found at a path.
enum Opened<'a> {
    /// A file: its contents, and its full size in bytes.
    File(Contents<'a>, u64),
    /// A folder, and the number of items in it.
    Folder(usize),
}

/// A file's contents, ready to decode.
enum Contents<'a> {
    /// A file on disk, read as needed.
    Disk(&'a Path),
    /// A file inside an archive, already read into memory (possibly cut off).
    Memory(Vec<u8>),
}

/// Open `path` for previewing: a file or folder on disk, or inside an archive.
///
/// # Arguments
///
/// * `path` - What to open.
/// * `read_limit` - For a file inside an archive, the most bytes to read.
fn open(path: &Path, read_limit: u64) -> Result<Opened<'_>, String> {
    // A path that only *ends* at an archive is the archive file itself, on disk.
    if let Some(place) = archive::locate(path).filter(|place| !place.inner().is_empty()) {
        return match archive::read_file(&place, read_limit) {
            Ok(Some((bytes, size))) => Ok(Opened::File(Contents::Memory(bytes), size)),
            Ok(None) => archive::list(&place)
                .map(|entries| Opened::Folder(entries.len()))
                .map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
    }
    let metadata = fs::metadata(path).map_err(|error| error.to_string())?;
    if metadata.is_dir() {
        return fs::read_dir(path)
            .map(|entries| Opened::Folder(entries.count()))
            .map_err(|error| error.to_string());
    }
    Ok(Opened::File(Contents::Disk(path), metadata.len()))
}

impl Contents<'_> {
    /// Decode an image, recognising its format from its content rather than its
    /// extension, so a PNG saved as `.jpg` still shows.
    fn image(&self) -> image::ImageResult<DynamicImage> {
        match self {
            // One read of the whole file is quicker than the decoder's many small
            // reads through a buffer (the file is at most `MAX_IMAGE_BYTES`).
            Self::Disk(path) => image::ImageReader::new(Cursor::new(fs::read(path)?))
                .with_guessed_format()?
                .decode(),
            // `Cursor` gives a byte slice the seekable-reader interface of a file.
            Self::Memory(bytes) => image::ImageReader::new(Cursor::new(bytes.as_slice()))
                .with_guessed_format()?
                .decode(),
        }
    }

    /// Decode a JPEG at reduced scale (see [`decode_jpeg_scaled`]).
    fn jpeg_scaled(&self, side: u32) -> Option<DynamicImage> {
        match self {
            // Read whole, like `image` above.
            Self::Disk(path) => decode_jpeg_scaled(fs::read(path).ok()?.as_slice(), side),
            Self::Memory(bytes) => decode_jpeg_scaled(bytes.as_slice(), side),
        }
    }

    /// Render a PDF's first page to fit `side` pixels per side.
    fn pdf_first_page(&self, pdfium: &Pdfium, side: u32) -> Result<DynamicImage, PdfiumError> {
        let document = match self {
            Self::Disk(path) => pdfium.load_pdf_from_file(path, None)?,
            Self::Memory(bytes) => pdfium.load_pdf_from_byte_slice(bytes, None)?,
        };
        let page = document.pages().first()?;
        // Sides are at most a few thousand pixels, so this conversion cannot overflow.
        let side = side as i32;
        let config = PdfRenderConfig::new()
            .set_target_width(side)
            .set_maximum_height(side);
        page.render_with_config(&config)?.as_image()
    }

    /// The start of the file as text, or [`Loaded::Binary`] if it is not text.
    fn text_start(self) -> Loaded {
        let mut buffer = match self {
            Self::Disk(path) => {
                let mut buffer = Vec::with_capacity(TEXT_LIMIT + 1);
                // Read one byte past the limit to learn whether the file was cut off.
                let read = File::open(path)
                    .and_then(|file| file.take(TEXT_LIMIT as u64 + 1).read_to_end(&mut buffer));
                if let Err(error) = read {
                    return Loaded::Error(error.to_string());
                }
                buffer
            }
            Self::Memory(bytes) => bytes,
        };
        if buffer[..buffer.len().min(BINARY_SNIFF)].contains(&0) {
            return Loaded::Binary;
        }
        let truncated = buffer.len() > TEXT_LIMIT;
        buffer.truncate(TEXT_LIMIT);
        Loaded::Text {
            text: String::from_utf8_lossy(&buffer).into_owned(),
            truncated,
        }
    }
}

/// Files shown as a picture: images, and PDFs (their first page).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visual {
    /// A format the `image` crate decodes.
    Image,
    /// A PDF, rendered with PDFium.
    Pdf,
}

/// Whether `path` is shown as a picture, judged by its extension.
fn visual_kind(path: &Path) -> Option<Visual> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    if IMAGE_EXTENSIONS.contains(&extension.as_str()) {
        Some(Visual::Image)
    } else if extension == "pdf" {
        Some(Visual::Pdf)
    } else {
        None
    }
}

/// Whether [`decode_thumbnail`] can make a picture of `path` (by its extension).
///
/// # Arguments
///
/// * `path` - The file to check.
pub fn has_thumbnail(path: &Path) -> bool {
    visual_kind(path).is_some()
}

/// A small picture of an image or a PDF's first page, at most `side` pixels per side.
///
/// # Arguments
///
/// * `path` - The image or PDF, on disk or inside an archive.
/// * `side` - The largest width or height wanted, in pixels.
///
/// # Returns
///
/// `None` for other files, images over 64 MB, files that fail to decode, and PDFs
/// when PDFium is not available.
pub fn decode_thumbnail(path: &Path, side: u32) -> Option<ColorImage> {
    let kind = visual_kind(path)?;
    let Ok(Opened::File(contents, size)) = open(path, MAX_IMAGE_BYTES) else {
        return None;
    };
    let image = match kind {
        Visual::Image => {
            if size > MAX_IMAGE_BYTES {
                return None;
            }
            // Formats the fast path cannot handle (CMYK, 16-bit) fall back to full size.
            contents
                .jpeg_scaled(side)
                .or_else(|| contents.image().ok())?
        }
        Visual::Pdf => contents.pdf_first_page(pdfium()?, side).ok()?,
    };
    Some(to_color_image(image, side))
}

/// Decode a JPEG at the smallest of 1/1, 1/2, 1/4 or 1/8 scale that still covers
/// `side` pixels, skipping most of the decoding work for large photos.
///
/// # Returns
///
/// `None` if the data is not a JPEG or uses a pixel format other than 8-bit RGB or
/// grey.
fn decode_jpeg_scaled(reader: impl Read, side: u32) -> Option<DynamicImage> {
    let mut decoder = jpeg_decoder::Decoder::new(reader);
    let side = u16::try_from(side).unwrap_or(u16::MAX);
    let (width, height) = decoder.scale(side, side).ok()?;
    let pixels = decoder.decode().ok()?;
    let (width, height) = (u32::from(width), u32::from(height));
    match decoder.info()?.pixel_format {
        PixelFormat::RGB24 => RgbImage::from_raw(width, height, pixels).map(DynamicImage::from),
        PixelFormat::L8 => GrayImage::from_raw(width, height, pixels).map(DynamicImage::from),
        PixelFormat::L16 | PixelFormat::CMYK32 => None,
    }
}

/// Scale an image down to at most `side` pixels per side for display.
fn to_color_image(image: DynamicImage, side: u32) -> ColorImage {
    // `thumbnail` keeps the aspect ratio and is much faster than `resize`.
    let image = if image.width().max(image.height()) > side {
        image.thumbnail(side, side)
    } else {
        image
    };
    let rgba = image.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    ColorImage::from_rgba_unmultiplied(size, rgba.as_raw())
}

/// The PDFium library, bound on first use; `None` if it is not shipped or fails to load.
fn pdfium() -> Option<&'static Pdfium> {
    static PDFIUM: OnceLock<Option<Pdfium>> = OnceLock::new();
    PDFIUM
        .get_or_init(|| {
            let path =
                crate::bundled::library_path(Pdfium::pdfium_platform_library_name(), "pdfium")?;
            Pdfium::bind_to_library(path).ok().map(Pdfium::new)
        })
        .as_ref()
}

/// Render a PDF's first page for the preview pane.
fn load_pdf(contents: &Contents<'_>) -> Loaded {
    let Some(pdfium) = pdfium() else {
        return Loaded::Error("PDF preview needs the PDFium library, which was not found".into());
    };
    match contents.pdf_first_page(pdfium, MAX_IMAGE_SIDE) {
        Ok(image) => Loaded::Image(to_color_image(image, MAX_IMAGE_SIDE)),
        Err(error) => Loaded::Error(format!("cannot render PDF: {error}")),
    }
}

/// What is currently shown, with any image already uploaded to the GPU.
enum Shown {
    Image(TextureHandle),
    Other(Loaded),
}

/// The preview pane's state and its background worker.
pub struct Preview {
    requests: Sender<PathBuf>,
    results: Receiver<(PathBuf, Loaded)>,
    /// The path most recently requested.
    wanted: Option<PathBuf>,
    /// The path and content on screen.
    shown: Option<(PathBuf, Shown)>,
}

impl Preview {
    /// Start the preview worker.
    ///
    /// # Arguments
    ///
    /// * `ctx` - egui context, woken when a preview is ready.
    pub fn new(ctx: &egui::Context) -> Self {
        let (requests, request_receiver) = mpsc::channel::<PathBuf>();
        let (result_sender, results) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            // Ends when the `Preview` (and with it the request sender) is dropped.
            while let Ok(mut path) = request_receiver.recv() {
                // Skip straight to the newest request; older ones are stale.
                while let Ok(newer) = request_receiver.try_recv() {
                    path = newer;
                }
                let loaded = load(&path);
                if result_sender.send((path, loaded)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
        Self {
            requests,
            results,
            wanted: None,
            shown: None,
        }
    }

    /// Draw the pane for `path` (the cursor item), loading it if it changed.
    ///
    /// # Arguments
    ///
    /// * `ui` - Where to draw.
    /// * `path` - The item to preview, or `None` when nothing is under the cursor.
    pub fn show(&mut self, ui: &mut Ui, path: Option<PathBuf>) {
        if path != self.wanted {
            if let Some(path) = &path {
                // Fails only if the worker died, in which case nothing can be shown.
                let _ = self.requests.send(path.clone());
            }
            self.wanted = path;
        }
        for (path, loaded) in self.results.try_iter() {
            let shown = match loaded {
                Loaded::Image(image) => Shown::Image(ui.ctx().load_texture(
                    "preview",
                    image,
                    TextureOptions::LINEAR,
                )),
                other => Shown::Other(other),
            };
            self.shown = Some((path, shown));
        }
        let Some(wanted) = &self.wanted else {
            ui.weak("Nothing selected");
            return;
        };
        header(ui, wanted);
        ui.separator();
        match &self.shown {
            Some((path, shown)) if path == wanted => body(ui, shown),
            _ => {
                ui.spinner();
            }
        }
    }
}

/// Name, size and date of the previewed item.
fn header(ui: &mut Ui, path: &Path) {
    ui.strong(path_label(path));
    if let Ok(metadata) = fs::metadata(path) {
        let size = if metadata.is_dir() {
            String::new()
        } else {
            format_size(metadata.len())
        };
        let modified = metadata.modified().map(format_time).unwrap_or_default();
        ui.weak(format!("{size}   {modified}"));
    }
}

/// The preview content itself.
fn body(ui: &mut Ui, shown: &Shown) {
    egui::ScrollArea::both()
        .auto_shrink(false)
        .show(ui, |ui| match shown {
            Shown::Image(texture) => {
                let [width, height] = texture.size();
                ui.weak(format!("{width} x {height} px (preview)"));
                ui.add(
                    egui::Image::from_texture(egui::load::SizedTexture::from_handle(texture))
                        .max_width(ui.available_width())
                        .maintain_aspect_ratio(true),
                );
            }
            Shown::Other(Loaded::Text { text, truncated }) => {
                if *truncated {
                    ui.weak(format!("First {} shown", format_size(TEXT_LIMIT as u64)));
                }
                ui.add(egui::Label::new(RichText::new(text.as_str()).monospace()).wrap());
            }
            Shown::Other(Loaded::Binary) => {
                ui.weak("Binary file: no preview");
            }
            Shown::Other(Loaded::Folder(count)) => {
                ui.label(format!("Folder with {count} item(s)"));
            }
            Shown::Other(Loaded::Error(message)) => {
                ui.colored_label(ui.visuals().error_fg_color, message);
            }
            Shown::Other(Loaded::Image(_)) => {}
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_files_show_their_start() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let small = temp.path().join("notes.txt");
        fs::write(&small, "hello\nworld").expect("write small");
        assert_eq!(
            load(&small),
            Loaded::Text {
                text: "hello\nworld".to_owned(),
                truncated: false
            }
        );

        let big = temp.path().join("big.log");
        fs::write(&big, "x".repeat(TEXT_LIMIT + 10)).expect("write big");
        let Loaded::Text { text, truncated } = load(&big) else {
            panic!("expected text");
        };
        assert!(truncated);
        assert_eq!(text.len(), TEXT_LIMIT);
    }

    #[test]
    fn binary_files_and_folders_are_summarised() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let binary = temp.path().join("data.bin");
        fs::write(&binary, [0x7f, b'E', b'L', b'F', 0, 1, 2]).expect("write binary");
        assert_eq!(load(&binary), Loaded::Binary);
        assert_eq!(load(temp.path()), Loaded::Folder(1));
        assert!(matches!(
            load(&temp.path().join("missing")),
            Loaded::Error(_)
        ));
    }

    #[test]
    fn large_images_are_scaled_down() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("wide.PNG");
        image::RgbaImage::from_pixel(2048, 512, image::Rgba([10, 20, 30, 255]))
            .save(&path)
            .expect("write png");
        let Loaded::Image(image) = load(&path) else {
            panic!("expected an image");
        };
        assert_eq!(
            image.size,
            [1024, 256],
            "aspect ratio kept, longest side 1024"
        );
    }

    /// A minimal valid one-page PDF (a 200 x 100 point page with a filled square).
    fn tiny_pdf() -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>",
            "<< /Length 24 >>\nstream\n10 10 50 50 re f\nendstream",
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::with_capacity(objects.len());
        for (index, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend(format!("{} 0 obj\n{body}\nendobj\n", index + 1).bytes());
        }
        let xref = pdf.len();
        pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for offset in offsets {
            pdf.extend(format!("{offset:010} 00000 n \n").bytes());
        }
        pdf.extend(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .bytes(),
        );
        pdf
    }

    #[test]
    fn pdfs_render_their_first_page() {
        if pdfium().is_none() {
            eprintln!("skipping: PDFium not available (run .github/scripts/fetch-pdfium.sh)");
            return;
        }
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("doc.PDF");
        fs::write(&path, tiny_pdf()).expect("write pdf");
        let Loaded::Image(image) = load(&path) else {
            panic!("expected a rendered page, got {:?}", load(&path));
        };
        // A 2:1 page rendered 1024 wide keeps its aspect ratio.
        assert_eq!(image.size, [1024, 512]);
    }

    #[test]
    fn broken_pdfs_report_an_error() {
        if pdfium().is_none() {
            return;
        }
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("broken.pdf");
        fs::write(&path, b"%PDF-1.4 not really").expect("write");
        assert!(matches!(load(&path), Loaded::Error(message) if message.contains("PDF")));
    }

    #[test]
    fn thumbnails_fit_the_requested_side() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let png = temp.path().join("wide.PNG");
        image::RgbaImage::new(300, 150)
            .save(&png)
            .expect("write png");
        let thumbnail = decode_thumbnail(&png, 128).expect("png thumbnail");
        assert_eq!(thumbnail.size, [128, 64], "keeps the 2:1 aspect ratio");
        // Images already smaller than the side are not enlarged.
        assert_eq!(decode_thumbnail(&png, 512).expect("png").size, [300, 150]);

        let text = temp.path().join("notes.txt");
        fs::write(&text, "hello").expect("write text");
        assert!(!has_thumbnail(&text));
        assert_eq!(decode_thumbnail(&text, 128), None);
        let broken = temp.path().join("broken.jpg");
        fs::write(&broken, "not a jpeg").expect("write broken");
        assert!(has_thumbnail(&broken));
        assert_eq!(decode_thumbnail(&broken, 128), None);

        if pdfium().is_some() {
            let pdf = temp.path().join("doc.pdf");
            fs::write(&pdf, tiny_pdf()).expect("write pdf");
            assert_eq!(decode_thumbnail(&pdf, 128).expect("pdf").size, [128, 64]);
        }
    }

    #[test]
    fn files_inside_archives_preview_and_make_thumbnails() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let mut jpeg = Vec::new();
        RgbImage::from_fn(1600, 800, |x, _| image::Rgb([x as u8, 0, 0]))
            .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .expect("encode jpeg");
        let zip = temp.path().join("photos.zip");
        crate::archive::tests::write_zip(
            &zip,
            &[("trip/photo.jpg", &jpeg), ("trip/notes.txt", b"day one")],
        );
        let photo = zip.join("trip").join("photo.jpg");
        assert_eq!(
            decode_thumbnail(&photo, 128).expect("thumbnail").size,
            [128, 64]
        );
        assert!(matches!(load(&photo), Loaded::Image(image) if image.size == [1024, 512]));
        assert_eq!(
            load(&zip.join("trip").join("notes.txt")),
            Loaded::Text {
                text: "day one".to_owned(),
                truncated: false
            }
        );
        assert_eq!(load(&zip.join("trip")), Loaded::Folder(2));
        // The archive file itself is an ordinary (binary) file on disk.
        assert_eq!(load(&zip), Loaded::Binary);
    }

    #[test]
    fn jpeg_thumbnails_decode_at_reduced_scale() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("photo.jpg");
        RgbImage::from_fn(1600, 800, |x, _| image::Rgb([x as u8, 0, 0]))
            .save(&path)
            .expect("write jpeg");
        // 1/8 scale (200 x 100) is the smallest that still covers 128 pixels.
        let scaled = Contents::Disk(&path)
            .jpeg_scaled(128)
            .expect("scaled decode");
        assert_eq!((scaled.width(), scaled.height()), (200, 100));
        assert_eq!(
            decode_thumbnail(&path, 128).expect("thumbnail").size,
            [128, 64]
        );
        let png = temp.path().join("not-a-jpeg.jpg");
        image::RgbaImage::new(4, 4)
            .save_with_format(&png, image::ImageFormat::Png)
            .expect("write png");
        assert!(
            Contents::Disk(&png).jpeg_scaled(128).is_none(),
            "not a JPEG inside"
        );
        assert_eq!(decode_thumbnail(&png, 128).expect("fallback").size, [4, 4]);
    }

    #[test]
    fn broken_images_report_an_error() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("broken.jpg");
        fs::write(&path, b"not really a jpeg").expect("write");
        assert!(matches!(load(&path), Loaded::Error(message) if message.contains("decode")));
    }
}
