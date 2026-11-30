//! The picture archives get when rustyfiles is their app (Stephen's patch): `assets/archive.svg`, made into a Windows icon file (every
//! size Windows asks for, as PNG entries) in the config folder, for the `DefaultIcon` of rustyfiles' archive type.

use std::path::PathBuf;

const SVG: &[u8] = include_bytes!("../assets/archive.svg");
const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

/// The icon file, written when it is not there yet (or `again`). `None` when it could not be made.
pub fn ensure(again: bool) -> Option<PathBuf> {
    let path = crate::settings::app_dir()?.join("archive.ico");
    if path.exists() && !again {
        return Some(path);
    }
    let bytes = ico()?;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}

/// Once a run, off the UI thread: an icon file made from an older picture is made again from this one, and Windows is told, so the
/// archives' picture follows the app's.
pub fn refresh_once() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::thread::spawn(|| {
            let Some(path) = crate::settings::app_dir().map(|d| d.join("archive.ico")) else { return };
            let Ok(old) = std::fs::read(&path) else { return };
            let Some(new) = ico() else { return };
            if old != new && std::fs::write(&path, new).is_ok() {
                rf_win::shell::notify_assoc_changed();
            }
        });
    });
}

/// The SVG drawn at `px` square, straight (not premultiplied) RGBA.
/// Any SVG drawn at `px` square, straight RGBA.
fn rgba_of(svg: &[u8], px: u32) -> Option<Vec<u8>> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default()).ok()?;
    let scale = px as f32 / tree.size().width().max(tree.size().height()).max(1.);
    let mut pix = tiny_skia::Pixmap::new(px, px)?;
    // (a picture wider than tall, or taller than wide, is centred in the square)
    let (dx, dy) = ((px as f32 - tree.size().width() * scale) / 2., (px as f32 - tree.size().height() * scale) / 2.);
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale).post_translate(dx, dy), &mut pix.as_mut());
    let mut bytes = pix.take();
    for p in bytes.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Some(bytes)
}

fn png(px: u32) -> Option<Vec<u8>> {
    png_of(SVG, px)
}

fn png_of(svg: &[u8], px: u32) -> Option<Vec<u8>> {
    use image::ImageEncoder;
    let raw = rgba_of(svg, px)?;
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out).write_image(&raw, px, px, image::ExtendedColorType::Rgba8).ok()?;
    Some(out)
}

/// An `.ico` file of PNG images, one for each of [`SIZES`].
pub(crate) fn ico() -> Option<Vec<u8>> {
    ico_of(SVG)
}

/// An `.ico` file of any SVG (the program's own icon, `assets/rustyfiles.ico`, is made from `assets/rustyfiles.svg` with
/// `cargo test -p rf-app --lib make_app_icon -- --ignored`).
pub(crate) fn ico_of(svg: &[u8]) -> Option<Vec<u8>> {
    let _ = png;
    let images: Vec<(u32, Vec<u8>)> = SIZES.iter().map(|&s| png_of(svg, s).map(|b| (s, b))).collect::<Option<_>>()?;
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (s, b) in &images {
        let side = if *s >= 256 { 0 } else { *s as u8 };
        out.extend_from_slice(&[side, side, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += b.len() as u32;
    }
    for (_, b) in images {
        out.extend(b);
    }
    Some(out)
}

#[cfg(test)]
mod make_app_icon {
    /// Writes `assets/rustyfiles.ico` and `assets/rustyfiles.png` from `assets/rustyfiles.svg` (run by hand when the picture changes).
    #[test]
    #[ignore]
    fn make_app_icon() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        let svg = std::fs::read(dir.join("rustyfiles.svg")).unwrap();
        std::fs::write(dir.join("rustyfiles.ico"), super::ico_of(&svg).unwrap()).unwrap();
        std::fs::write(dir.join("rustyfiles.png"), super::png_of(&svg, 256).unwrap()).unwrap();
        // (a large one for the splash, `tools/splash/make_neo_splash.ps1`: in the temp folder, not kept)
        std::fs::write(std::env::temp_dir().join("explorer-neo-icon-512.png"), super::png_of(&svg, 512).unwrap()).unwrap();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_icon_has_every_size_and_png_images() {
        let b = super::ico().expect("the icon is made");
        assert_eq!(&b[..4], &[0, 0, 1, 0]);
        assert_eq!(u16::from_le_bytes([b[4], b[5]]) as usize, super::SIZES.len());
        let first = u32::from_le_bytes([b[18], b[19], b[20], b[21]]) as usize;
        assert_eq!(&b[first..first + 4], b"\x89PNG");
    }
}
