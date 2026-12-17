//! Pictures of presets.

use std::path::Path;

use gtk::gdk_pixbuf::Pixbuf;
use gtk::{gdk, glib};

/// Pixels across; enough for the large picture on a high-resolution screen.
const SIZE: i32 = 512;

/// Loads a picture no larger than it is shown. Photos can have fifty million
/// pixels, which would take up hundreds of megabytes.
pub fn load(path: &Path) -> Option<gdk::Texture> {
    let picture = match Pixbuf::file_info(path) {
        Some((_, width, height)) if width.min(height) <= SIZE => Pixbuf::from_file(path),
        Some((_, width, height)) => {
            // The shorter side counts, since the picture fills a circle.
            let (width, height) = if width < height {
                (SIZE, -1)
            } else {
                (-1, SIZE)
            };
            Pixbuf::from_file_at_scale(path, width, height, true)
        }
        // Not known to this library, but perhaps to the other.
        None => return gdk::Texture::from_filename(path).ok(),
    };
    let picture = picture.ok()?;
    // As the camera was held.
    let picture = picture.apply_embedded_orientation().unwrap_or(picture);
    let format = if picture.has_alpha() {
        gdk::MemoryFormat::R8g8b8a8
    } else {
        gdk::MemoryFormat::R8g8b8
    };
    let texture = gdk::MemoryTexture::new(
        picture.width(),
        picture.height(),
        format,
        &glib::Bytes::from_owned(picture.read_pixel_bytes()),
        picture.rowstride() as usize,
    );
    Some(gtk::glib::object::Cast::upcast(texture))
}
