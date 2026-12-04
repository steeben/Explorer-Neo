//! Settings > Appearance > "App icon": the user's icon on rustyfiles' own shortcuts (the work is `rf_win::app_icon`).

use gpui_kit::*;

use crate::t;

/// The Choose… button: a file dialog for an icon, then [`set`].
pub fn pick(window: &mut Window, cx: &mut App) {
    let _ = window;
    let (send, receive) = futures::channel::oneshot::channel();
    let (title, files) = (t!("Simge seçin"), t!("Simge dosyaları"));
    rf_win::sta::run(move |owner| {
        let _ = send.send(rf_win::dialogs::pick(owner, title, rf_win::dialogs::Pick::File { filters: &[(files, "*.ico;*.exe;*.dll")] }));
    });
    cx.spawn(async move |cx| {
        if let Ok(Some(path)) = receive.await {
            let _ = cx.update(|cx| set(Some(path.to_string_lossy().into_owned()), cx));
        }
    })
    .detach();
}

/// Keeps `icon` (`None`: the program's own) and writes it into the shortcuts.
pub fn set(icon: Option<String>, cx: &mut App) {
    let wanted = icon.clone();
    crate::settings::update(cx, move |s| s.app_icon = wanted);
    write(icon);
}

/// At start: the chosen icon goes back on shortcuts that an update wrote again (nothing when none is chosen).
pub fn reapply(icon: Option<String>) {
    if icon.is_some() {
        write(icon);
    }
}

/// File Explorer's own program, whose icon the Windows look gives rustyfiles (Stephen's patch).
pub fn explorer_exe() -> Option<String> {
    let w = std::env::var_os("WINDIR")?;
    let p = std::path::Path::new(&w).join("explorer.exe");
    p.exists().then(|| p.to_string_lossy().into_owned())
}

/// Stephen's patch: File Explorer's icon at a menu row's size; `None` until it is read (the caller has its own picture then).
pub fn explorer_menu_icon(images: &mut crate::image_cache::ImageCache, cx: &mut gpui_kit::Context<crate::image_cache::ImageCache>) -> Option<std::sync::Arc<gpui_kit::RenderImage>> {
    static EXE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let exe = EXE.get_or_init(explorer_exe).as_deref()?;
    images.shell_icon_ui(exe, 16, cx)
}

/// Stephen's patch: the picture of the terminal "Open in Terminal" starts, at a menu row's size (Windows Terminal's, as in
/// Windows' menu); `None` until it is read.
pub fn terminal_menu_icon(images: &mut crate::image_cache::ImageCache, cx: &mut gpui_kit::Context<crate::image_cache::ImageCache>) -> Option<std::sync::Arc<gpui_kit::RenderImage>> {
    images.shell_icon_ui(&rf_win::shell::terminal_icon_source(), 16, cx)
}

/// The icon rustyfiles shows (its windows and its shortcuts): the one chosen in Settings, else File Explorer's in the Windows look,
/// else the program's own (`None`).
pub fn effective(chosen: Option<&str>) -> Option<String> {
    // (the Windows look no longer changes it: File Explorer's icon is a choice of its own in Settings > Appearance > App icon)
    chosen.map(str::trim).filter(|c| !c.is_empty()).map(str::to_string)
}

/// The shortcuts get `icon` (`None`: the program's own).
pub fn write_now(icon: Option<String>) {
    write(icon);
}

fn write(icon: Option<String>) {
    std::thread::spawn(move || {
        rf_win::shell::ensure_com();
        let n = rf_win::app_icon::apply(icon.as_deref());
        if n > 0 {
            log::info!("app icon: {n} shortcut(s) changed");
        }
    });
}
