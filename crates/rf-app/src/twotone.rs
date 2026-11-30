//! Two-tone command pictures for the Windows look (Stephen's patch), after Windows 11 File Explorer's command bar and menus: thin
//! outlines, no filled shapes, white (the text colour) with a part in the accent colour (the scissors' rings, the front page of
//! Copy, the cursor of Rename). The shapes are Lucide's (the app's own icon set, 24 x 24 strokes), split into a white part and an
//! accent part; each colour and size is drawn once with resvg and kept.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::assets::IconName as L;
use gpui_kit::*;

/// One part of a picture: in the accent colour (`true`) or the text colour (`false`), and its SVG elements.
type Part = (bool, &'static str);

/// The parts of the pictures that have a two-tone form.
fn parts(icon: L) -> Option<&'static [Part]> {
    Some(match icon {
        // Cut: the rings accent, the blades white
        L::Scissors => &[
            (false, r#"<path d="M8.12 8.12 12 12M20 4 8.12 15.88M14.8 14.8 20 20"/>"#),
            (true, r#"<circle cx="6" cy="6" r="3"/><circle cx="6" cy="18" r="3"/>"#),
        ],
        // Copy: the page behind white, the front page accent
        L::Copy => &[
            (false, r#"<path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/>"#),
            (true, r#"<rect width="14" height="14" x="8" y="8" rx="2" ry="2"/>"#),
        ],
        // Duplicate: as Copy, with the plus accent too
        L::CopyPlus => &[
            (false, r#"<path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/>"#),
            (true, r#"<rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M15 12v6M12 15h6"/>"#),
        ],
        // Paste: the clipboard white, the arrow going in accent
        L::ClipboardPaste => &[
            (false, r#"<path d="M16 4h2a2 2 0 0 1 2 2v1.344M8 4H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 1.793-1.113"/><rect x="8" y="2" width="8" height="4" rx="1"/>"#),
            (true, r#"<path d="M11 14h10M17 18l4-4-4-4"/>"#),
        ],
        // Copy as path: the clipboard white, the arrow coming out accent
        L::ClipboardCopy => &[
            (false, r#"<rect width="8" height="4" x="8" y="2" rx="1" ry="1"/><path d="M8 4H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2M16 4h2a2 2 0 0 1 2 2v4"/>"#),
            (true, r#"<path d="M21 14H11M15 10l-4 4 4 4"/>"#),
        ],
        // Rename: the box white, the text cursor accent
        L::TextCursorInput => &[
            (false, r#"<path d="M13 8h7a2 2 0 0 1 2 2v4a2 2 0 0 1-2 2h-7M5 16H4a2 2 0 0 1-2-2v-4a2 2 0 0 1 2-2h1"/>"#),
            (true, r#"<path d="M12 20h-1a2 2 0 0 1-2-2 2 2 0 0 1-2 2H6M6 4h1a2 2 0 0 1 2 2 2 2 0 0 1 2-2h1M9 6v12"/>"#),
        ],
        // Rename (pencil): the pencil white, the line accent
        L::PencilLine => &[
            (false, r#"<path d="M15 5l4 4M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497z"/>"#),
            (true, r#"<path d="M13 21h8"/>"#),
        ],
        // Share: the points white, the links accent
        L::Share2 => &[
            (false, r#"<circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/>"#),
            (true, r#"<path d="M8.59 13.51l6.83 3.98M15.41 6.51l-6.82 3.98"/>"#),
        ],
        // white alone, as Explorer has them
        L::Trash => &[(false, r#"<path d="M10 11v6M14 11v6M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6M3 6h18M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>"#)],
        L::Wrench => &[(false, r#"<path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.106-3.105c.32-.322.863-.22.983.218a6 6 0 0 1-8.259 7.057l-7.91 7.91a1 1 0 0 1-2.999-3l7.91-7.91a6 6 0 0 1 7.057-8.259c.438.12.54.662.219.984z"/>"#)],
        L::Ellipsis => &[(false, r#"<circle cx="12" cy="12" r="1"/><circle cx="19" cy="12" r="1"/><circle cx="5" cy="12" r="1"/>"#)],
        L::RotateCw => &[(false, r#"<path d="M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8M21 3v5h-5"/>"#)],
        L::LayoutGrid => &[(false, r#"<rect width="7" height="7" x="3" y="3" rx="1"/><rect width="7" height="7" x="14" y="3" rx="1"/><rect width="7" height="7" x="14" y="14" rx="1"/><rect width="7" height="7" x="3" y="14" rx="1"/>"#)],
        // Info: the circle white, the i accent
        L::Info => &[(false, r#"<circle cx="12" cy="12" r="10"/>"#), (true, r#"<path d="M12 16v-4M12 8h.01"/>"#)],
        // New: the circle white, the plus accent
        L::CirclePlus => &[(false, r#"<circle cx="12" cy="12" r="10"/>"#), (true, r#"<path d="M8 12h8M12 8v8"/>"#)],
        L::FolderPlus => &[
            (false, r#"<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>"#),
            (true, r#"<path d="M12 10v6M9 13h6"/>"#),
        ],
        L::FilePlus => &[
            (false, r#"<path d="M6 22a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h8a2.4 2.4 0 0 1 1.704.706l3.588 3.588A2.4 2.4 0 0 1 20 8v12a2 2 0 0 1-2 2zM14 2v5a1 1 0 0 0 1 1h5"/>"#),
            (true, r#"<path d="M9 15h6M12 18v-6"/>"#),
        ],
        L::SquarePlus => &[(false, r#"<rect width="18" height="18" x="3" y="3" rx="2"/>"#), (true, r#"<path d="M8 12h8M12 8v8"/>"#)],
        // Group by: the tree on the left accent, the three lines white
        L::ListTree => &[(false, r#"<path d="M21 12h-8M21 6H8M21 18h-8"/>"#), (true, r#"<path d="M3 6v4c0 1.1.9 2 2 2h3M3 10v6c0 1.1.9 2 2 2h3"/>"#)],
        // Pin: the head accent (no fill), the needle white
        L::Pin => &[
            (false, r#"<path d="M12 17v5"/>"#),
            (true, r#"<path d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z"/>"#),
        ],
        // Disk usage: the small slice accent
        L::ChartPie => &[
            (false, r#"<path d="M21.21 15.89A10 10 0 1 1 8 2.83"/>"#),
            (true, r#"<path d="M21 12c.552 0 1.005-.449.95-.998a10 10 0 0 0-8.953-8.951c-.55-.055-.998.398-.998.95v8a1 1 0 0 0 1 1z"/>"#),
        ],
        // Hidden items: the eye white, the iris accent
        L::Eye => &[
            (false, r#"<path d="M2.062 12.348a1 1 0 0 1 0-.696 10.75 10.75 0 0 1 19.876 0 1 1 0 0 1 0 .696 10.75 10.75 0 0 1-19.876 0"/>"#),
            (true, r#"<circle cx="12" cy="12" r="3"/>"#),
        ],
        // Show more options: the box white, the arrow accent
        L::SquareArrowOutUpRight => &[
            (false, r#"<path d="M21 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h6"/>"#),
            (true, r#"<path d="M21 3l-9 9M15 3h6v6"/>"#),
        ],
        // Customize menu: the lines white, the circles accent
        L::Settings2 => &[(false, r#"<path d="M14 17H5M19 7h-9"/>"#), (true, r#"<circle cx="17" cy="17" r="3"/><circle cx="7" cy="7" r="3"/>"#)],
        // App extensions: the blocks white, the top right square accent
        L::Blocks => &[
            (false, r#"<path d="M10 22V7a1 1 0 0 0-1-1H4a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-5a1 1 0 0 0-1-1H2"/>"#),
            (true, r#"<rect x="14" y="2" width="8" height="8" rx="1"/>"#),
        ],
        // Create shortcut: white alone
        L::Link => &[(false, r#"<path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"/>"#)],
        // Sort: the arrow going up white, the one going down accent
        L::ArrowUpDown => &[(false, r#"<path d="M3 8l4-4 4 4M7 4v16"/>"#), (true, r#"<path d="M21 16l-4 4-4-4M17 20V4"/>"#)],
        _ => return None,
    })
}

/// Explorer's blue for the coloured part (its command bar keeps it whatever the accent is).
fn accent(dark: bool) -> Hsla {
    rgb(if dark { 0x60CDFF } else { 0x0067C0 }).into()
}

fn hex(c: Hsla) -> (String, f32) {
    let r: Rgba = c.into();
    let to = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    (format!("#{:02x}{:02x}{:02x}", to(r.r), to(r.g), to(r.b)), r.a)
}

/// The extract pictures: the folder in Explorer's folder yellow, the arrow in the text colour (Stephen's patch).
fn folder_parts(icon: L) -> Option<(&'static str, &'static str)> {
    Some(match icon {
        L::FolderOutput => (
            r#"<path d="M2 7.5V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H20a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H4a2 2 0 0 1-2-1.5"/>"#,
            r#"<path d="M2 13h10M5 10l-3 3 3 3"/>"#,
        ),
        L::FolderDown => (
            r#"<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>"#,
            r#"<path d="M12 10v6M15 13l-3 3-3-3"/>"#,
        ),
        _ => return None,
    })
}

/// The picture for `icon` in these colours, `px` device pixels square. `None` for a picture with no two-tone form.
pub fn picture(icon: L, base: Hsla, dark: bool, enabled: bool, px: u32) -> Option<Arc<RenderImage>> {
    if let Some((folder, arrow)) = folder_parts(icon) {
        let yellow: Hsla = rgb(if dark { 0xF0C75E } else { 0xE2B53A }).into();
        let folder_c = if enabled { yellow } else { base };
        let key = format!("{icon:?}:{:?}:{dark}:{enabled}:{px}", hex(base));
        static FOLDERS: OnceLock<Mutex<HashMap<String, Option<Arc<RenderImage>>>>> = OnceLock::new();
        let cache = FOLDERS.get_or_init(Default::default);
        if let Some(hit) = cache.lock().ok()?.get(&key) {
            return hit.clone();
        }
        let ((fc, fa), (ac, aa)) = (hex(folder_c), hex(base));
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><g stroke="{fc}" stroke-opacity="{fa}">{folder}</g><g stroke="{ac}" stroke-opacity="{aa}">{arrow}</g></svg>"#
        );
        let img = crate::icon_theme::raster_svg_bytes(svg.as_bytes(), px);
        if let Ok(mut c) = cache.lock() {
            c.insert(key, img.clone());
        }
        return img;
    }
    let parts = parts(icon)?;
    let accent = if enabled { accent(dark) } else { base };
    let key = format!("{icon:?}:{:?}:{dark}:{enabled}:{px}", hex(base));
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<RenderImage>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(hit) = cache.lock().ok()?.get(&key) {
        return hit.clone();
    }
    let mut svg = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round">"#,
    );
    for (is_accent, el) in parts {
        let (c, a) = hex(if *is_accent { accent } else { base });
        svg.push_str(&format!(r#"<g stroke="{c}" stroke-opacity="{a}">{el}</g>"#));
    }
    svg.push_str("</svg>");
    let img = crate::icon_theme::raster_svg_bytes(svg.as_bytes(), px);
    if let Ok(mut c) = cache.lock() {
        c.insert(key, img.clone());
    }
    img
}

/// One of the search box's scope pictures (Stephen's patch, after the user's drawings): two folders one above the other, each with a
/// short line before it (this folder alone), or the second one hanging from the first (this folder and its subfolders).
pub fn scope_element(subfolders: bool, size: Pixels, base: Hsla) -> AnyElement {
    let body = if subfolders {
        r#"<path d="M2 7h3"/><path d="M8.5 3.5h2.6l1.4 1.8h6.8a1 1 0 0 1 1 1v3.4a1 1 0 0 1-1 1H8.5a1 1 0 0 1-1-1V4.5a1 1 0 0 1 1-1z"/><path d="M10 11v6.2h2.5"/><path d="M13.5 13.6h2.6l1.4 1.8h4.8a1 1 0 0 1 1 1v3.4a1 1 0 0 1-1 1h-8.8a1 1 0 0 1-1-1v-5.2a1 1 0 0 1 1-1z"/>"#
    } else {
        r#"<path d="M2 7.2h4M2 17.2h4"/><path d="M9.5 3.5h2.6l1.4 1.8h7a1 1 0 0 1 1 1v3.4a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1V4.5a1 1 0 0 1 1-1z"/><path d="M9.5 13.5h2.6l1.4 1.8h7a1 1 0 0 1 1 1v3.4a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1v-5.2a1 1 0 0 1 1-1z"/>"#
    };
    let px = (f32::from(size) * 2.).round().max(16.) as u32;
    let (c, a) = hex(base);
    let key = format!("scope:{subfolders}:{c}:{a}:{px}");
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<RenderImage>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let hit = cache.lock().ok().and_then(|c| c.get(&key).cloned());
    let img = match hit {
        Some(img) => img,
        None => {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><g stroke="{c}" stroke-opacity="{a}">{body}</g></svg>"#
            );
            let img = crate::icon_theme::raster_svg_bytes(svg.as_bytes(), px);
            if let Ok(mut c) = cache.lock() {
                c.insert(key, img.clone());
            }
            img
        }
    };
    match img {
        Some(img) => gpui_kit::img(img).size(size).flex_shrink_0().into_any_element(),
        None => gpui_kit::component::Icon::new(if subfolders { L::FolderTree } else { L::Folders }).size(size).into_any_element(),
    }
}

/// The picture as an element `size` logical pixels square, drawn at twice that for sharpness.
pub fn element(icon: L, size: Pixels, base: Hsla, dark: bool, enabled: bool) -> Option<AnyElement> {
    let px = (f32::from(size) * 2.).round().max(16.) as u32;
    let img = picture(icon, base, dark, enabled, px)?;
    Some(gpui_kit::img(img).size(size).flex_shrink_0().into_any_element())
}
