//! The preview pane: shows the file under the cursor (image, text, or a summary).
//!
//! Files are read on one background worker that always skips to the newest request,
//! so holding an arrow key through a folder of large photos never queues work up.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use egui::{ColorImage, RichText, TextureHandle, TextureOptions, Ui};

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
/// * `path` - File or folder to preview.
///
/// # Returns
///
/// The preview content; failures are reported as [`Loaded::Error`].
pub fn load(path: &Path) -> Loaded {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return Loaded::Error(error.to_string()),
    };
    if metadata.is_dir() {
        return match fs::read_dir(path) {
            Ok(entries) => Loaded::Folder(entries.count()),
            Err(error) => Loaded::Error(error.to_string()),
        };
    }
    let is_image = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| IMAGE_EXTENSIONS.contains(&extension.to_lowercase().as_str()));
    if is_image && metadata.len() <= MAX_IMAGE_BYTES {
        return load_image(path);
    }
    load_text(path)
}

/// Decode an image and scale it down to at most [`MAX_IMAGE_SIDE`] pixels per side.
fn load_image(path: &Path) -> Loaded {
    match image::open(path) {
        Ok(image) => {
            // `thumbnail` keeps the aspect ratio and is much faster than `resize`.
            let image = if image.width().max(image.height()) > MAX_IMAGE_SIDE {
                image.thumbnail(MAX_IMAGE_SIDE, MAX_IMAGE_SIDE)
            } else {
                image
            };
            let rgba = image.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            Loaded::Image(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
        }
        Err(error) => Loaded::Error(format!("cannot decode image: {error}")),
    }
}

/// Read the start of a file as text, or report it as binary.
fn load_text(path: &Path) -> Loaded {
    let mut buffer = Vec::with_capacity(TEXT_LIMIT + 1);
    // Read one byte past the limit to learn whether the file was cut off.
    let read =
        File::open(path).and_then(|file| file.take(TEXT_LIMIT as u64 + 1).read_to_end(&mut buffer));
    if let Err(error) = read {
        return Loaded::Error(error.to_string());
    }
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

    #[test]
    fn broken_images_report_an_error() {
        let temp = tempfile::tempdir().expect("create temp dir");
        let path = temp.path().join("broken.jpg");
        fs::write(&path, b"not really a jpeg").expect("write");
        assert!(matches!(load(&path), Loaded::Error(message) if message.contains("decode")));
    }
}
