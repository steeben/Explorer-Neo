//! Window chrome: title bar with tabs, toolbar (nav + breadcrumb/address + search),
//! sidebar, active tab content, status bar.

use crate::t;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as L;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Icon, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_core::{Location, format};

use crate::actions::*;
use crate::folder_view::{FolderEvent, FolderView, ViewMode};
use crate::image_cache::ImageCache;
use crate::preview::Preview;
use crate::places::{self, Places};
use crate::theme::{self, Palette};

// the sidebar's folder tree (setting `sidebar_tree`): the view and the window's hooks for it
#[path = "sidebar_tree.rs"]
pub(crate) mod sidebar_tree;
// the preview pane under the file list (setting `preview_position` = bottom)
#[path = "preview_dock.rs"]
mod preview_dock;
// commands typed into the address field (setting `address_commands`): what the Enter handler does with text that is not a place
#[path = "address_cmd.rs"]
mod address_cmd;

/// Payload while a pinned sidebar entry is dragged (reordering).
#[derive(Clone)]
struct PinDrag {
    ix: usize,
    /// Identity of the dragged pin (indices of the drawn list can be stale).
    path: PathBuf,
    title: SharedString,
}

impl Render for PinDrag {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        div()
            .px_3()
            .py_1p5()
            .rounded(theme::RADIUS)
            .bg(p.card_bg)
            .border_1()
            .border_color(p.accent)
            .text_sm()
            .text_color(p.text)
            .shadow_md()
            .child(self.title.clone())
    }
}

/// Stephen's patch: the tab being dragged (its index + 1, 0 for none): let go outside the window, it is pulled off into a window of its
/// own (`Workspace::tear_off`).
static TAB_DRAGGING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Where in the dragged tab it was grabbed (logical px from its left edge, as f32 bits).
static TAB_GRAB: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The tab strip draws the dragged tab itself, under the pointer (the tabs of one width): the drag's own picture is then nothing.
static TAB_LIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The dragged tab was pulled off into a window of its own while the button is still held: what the drop then lands on does nothing.
static TAB_TORN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How far the dragged tab is pulled past the strip's first or last place (logical px, as f32 bits): it follows with more and more
/// resistance ([`tab_rubber`]) and comes off into a window of its own past [`TAB_PULL_OFF`].
static TAB_PULL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The pull (logical px of the pointer past the last place) at which a tab snaps off.
const TAB_PULL_OFF: f32 = 150.0;

/// Where a tab pulled `d` px past the end of the strip is drawn: it follows less and less, never past 96 px.
fn tab_rubber(d: f32) -> f32 {
    const R: f32 = 96.0;
    let d = d.max(0.0);
    R * (1.0 - 1.0 / (d * 0.9 / R + 1.0))
}

/// A main window as the merge of a dragged window sees it.
struct MergeWin {
    handle: AnyWindowHandle,
    ws: Entity<Workspace>,
    hwnd: isize,
    scale: f32,
}

/// Every main window (not an Open / Save dialog's).
fn merge_windows(cx: &mut App) -> Vec<MergeWin> {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    let mut wins = Vec::new();
    for (handle, ws) in list {
        let Some(ws) = ws.upgrade() else { continue };
        if ws.read(cx).picker.is_some() {
            continue;
        }
        if let Ok((hwnd, scale)) = handle.update(cx, |_, window, _| (crate::look::window::hwnd_of(window), window.scale_factor())) {
            wins.push(MergeWin { handle, ws, hwnd, scale });
        }
    }
    wins
}

/// The main window whose tab strip is right under the dragged window at `pt` (the screen's pixels): its place in `wins`.
fn merge_target(wins: &[MergeWin], dragged: isize, pt: (i32, i32)) -> Option<usize> {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDNEXT, GetTopWindow, GetWindow, GetWindowRect, IsIconic, IsWindowVisible};
    let p = POINT { x: pt.0, y: pt.1 };
    let strip_h = f32::from(theme::titlebar_h());
    unsafe {
        // from the top of the screen's stack down
        let mut h = GetTopWindow(None).unwrap_or_default();
        let mut guard = 0;
        while !h.is_invalid() && guard < 4096 {
            guard += 1;
            let raw = h.0 as isize;
            if raw != dragged && IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() {
                let mut r = RECT::default();
                if GetWindowRect(h, &mut r).is_ok() && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom {
                    // (the first window there decides: one of ours with the pointer in its strip, or nothing)
                    if let Some(ix) = wins.iter().position(|w| w.hwnd == raw) {
                        return ((p.y as f32) < r.top as f32 + strip_h * wins[ix].scale + 8.0).then_some(ix);
                    }
                    // (a window of another program over ours hides it; a see-through helper window does not)
                    let (cw, ch) = (r.right - r.left, r.bottom - r.top);
                    if cw > 8 && ch > 8 && !is_layered_or_tool(h) {
                        return None;
                    }
                }
            }
            h = GetWindow(h, GW_HWNDNEXT).unwrap_or_default();
        }
    }
    None
}

/// The dragged window held over another window's tabs: which window, and how far it has shrunk to its tab (0 whole, 1 the tab alone).
struct MergeHover {
    dragged: isize,
    /// The window whose tabs show the held tab (the hold was long enough: see `wait`).
    target: Option<isize>,
    /// The window the pointer is over the tabs of, where it settled there and since when: the merge shows only once it has stayed
    /// within [`MERGE_STILL_PX`] for [`MERGE_WAIT`], so a window dragged across another one on its way is left alone.
    wait: Option<(isize, (i32, i32), std::time::Instant)>,
}

/// How long, and within how many logical px, a dragged window stays over another's tabs before it is taken as meant for them.
const MERGE_WAIT: std::time::Duration = std::time::Duration::from_millis(350);
const MERGE_STILL_PX: f32 = 60.0;

thread_local! {
    static MERGE_HOVER: std::cell::RefCell<Option<MergeHover>> = const { std::cell::RefCell::new(None) };
}

/// Where the first tab of a window starts (logical px from the window's left edge): after the menu button.
const FIRST_TAB_X: f32 = TITLEBAR_LEAD + 4.0;

/// The dragged window is hidden (cloaked: its backdrop and shadow go with it, which a region left standing as a dark sheet) while
/// its tab is shown in the strip it is held over, and shown again when it leaves.
fn cloak_window(hwnd: isize, on: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    let v: i32 = i32::from(on);
    unsafe {
        let _ = DwmSetWindowAttribute(HWND(hwnd as *mut _), DWMWA_CLOAK, &v as *const _ as _, 4);
    }
}

/// Stephen's patch: called while a window is dragged by its tab (a torn-off tab's new window, or a window of one tab), the pointer
/// at `pt`: over another main window's tab strip it shrinks to its tab, and that window's tabs make room where the tab would go.
pub(crate) fn merge_hover_tick(dragged: isize, pt: (i32, i32), cx: &mut App) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let wins = merge_windows(cx);
    let Some(src) = wins.iter().position(|w| w.hwnd == dragged) else { return };
    let over = merge_target(&wins, dragged, pt);
    let (before, wait) = MERGE_HOVER.with(|m| m.borrow().as_ref().filter(|m| m.dragged == dragged).map(|m| (m.target, m.wait)).unwrap_or((None, None)));
    let over_hwnd = over.map(|ix| wins[ix].hwnd);
    // shown already: it stays while the pointer is over those tabs, wherever in them. Otherwise the pointer has to rest there first.
    let mut wait = wait;
    let target = if over_hwnd.is_some() && over_hwnd == before {
        over
    } else {
        match (over, wait) {
            (Some(ix), Some((h, anchor, since))) if h == wins[ix].hwnd => {
                let (dx, dy) = ((pt.0 - anchor.0) as f32, (pt.1 - anchor.1) as f32);
                if (dx * dx + dy * dy).sqrt() > MERGE_STILL_PX * wins[ix].scale {
                    wait = Some((h, pt, std::time::Instant::now()));
                    None
                } else if since.elapsed() >= MERGE_WAIT {
                    Some(ix)
                } else {
                    None
                }
            }
            (Some(ix), _) => {
                wait = Some((wins[ix].hwnd, pt, std::time::Instant::now()));
                None
            }
            (None, _) => {
                wait = None;
                None
            }
        }
    };
    let now_target = target.map(|ix| wins[ix].hwnd);
    // the window left behind closes its gap
    if before != now_target
        && let Some(old) = before.and_then(|h| wins.iter().find(|w| w.hwnd == h))
    {
        let ws = old.ws.clone();
        let _ = old.handle.update(cx, |_, window, cx| ws.update(cx, |ws, cx| ws.set_merge_hover(None, window, cx)));
    }
    let mut r = RECT::default();
    let have_rect = unsafe { GetWindowRect(HWND(dragged as *mut _), &mut r).is_ok() };
    if let Some(ix) = target
        && have_rect
    {
        // where the dragged tab's left edge is in the target window (its logical px)
        let mut tr = RECT::default();
        if unsafe { GetWindowRect(HWND(wins[ix].hwnd as *mut _), &mut tr).is_ok() } {
            let tab_left = (r.left as f32 + FIRST_TAB_X * wins[src].scale - tr.left as f32) / wins[ix].scale;
            let held: Option<Location> = wins[src].ws.read(cx).tabs.first().map(|t| t.left.read(cx).location().clone());
            if let Some(held) = held {
                let ws = wins[ix].ws.clone();
                let _ = wins[ix].handle.update(cx, |_, window, cx| ws.update(cx, |ws, cx| ws.set_merge_hover(Some((tab_left, held)), window, cx)));
            }
        }
    }
    // over a strip the dragged window is its tab alone, standing in that window's strip (`MergePreview`); away from it, it is
    // itself again
    if before.is_some() != now_target.is_some() {
        cloak_window(dragged, now_target.is_some());
    }
    MERGE_HOVER.with(|m| *m.borrow_mut() = Some(MergeHover { dragged, target: now_target, wait }));
}

/// Stephen's patch: a window that was dragged by its tab (a torn-off tab's new window, or a window of one tab) was let go at `pt`
/// (the screen's pixels): over the tab strip of another main window, its tab joins that window, where the gap was, and it closes.
pub(crate) fn merge_dragged_window(dragged: isize, pt: (i32, i32), cx: &mut App) {
    // (only into the window that was showing the tab: let go before the hold was long enough, the window just stays where it is)
    let shown = MERGE_HOVER.with(|m| m.borrow_mut().take()).filter(|m| m.dragged == dragged).and_then(|m| m.target);
    let wins = merge_windows(cx);
    let target = merge_target(&wins, dragged, pt).filter(|ix| shown == Some(wins[*ix].hwnd));
    let src = wins.iter().position(|w| w.hwnd == dragged);
    // (every other window gives back what it showed; the target keeps its preview as the tab)
    let mut kept = false;
    for (i, w) in wins.iter().enumerate() {
        let ws = w.ws.clone();
        let commit = src.is_some() && Some(i) == target;
        let got = w.handle.update(cx, |_, window, cx| ws.update(cx, |ws, cx| ws.take_merge_hover(commit, window, cx))).unwrap_or(false);
        kept |= commit && got;
    }
    let (Some(src), Some(target)) = (src, target) else {
        // not over a strip: the window is whole again
        cloak_window(dragged, false);
        return;
    };
    // every tab of the dragged window goes over (it has one, unless tabs were opened in it meanwhile); the first is there
    // already when its preview was kept
    let locs: Vec<Location> = wins[src].ws.read(cx).tabs.iter().skip(usize::from(kept)).map(|t| t.left.read(cx).location().clone()).collect();
    let dst_ws = wins[target].ws.clone();
    let ok = wins[target]
        .handle
        .update(cx, |_, window, cx| {
            dst_ws.update(cx, |ws, cx| {
                for loc in locs {
                    ws.open_tab(loc, window, cx);
                    ws.tab_anim = None;
                }
            });
            window.activate_window();
        })
        .is_ok();
    if ok {
        let _ = wins[src].handle.update(cx, |_, window, _| window.remove_window());
    } else {
        cloak_window(dragged, false);
    }
}

/// A window that is no surface of a program one could drop on: a tool window or a layered click-through one.
fn is_layered_or_tool(h: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT};
    let ex = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
    ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0) != 0
}

/// Stephen's patch: another window's tab held over this window's tabs, shown as it will be: a tab of its own in the strip with its
/// page in the window, the selected one, under the pointer.
struct MergePreview {
    /// The held tab here.
    view: Entity<FolderView>,
    /// Added for the preview (false: the page is one a window has once, Settings, and the tab was here already).
    added: bool,
    /// The tab that was selected before.
    before: Entity<FolderView>,
    /// The held tab's left edge in the strip (logical px).
    left: f32,
}

/// Payload while a tab is dragged (reordering).
#[derive(Clone)]
struct TabDrag {
    ix: usize,
    title: SharedString,
}

impl Render for TabDrag {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        // (Stephen's patch: the tab itself slides with the pointer in the strip; no box beside the pointer)
        if TAB_LIVE.load(std::sync::atomic::Ordering::Relaxed) {
            return div();
        }
        div()
            .px_3()
            .py_1p5()
            .rounded(theme::RADIUS)
            .bg(p.tab_active)
            .border_1()
            .border_color(p.accent)
            .text_sm()
            .text_color(p.text)
            .shadow_md()
            .child(self.title.clone())
    }
}
#[derive(Clone)]
/// Window placement to go back to when leaving the compact overlay.
struct CompactRestore {
    rect: [i32; 4],
    maximized: bool,
    topmost: bool,
}

/// Compact overlay size and minimum (logical px).
const COMPACT_W: f32 = 420.;
const COMPACT_H: f32 = 560.;
const COMPACT_MIN: (u16, u16) = (340, 300);

/// A tab holds one folder view, or two side by side (dual pane).
#[derive(Clone)]
struct Tab {
    left: Entity<FolderView>,
    right: Option<Entity<FolderView>>,
    right_active: bool,
}

impl Tab {
    /// The pane that has focus (toolbar, sidebar and status bar act on it).
    fn view(&self) -> &Entity<FolderView> {
        match (&self.right, self.right_active) {
            (Some(r), true) => r,
            _ => &self.left,
        }
    }
}

/// Stephen's patch: what File Explorer is asked to show for a tab at `location`.
fn explorer_target(location: &Location) -> PathBuf {
    match location {
        Location::Path(p) | Location::DiskUsage(p) => p.clone(),
        Location::Search { root, .. } if !root.as_os_str().is_empty() => root.clone(),
        Location::Library { file, .. } => file.clone(),
        Location::Shell { parsing, .. } => PathBuf::from(parsing),
        Location::RecycleBin => PathBuf::from("shell:RecycleBinFolder"),
        Location::Home => PathBuf::from("shell:::{f874310e-b6b7-47dc-bc84-b9e6b38f5903}"),
        _ => PathBuf::from("shell:MyComputerFolder"),
    }
}

/// How long the border of an Open / Save dialog pulses when its app is clicked.
const DIALOG_PULSE: std::time::Duration = std::time::Duration::from_millis(700);

pub struct Workspace {
    tabs: Vec<Tab>,
    /// Compact overlay (small, always-on-top window): the placement to restore on exit.
    compact: Option<CompactRestore>,
    active: usize,
    closed: Vec<Location>,
    places: Entity<Places>,
    images: Entity<ImageCache>,
    ops: Entity<crate::status_center::Ops>,
    preview: Entity<Preview>,
    preview_open: bool,
    /// Space: big preview of the focused item over the file list.
    quick_look: Option<Entity<Preview>>,
    shelf: Entity<crate::shelf_view::ShelfView>,
    shelf_open: bool,
    address: Entity<InputState>,
    editing_address: bool,
    /// The Omnibar is in search mode (Ctrl+F / its search button) instead of showing the path.
    search_mode: bool,
    /// Stephen's patch: the search box's search that waits for the typing to pause, and the folder its placeholder names.
    search_soon: Option<Task<()>>,
    search_named: Option<String>,
    /// Stephen's patch: the search box looks through the whole drive of the open folder (the PC button), and the folder it was in.
    search_drive: bool,
    search_origin: Option<PathBuf>,
    /// Stephen's patch: the icon this window was given (`app_icon::effective`), once given.
    icon_applied: Option<Option<String>>,
    /// Stephen's patch: this window was made for Win+E: its address bar is edited at its first frame.
    edit_address_pending: bool,
    /// (dark, system appearance) last pushed to the window frame (see render).
    frame_dark: Option<(bool, WindowAppearance)>,
    /// Background material last applied to the window.
    applied_backdrop: Option<crate::settings::BackdropPref>,
    /// The backdrop setting last seen: a change of it lets Glass try again after a failure.
    backdrop_pref_seen: Option<crate::settings::BackdropPref>,
    /// This window's Glass: the HWND the engine was given (0: none), the tint it was given, and whether it failed (the window is on Mica).
    glass_hwnd: isize,
    glass_dark: Option<bool>,
    glass_failed: bool,
    /// The engine has drawn this window's glass and the window is see-through now. Until then it keeps its Mica: a transparent window
    /// with nothing behind it shows the desktop through the palette's translucent layers.
    glass_shown: bool,
    /// How the engine last said it keeps the windows out of the capture: the settings page's note depends on it, and the engine can
    /// change it later (a session that fails makes it fall back).
    glass_capture: rf_win::glass::CaptureMode,
    /// Counts the attach attempts; a watcher of an older attempt stops.
    glass_gen: u32,
    /// Set by `render` around the call that builds the sidebar: the selected row of that sidebar is a glass lens (the engine draws the
    /// pill behind the scene) instead of the Fluent fill. False for the rail and for the rail's peek over the content, which is opaque.
    sidebar_lens: bool,
    /// The selected row of this frame's sidebar has claimed the lens (only the first of several selected rows does). A frame that ends
    /// without a claim takes the lens out.
    sidebar_lens_claimed: std::cell::Cell<bool>,
    /// Set by `render` around the call that builds the tab strip: the selected tab is a glass lens (the engine draws it behind the
    /// scene) instead of the Fluent fill.
    tab_lens: bool,
    /// This frame's strip gave the selected tab its lens / the "+" button its lens. A frame that ends without a claim takes the lens out.
    tab_lens_claimed: bool,
    plus_lens_claimed: bool,
    /// Address-bar folder completions for the typed text, and the highlighted one.
    addr_suggest: Vec<PathBuf>,
    addr_sel: Option<usize>,
    _addr_task: Option<Task<()>>,
    search: Entity<InputState>,
    /// Files' "Filter by" strip under the command bar (name filter for this folder).
    filter_bar: bool,
    filter_input: Entity<InputState>,
    sidebar_open: bool,
    sidebar_w: f32,
    sidebar_width_explorer_mode: bool,
    /// Icons only (RAIL_W wide); file dialogs start this way.
    sidebar_rail: bool,
    /// The full sidebar shown over the content while the pointer is on the rail (or on it).
    rail_peek: [bool; 2],
    /// The colour the window shows behind the rail (Mica's wallpaper tint), read off the screen
    /// when the full sidebar opens over the content: painted with it, the sidebar looks like the
    /// docked one instead of a neutral grey slab over a tinted window.
    rail_peek_bg: Option<Hsla>,
    /// The full sidebar is out over the content (the state the last frame drew), it is on its way back in, and a number that
    /// changes with every turn (the motions are keyed by it, and a way back in that was overtaken by a new opening ends nothing).
    rail_peek_open: bool,
    rail_peek_closing: bool,
    rail_peek_serial: u64,
    preview_w: f32,
    /// The preview pane at the bottom: its height, the measured row and the debounced write (idle while the pane is at the right).
    preview_dock: preview_dock::Dock,
    /// Debounced settings write after a pane resize.
    _width_save: Option<Task<()>>,
    /// The saved session this window holds (opened from it, or saved under it): its name stands at the far left of the tabs, so the
    /// workspace is known at a glance (a Reddit suggestion, 2026-11-18). Shown only while a session of that name is saved.
    session_name: Option<String>,
    palette: Option<Entity<crate::command_palette::CommandPalette>>,
    bulk: Option<Entity<crate::bulk_rename::BulkRename>>,
    /// Last window title / session snapshot we pushed (avoid redundant work every frame).
    last_title: String,
    /// Tab strip scrolling (many tabs): keeps the active tab in view.
    tab_scroll: ScrollHandle,
    sidebar_scroll_hovered: bool,
    /// A file drag rests near the top (-1) or the bottom (1) edge of the sidebar's list, which then scrolls by itself (issue 301).
    sidebar_edge: i8,
    _sidebar_edge_task: Option<Task<()>>,
    tab_scrolled_to: Option<usize>,
    /// Tab being opened with an animation: (its view, a serial so each opening animates anew).
    tab_anim: Option<(Entity<FolderView>, u64)>,
    tab_anim_serial: u64,
    /// Stephen's patch: how far the preview pane at the side is out (0: away, 1: all of it): it slides (`crate::motion`) instead of
    /// popping in with the file list jumping to its new width. `None` before the first frame, which shows it as it is.
    pane_slide: Option<crate::motion::Tween>,
    /// Stephen's patch: the selected tab's fill is one shape that glides from tab to tab (`crate::motion::Tween`), and the tab it
    /// was on at the last frame (it glides when another tab is chosen, and only then: a window that is resized moves it at once).
    tab_pill: Option<crate::motion::Tween>,
    tab_pill_ix: Option<usize>,
    /// Stephen's patch: a tab being dragged in the strip: where the pointer is (logical px into the strip's content), the other tabs'
    /// slides out of its way, the task that looks for the button's release outside the window, and the one that draws the slides.
    tab_drag_x: Option<f32>,
    tab_shift: Vec<crate::motion::Tween>,
    tab_drag_watch: Option<Task<()>>,
    tab_shift_ticker: Option<Task<()>>,
    /// Draws the window while its tab strip fades.
    strip_fade_ticker: Option<Task<()>>,
    /// Stephen's patch: an Open / Save dialog whose app was clicked while it is open: when, so that its border pulses; and the task
    /// that draws the pulse.
    dialog_pulse: Option<std::time::Instant>,
    pulse_ticker: Option<Task<()>>,
    /// Stephen's patch: another window, dragged by its tab, is held over this window's tabs: the place its tab would take (the tabs
    /// from there on stand one place to the right); and that there was one (the tabs slide back when it leaves).
    tab_merge: Option<MergePreview>,
    tab_merge_settle: bool,
    /// Stephen's patch: the task that draws the window again while a sidebar heading's chevron turns (`crate::motion::drive`).
    section_ticker: Option<Task<()>>,
    /// Stephen's patch: a tab that has just closed: where it stood, how wide it was, its number and when. The tabs after it glide
    /// into its place (`crate::motion`) instead of jumping there.
    tab_closing: Option<(usize, f32, u64, std::time::Instant)>,
    /// The tabs' width at the last frame (what a closing tab's place starts from).
    tab_w_last: f32,
    /// Files dragged over an inactive tab: (tab, serial). Held still there, the tab opens.
    drag_hover_tab: Option<(usize, u64)>,
    /// Files are being dragged over the window: the sidebar shows its "drop here to pin" row.
    sidebar_ext_drag: bool,
    /// The sidebar's folder tree (empty unless the setting is on).
    side_tree: sidebar_tree::Holder,
    /// This window answers another app's Open/Save dialog (see `picker`).
    picker: Option<std::rc::Rc<crate::picker::PickSession>>,
    /// Counts the dialog's size changes: only the last one is kept (`set_picker`).
    picker_size_gen: u64,
    /// Window width from the last frame (breadcrumb collapsing).
    viewport_w: f32,
    /// The address box's width for the path as last laid out (logical px; 0 before the first layout): what the breadcrumb folds its
    /// leading folders to fit (issue 164: a guess from the window's width folded them with room to spare).
    crumb_room: std::rc::Rc<std::cell::Cell<f32>>,
    /// HyperDownload is installed: the sidebar has its row (looked at on start and when the Add-ons page changes something).
    hd_installed: bool,
    /// `addons::CHANGES` when `hd_installed` was looked at.
    hd_seen: u64,
    last_session: Vec<String>,
    _bulk_sub: Option<Subscription>,
    _palette_sub: Option<Subscription>,
    _subs: Vec<Subscription>,
}

/// Every open main window's workspace, so app-level events (a second launch) can reach one.
#[derive(Default)]
pub struct OpenWorkspaces(Vec<(AnyWindowHandle, WeakEntity<Workspace>)>);
impl Global for OpenWorkspaces {}

#[derive(Clone)]
struct MainPlacement {
    bounds: [f32; 5],
    display: Option<(String, [f32; 2])>,
}

impl MainPlacement {
    fn capture(window: &Window, cx: &App) -> Option<Self> {
        let (b, max) = match window.window_bounds() {
            WindowBounds::Windowed(b) => (b, 0.),
            WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => (b, 1.),
        };
        if b.size.width < px(500.) || b.size.height < px(350.) {
            return None;
        }
        let bounds = [f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height), max];
        let current_display = window.display(cx);
        let display = Workspace::hwnd(window)
            .and_then(rf_win::dock::monitors::monitor_of_window)
            .and_then(|h| {
                let on_monitor = |id| u64::from(id) == h as u64;
                current_display.as_ref().filter(|d| on_monitor(d.id())).cloned()
                    .or_else(|| cx.displays().into_iter().find(|d| on_monitor(d.id())))
            })
            .or(current_display)
            .and_then(|d| {
                let offset = b.origin - d.bounds().origin;
                Some((d.uuid().ok()?.to_string(), [f32::from(offset.x), f32::from(offset.y)]))
            });
        Some(Self { bounds, display })
    }

    fn apply(self, settings: &mut crate::settings::Settings) {
        settings.window = Some(self.bounds);
        settings.window_display = self.display;
    }
}

#[derive(Default)]
struct MainPlacements(std::collections::HashMap<WindowId, MainPlacement>);
impl Global for MainPlacements {}

fn remember_placement(window: &Window, cx: &mut App) {
    if let Some(placement) = MainPlacement::capture(window, cx) {
        cx.default_global::<MainPlacements>().0.insert(window.window_handle().window_id(), placement);
    }
}

pub(crate) fn save_closed_placement(id: WindowId, cx: &mut App) {
    if let Some(placement) = cx.default_global::<MainPlacements>().0.remove(&id) {
        cx.update_global::<crate::settings::Settings, _>(|s, _| placement.apply(s));
        cx.global::<crate::settings::Settings>().save();
    }
}

/// A second launch forwarded its argument: open it as a tab in the most recent live window
/// and bring that window up; with no window left, open a new one.
/// Taskbar jump list: "New window" / "New tab" and the pinned folders. Rewritten only when the
/// pins or the language change; test runs (several instances) leave the user's list alone.
fn update_jump_list(places: &crate::places::Places) {
    static LAST: std::sync::Mutex<Option<(Vec<(String, PathBuf)>, Vec<(String, PathBuf)>, [&'static str; 4])>> = std::sync::Mutex::new(None);
    if !places.loaded || !places.extras_loaded || std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_some() || std::env::var_os("RUSTYFILES_INSTANCE").is_some() {
        return;
    }
    // in the UI language, as the sidebar shows them (a default pin's title is its Turkish name)
    let pins: Vec<(String, PathBuf)> = places.pinned.iter().map(|p| (crate::i18n::td(&p.title), p.path.clone())).collect();
    // the folders used last (Windows' recent items), without the pinned ones
    let recent: Vec<(String, PathBuf)> = places
        .recent
        .iter()
        .filter(|r| r.is_dir && !pins.iter().any(|(_, p)| *p == r.target))
        .take(6)
        .map(|r| (rf_win::localized::label_if_known(&r.target).map_or_else(|| r.name.clone(), |l| l.to_string()), r.target.clone()))
        .collect();
    let labels = [t!("Yeni pencere"), t!("Yeni sekme"), t!("Sabitlenenler"), t!("Son klasörler")];
    {
        let mut last = LAST.lock().unwrap();
        if last.as_ref() == Some(&(pins.clone(), recent.clone(), labels)) {
            return;
        }
        *last = Some((pins.clone(), recent.clone(), labels));
    }
    let Ok(exe) = std::env::current_exe() else { return };
    // A run of changes is ONE write: of the last of them, a moment after it (`TURN` says which change is the last). WHY: the recent
    // folders can change several times within a second (nine times in five seconds in a user's log), every change started a write
    // on a thread of its own, and the writes collided ("unable to remove the file to be replaced", see `rf_win::jumplist::set`).
    use std::sync::atomic::Ordering::Relaxed;
    static TURN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let turn = TURN.fetch_add(1, Relaxed) + 1;
    std::thread::spawn(move || {
        std::thread::sleep(JUMP_LIST_SETTLE);
        if TURN.load(Relaxed) != turn {
            return;
        }
        let tasks = [(labels[0], rf_win::jumplist::NEW_WINDOW_ARG), (labels[1], "")];
        let cats = [(labels[2].to_string(), pins), (labels[3].to_string(), recent)];
        if let Err(e) = rf_win::jumplist::set(&exe, &tasks, &cats) {
            // (not written: the next look at the places writes it, even when nothing has changed by then)
            if TURN.load(Relaxed) == turn {
                *LAST.lock().unwrap() = None;
            }
            // one warning in a run of the app: where the list cannot be written at all (a policy), every try would add a line
            if WARNED.swap(true, Relaxed) {
                log::debug!("jump list: {e:#}");
            } else {
                log::warn!("jump list: {e:#}");
            }
        }
    });
}

/// How long the jump list waits after a change of its content before it is written (see `update_jump_list`).
const JUMP_LIST_SETTLE: std::time::Duration = std::time::Duration::from_millis(400);

/// Settings, asked for from outside a window (DirectLook's tray icon, the tray menu, a start with `--settings=<page>`): the window
/// that has Settings open comes forward, on that tab; a new window is opened only when none has. WHY (issue 33: "... opens the
/// Settings window multiple times (up to 5)"): every such request opened another window, so the five messages a tray sends for a
/// double click made five windows. 0.8.2 made those five one request; with this a second request is harmless whoever sends it.
/// Says whether the request is taken care of (see `route_ipc_shown`).
pub fn show_settings(cx: &mut App) -> bool {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (handle, ws) in list.into_iter().rev() {
        let Some(ws) = ws.upgrade() else { continue };
        let tab = {
            let w = ws.read(cx);
            // (an Open/Save picker is another app's dialog, as in `route_ipc_shown`)
            if w.picker.is_some() { None } else { w.tabs.iter().position(|t| matches!(t.view().read(cx).location(), Location::Settings)) }
        };
        let Some(tab) = tab else { continue };
        let shown = handle
            .update(cx, |_, window, cx| {
                ws.update(cx, |w, cx| w.activate(tab, window, cx));
                window.activate_window();
            })
            .is_ok();
        if shown {
            return true;
        }
    }
    crate::open_main_window_made(Some(Location::Settings), None, None, cx)
}

/// Whether `path` lives on drive `letter` (`E:\…`, `\\?\E:\…`).
pub fn on_drive(path: &std::path::Path, letter: char) -> bool {
    let s = path.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let mut c = s.chars();
    matches!((c.next(), c.next()), (Some(l), Some(':')) if l.eq_ignore_ascii_case(&letter))
}

/// Windows asks to eject `letter` ("Safely remove", eject from our sidebar or Explorer): every
/// window lets go of it — panes on that drive go Home (their folder watchers, size walks and
/// listings stop), its previews close, queued thumbnails are dropped.
pub fn release_drive(letter: char, cx: &mut App) {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (handle, ws) in list {
        let Some(ws) = ws.upgrade() else { continue };
        let _ = handle.update(cx, |_, _, cx| ws.update(cx, |w, cx| w.release_drive(letter, cx)));
    }
}

/// Whether any app window (not a menu / flyout popup) is still open.
/// The open main windows (not Settings, DirectLook or popups).
pub fn main_windows(cx: &App) -> Vec<AnyWindowHandle> {
    let open = cx.windows();
    cx.try_global::<OpenWorkspaces>()
        .map(|g| open.into_iter().filter(|w| g.0.iter().any(|(h, ws)| ws.upgrade().is_some() && w.window_id() == h.window_id())).collect())
        .unwrap_or_default()
}

/// The folders open in the tabs of rustyfiles' windows (not an Open / Save dialog's), each once, in the order of the windows and their
/// tabs. Issue 226: the dialog offers them as tabs of its own, one click away.
#[allow(dead_code)] // (the Open / Save dialog took the other windows' folders as tabs; it has none now)
pub(crate) fn open_folders(cx: &App) -> Vec<PathBuf> {
    let open = cx.windows();
    let mut out: Vec<PathBuf> = Vec::new();
    let Some(all) = cx.try_global::<OpenWorkspaces>() else { return out };
    for (h, ws) in &all.0 {
        let Some(ws) = ws.upgrade() else { continue };
        if !open.iter().any(|w| w.window_id() == h.window_id()) {
            continue;
        }
        let ws = ws.read(cx);
        if ws.picker.is_some() {
            continue;
        }
        for t in &ws.tabs {
            for v in std::iter::once(&t.left).chain(t.right.as_ref()) {
                if let Some(p) = v.read(cx).location().path() {
                    let p = p.to_path_buf();
                    if !out.iter().any(|o| o.as_os_str().eq_ignore_ascii_case(p.as_os_str())) {
                        out.push(p);
                    }
                }
            }
        }
    }
    out
}

pub fn any_main_window(cx: &App) -> bool {
    let open = cx.windows();
    cx.try_global::<OpenWorkspaces>()
        .is_some_and(|g| g.0.iter().any(|(h, ws)| ws.upgrade().is_some() && open.iter().any(|w| w.window_id() == h.window_id())))
}

/// A second launch's message that asks for a file to be shown selected in its folder
/// (`rustyfiles /select,<file>`, like Explorer).
pub const SELECT_PREFIX: &str = "\u{1}select:";

/// A file to select in the window that just opened its folder ("Show in folder" from another app,
/// see rf_win::shell_window): selected in place, or its folder opened when no window shows it.
pub const SELECT_HERE_PREFIX: &str = "\u{1}select-here:";

/// A second launch on a shell folder (a phone, Network…) reaches the running window as this
/// prefix plus the folder's parsing name (and, in a saved session, a tab and its name).
pub const SHELL_PREFIX: &str = "rustyfiles-shell:";

/// How a tab is kept in the saved session: a folder's path, a search's folder, the Recycle Bin
/// and shell folders (a phone…) by name; other places come back as Home ("").
fn session_text(loc: &Location) -> String {
    match loc {
        Location::Path(p) => rf_core::history::redact_credentials(&p.to_string_lossy()),
        Location::Search { root, .. } => root.to_string_lossy().into_owned(),
        Location::RecycleBin => "shell:RecycleBinFolder".into(),
        Location::Downloads => "rustyfiles:downloads".into(),
        Location::Shell { parsing, name } => format!("{SHELL_PREFIX}{parsing}\t{name}"),
        _ => String::new(),
    }
}

/// What the session keeps of the tabs: the left pane of each, and for the tabs that are split the right pane with whether it had
/// the focus. `tabs` is each tab's left place and, when it is split, its right place and that flag.
fn session_record(tabs: &[(Location, Option<(Location, bool)>)]) -> (Vec<String>, Vec<crate::settings::SessionPane>) {
    let left = tabs.iter().map(|(l, _)| session_text(l)).collect();
    let panes = tabs
        .iter()
        .enumerate()
        .filter_map(|(tab, (_, right))| right.as_ref().map(|(loc, active)| crate::settings::SessionPane { tab, location: session_text(loc), active: *active }))
        .collect();
    (left, panes)
}

/// Where a place written by [`session_text`] leads back to.
fn session_place(text: &str) -> Location {
    if text.is_empty() { Location::Home } else { parse_launch(text).0 }
}

/// The second panes to open again when `tabs` tabs came back: for each tab that exists the first pane the record names for it (a
/// record from a session with more tabs, or one edited by hand, must not open a pane for a tab that is not there or two for one).
fn panes_to_restore(panes: &[crate::settings::SessionPane], tabs: usize) -> Vec<(usize, Location, bool)> {
    let mut seen = std::collections::BTreeSet::new();
    panes.iter().filter(|p| p.tab < tabs && seen.insert(p.tab)).map(|p| (p.tab, session_place(&p.location), p.active)).collect()
}

/// What tells that the session has to be written again: the places of all panes (not which pane has the focus: a click from one
/// pane to the other is not worth a write of the settings file; the focus is written when the places change and at exit).
fn session_key(left: &[String], panes: &[crate::settings::SessionPane]) -> Vec<String> {
    left.iter().cloned().chain(panes.iter().map(|p| format!("\u{1}{}\u{1}{}", p.tab, p.location))).collect()
}

/// What a launch message opens: a folder (or Home), and maybe a name to select there.
pub fn parse_launch(msg: &str) -> (Location, Option<String>) {
    let m = msg.trim();
    if let Some(rest) = m.strip_prefix(SHELL_PREFIX) {
        let (parsing, name) = rest.split_once('\t').unwrap_or((rest, ""));
        return (Location::Shell { parsing: parsing.to_string(), name: name.to_string() }, None);
    }
    if let Some(loc) = Location::from_shell_name(m) {
        return (loc, None);
    }
    if let Some(file) = m.strip_prefix(SELECT_PREFIX) {
        let p = PathBuf::from(file);
        if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
            return (Location::Path(dir.to_path_buf()), Some(name.to_string_lossy().into_owned()));
        }
    }
    if m.is_empty() { (Location::Home, None) } else { (Location::Path(PathBuf::from(m)), None) }
}

/// DirectLook asked for the next or the previous item (an arrow key in its window): the list of the newest window moves its
/// selection by one and DirectLook is sent the item now selected. Only while DirectLook was opened from our list.
fn step_quick_look(forward: bool, cx: &mut App) {
    if !crate::folder_view::QUICK_LOOK_OPEN.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (handle, ws) in list.into_iter().rev() {
        let Some(ws) = ws.upgrade() else { continue };
        if ws.read(cx).picker.is_some() {
            continue;
        }
        let done = handle
            .update(cx, |_, _, cx| {
                let view = ws.read(cx).active_tab().clone();
                view.update(cx, |v, cx| v.step_selection(forward, cx));
                view.read(cx).preview_target()
            })
            .ok();
        if let Some(target) = done {
            if let Some((path, e)) = target {
                *LOOK_FOLLOWED.lock().unwrap() = Some(path.clone());
                crate::archive_view::look_send(path, e.size, true);
            }
            return;
        }
    }
}

/// Writes every open main window's session and placement into the settings, as closing a window does (a restart quits without
/// closing them, and the new process opened at the place the window had at its LAST close: seen in a test copy).
pub fn save_all_sessions(cx: &mut App) {
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (handle, ws) in list {
        let Some(ws) = ws.upgrade() else { continue };
        if ws.read(cx).picker.is_some() {
            continue;
        }
        let _ = handle.update(cx, |_, window, cx| {
            ws.update(cx, |w, cx| w.save_session(window, cx));
        });
    }
}

/// A saved session waiting for the window that opens it (`open_named_session` -> `Workspace::new`).
static PENDING_NAMED: std::sync::Mutex<Option<crate::settings::NamedSession>> = std::sync::Mutex::new(None);

/// Opens the session saved as `name` in a new window.
pub fn open_named_session(name: &str, cx: &mut App) {
    let Some(session) = cx.global::<crate::settings::Settings>().saved_sessions.iter().find(|s| s.name == name).cloned() else { return };
    *PENDING_NAMED.lock().unwrap() = Some(session);
    crate::open_main_window(None, None, None, cx);
    // (a window that could not open leaves nothing waiting for the next one)
    PENDING_NAMED.lock().unwrap().take();
}

/// The saved sessions after saving `session`: one of the same name is replaced where it stood, a new name goes at the end.
fn remember_named(list: &mut Vec<crate::settings::NamedSession>, session: crate::settings::NamedSession) {
    match list.iter_mut().find(|s| s.name.eq_ignore_ascii_case(&session.name)) {
        Some(old) => *old = session,
        None => list.push(session),
    }
}

/// Selects `file` in the newest window whose current tab shows its folder (and brings that window
/// forward); false when none does.
fn select_in_open_folder(file: &std::path::Path, cx: &mut App) -> bool {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else { return false };
    let key = |p: &std::path::Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    let want = key(dir);
    let name = name.to_string_lossy().into_owned();
    let list = cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default();
    for (handle, ws) in list.into_iter().rev() {
        let Some(ws) = ws.upgrade() else { continue };
        let view = ws.read(cx).active_view();
        let here = matches!(view.read(cx).location(), Location::Path(p) if key(p) == want);
        if !here {
            continue;
        }
        let name = name.clone();
        if handle
            .update(cx, |_, window, cx| {
                view.update(cx, |v, cx| v.select_now(name, cx));
                window.activate_window();
            })
            .is_ok()
        {
            return true;
        }
    }
    false
}

/// The `/select,` file of the first launch, picked up by the first window.
pub static START_SELECT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// DirectLook'a en son gönderilen dosya (seçim değişince yalnız yenisi gider).
static LOOK_FOLLOWED: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Whether any non-picker main browser window is currently open.
fn has_browser_window(cx: &App) -> bool {
    let open = cx.windows();
    cx.try_global::<OpenWorkspaces>().is_some_and(|g| {
        g.0.iter().any(|(h, ws)| {
            ws.upgrade().is_some_and(|w| w.read(cx).picker.is_none())
                && open.iter().any(|w| w.window_id() == h.window_id())
        })
    })
}

/// Start location for a new window opened from an IPC launch when no existing window took it:
/// `None` restores the session (or startup pages) when no browser window is open and no target
/// was given, so reopening the app from background mode behaves like a fresh start.
fn launch_window_start(msg: &str, has_browser_window: bool, loc: Location) -> Option<Location> {
    if msg.trim().is_empty() && !has_browser_window { None } else { Some(loc) }
}

pub fn route_ipc(msg: String, cx: &mut App) {
    route_ipc_shown(msg, cx);
}

/// [`route_ipc`], saying whether the request is taken care of: false only when it needed a window and none could be made. The
/// launch of a second process waits for this answer (see `rf_win::handover`) and shows the folder itself on false.
/// Stephen's patch: the next main window made starts with its address bar being edited (Win+E, as File Explorer's).
pub static EDIT_ADDRESS_ON_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn route_ipc_shown(msg: String, cx: &mut App) -> bool {
    // the dock's "Çıkış" (issue 410)
    if msg.trim() == crate::search_pipe::QUIT_MSG {
        cx.defer(crate::background::quit_all);
        return true;
    }
    // the dock's file search asks this app over the pipe (the dock does not hold the name index), and a window-less start greets it
    if crate::search_pipe::handle_private(&msg, cx.global::<crate::settings::Settings>().name_index) {
        return true;
    }
    if let Some(pipe) = msg.strip_prefix(crate::picker::PICK_PREFIX) {
        crate::picker::begin(pipe.to_string(), cx);
        return true;
    }
    match crate::look::ipc::ToApp::decode(&msg) {
        Some(crate::look::ipc::ToApp::LookClosed) => {
            crate::folder_view::QUICK_LOOK_OPEN.store(false, std::sync::atomic::Ordering::Relaxed);
            *LOOK_FOLLOWED.lock().unwrap() = None;
            return true;
        }
        Some(crate::look::ipc::ToApp::Step(forward)) => {
            step_quick_look(forward, cx);
            return true;
        }
        Some(crate::look::ipc::ToApp::OpenSettings) => {
            crate::settings_view::open_page(crate::settings_view::Page::Look, cx);
            return show_settings(cx);
        }
        None => {}
    }
    if let Some(file) = msg.strip_prefix(SELECT_HERE_PREFIX) {
        if !select_in_open_folder(std::path::Path::new(file), cx) {
            return route_ipc_shown(format!("{SELECT_PREFIX}{file}"), cx);
        }
        return true;
    }
    if msg.trim() == rf_win::jumplist::NEW_WINDOW_ARG {
        return crate::open_main_window_made(Some(Location::Home), None, None, cx);
    }
    if msg.trim() == crate::downloads_view::LAUNCH_ARG {
        crate::downloads_view::open_window(cx);
        return true;
    }
    if msg.trim() == crate::quick_search::LAUNCH_ARG {
        crate::quick_search::toggle(cx);
        return true;
    }
    // a download the browser handed to HyperDownload: a card of the Status Center
    if let Some(gid) = msg.trim().strip_prefix(crate::hyperdownload::FOLLOW_PREFIX) {
        crate::hyperdownload::follow(gid.to_string(), cx);
        return true;
    }
    crate::shell::desktop::open::mark("main: the line to open a place arrived");
    // (Win+E's command: a new window at Home with its address bar ready)
    if msg.to_ascii_lowercase().contains("shell:mycomputerfolder") {
        EDIT_ADDRESS_ON_OPEN.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let (loc, select) = parse_launch(&msg);
    // (with "open folders from other programs in a new window" on, no window takes it as a tab: issue 77)
    let list = if cx.global::<crate::settings::Settings>().launch_in_new_window {
        Vec::new()
    } else {
        cx.try_global::<OpenWorkspaces>().map(|g| g.0.clone()).unwrap_or_default()
    };
    for (handle, ws) in list.into_iter().rev() {
        let Some(ws) = ws.upgrade() else { continue };
        // an Open/Save picker is another app's dialog: a launch never becomes one of its tabs
        // (with only a picker open, rustyfiles started from the Start menu opened in it)
        if ws.read(cx).picker.is_some() {
            continue;
        }
        let (target, sel) = (loc.clone(), select.clone());
        let ok = handle
            .update(cx, |_, window, cx| {
                ws.update(cx, |w, cx| w.open_tab_selecting(target, sel, window, cx));
                // In front, as Explorer's window comes: the request comes from another program (Win+E caught by the dock, the
                // desktop, a download manager), so this program is not the one in front and a plain request to come forward was
                // refused (issue 379). The switcher's way to the front tries harder and flashes the button at worst.
                let hwnd = crate::look::window::hwnd_of(window);
                // (Stephen's patch: without a flashing button, `crate::bring_forward`)
                if hwnd == 0 {
                    window.activate_window();
                } else {
                    crate::bring_forward(hwnd, cx);
                }
            })
            .is_ok();
        if ok {
            crate::shell::desktop::open::mark("main: the place is open in a new tab and the window asked to come forward");
            return true;
        }
    }
    *START_SELECT.lock().unwrap() = select;
    let start = launch_window_start(&msg, has_browser_window(cx), loc);
    // (a new window comes to the front the same way: issue 379)
    let made = crate::open_main_window_in_front(start, cx).is_some();
    crate::shell::desktop::open::mark("main: a new window was made for the place");
    made
}

/// Puts a search at the front of the remembered ones (once, whatever its case; ten are kept).
fn remember_search(history: &mut Vec<String>, q: &str) {
    let q = q.trim();
    if q.is_empty() {
        return;
    }
    history.retain(|h| !h.eq_ignore_ascii_case(q) && rf_core::entry::fold_case(h) != rf_core::entry::fold_case(q));
    history.insert(0, q.to_string());
    history.truncate(10);
}

/// Where a new tab asked for by the user starts: Home, or the place of the tab in front when the setting says "the current
/// folder". Settings and the Recycle Bin are one tab per window, so "the same place again" would only go back to that tab and
/// no tab would open (issue 358): from them a new tab starts at Home.
fn new_tab_start(current_folder: bool, front: Option<Location>) -> Location {
    front.filter(|loc| current_folder && !matches!(loc, Location::Settings | Location::RecycleBin)).unwrap_or(Location::Home)
}

#[cfg(test)]
mod new_tab_tests {
    use super::new_tab_start;
    use rf_core::Location;
    use std::path::PathBuf;

    #[test]
    fn a_new_tab_starts_at_home_or_where_the_front_tab_is() {
        let folder = Location::Path(PathBuf::from(r"C:\Work"));
        assert_eq!(new_tab_start(false, Some(folder.clone())), Location::Home);
        assert_eq!(new_tab_start(true, Some(folder.clone())), folder);
        assert_eq!(new_tab_start(true, None), Location::Home);
    }

    #[test]
    fn a_new_tab_from_settings_or_the_recycle_bin_starts_at_home() {
        // (issue 358: these are one tab per window, so asking for the same place again opened nothing)
        assert_eq!(new_tab_start(true, Some(Location::Settings)), Location::Home);
        assert_eq!(new_tab_start(true, Some(Location::RecycleBin)), Location::Home);
    }
}

/// The folder a tab's terminal button would open, if the tab has one: a real disk folder,
/// not an archive, not FTP or a network share. Called for every tab on every frame, so it
/// looks at the path only and never asks the disk (a stat of a share that went away blocks
/// the UI thread for seconds); a folder merely named like an archive goes without the button.
pub(crate) fn tab_terminal_dir(loc: &Location) -> Option<PathBuf> {
    let Location::Path(p) = loc else { return None };
    (!rf_win::ftp::is_ftp(p) && rf_win::network::server_root(p).is_none() && !crate::nav_touch::may_hold_archive(p))
        .then(|| p.clone())
}

impl Workspace {
    pub fn new(
        start: Option<Location>,
        ipc: Option<futures::channel::mpsc::UnboundedReceiver<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // a press on a file leaves the window behind until it is not a drag, as in Explorer (issue 169)
        rf_win::press_activate::install(crate::look::window::hwnd_of(window));
        // the portable copy: a taskbar pin of this window starts its launcher, which updates keep (issue 184)
        rf_win::portable::mark_window(crate::look::window::hwnd_of(window), crate::installer::APP_ID);
        if let Some(mut rx) = ipc {
            cx.spawn_in(window, async move |this, cx| {
                use futures::StreamExt;
                while let Some(msg) = rx.next().await {
                    let (loc, select) = parse_launch(&msg);
                    let ok = this
                        .update_in(cx, |ws, window, cx| {
                            ws.open_tab_selecting(loc, select, window, cx);
                            window.activate_window();
                        })
                        .is_ok();
                    if !ok {
                        break;
                    }
                }
            })
            .detach();
        }
        let places = cx.new(Places::new);
        let images = cx.new(ImageCache::new);
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        let ops = cx.global::<crate::status_center::OpsGlobal>().0.clone();
        cx.observe(&ops, |_, _, cx| cx.notify()).detach();
        let preview = {
            let images = images.clone();
            cx.new(|cx| Preview::new(images, cx))
        };
        cx.observe(&places, |_, places, cx| {
            update_jump_list(places.read(cx));
            cx.notify()
        })
        .detach();
        let address = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Yol girin")));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Ada ya da *.pdf gibi bir kalıba göre arayın; Enter alt klasörlere de bakar")));
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Dosya adı")));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&address, window, |this, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => {
                let from_completion = this.addr_sel.and_then(|i| this.addr_suggest.get(i)).is_some();
                let text = match this.addr_sel.and_then(|i| this.addr_suggest.get(i)) {
                    Some(p) => p.to_string_lossy().into_owned(),
                    None => input.read(cx).value().to_string(),
                };
                this.clear_suggestions();
                this.editing_address = false;
                if text.trim().to_lowercase().starts_with("shell:") {
                    // resolve in the background (shell namespace), then navigate
                    let t = text.trim().to_string();
                    let work = cx.background_spawn(async move { rf_win::shell::resolve_shell_path(&t) });
                    cx.spawn_in(window, async move |this, cx| {
                        if let Some(p) = work.await {
                            let _ = this.update_in(cx, |ws, window, cx| ws.navigate(Location::Path(p), window, cx));
                        }
                    })
                    .detach();
                    this.focus_active(window, cx);
                    cx.notify();
                    return;
                }
                // a place as always; with the setting on, text that names no place is tried as a program (address_cmd.rs)
                this.enter_address_text(text, from_completion, window, cx);
            }
            InputEvent::Blur => {
                this.editing_address = false;
                this.clear_suggestions();
                cx.notify();
            }
            InputEvent::Change => {
                // the highlight belongs to the previous text
                this.addr_sel = None;
                if this.editing_address {
                    let text = input.read(cx).value().to_string();
                    this.update_suggestions(text, cx);
                }
            }
            _ => {}
        }));
        subs.push(cx.subscribe_in(&filter_input, window, |this, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                let q = input.read(cx).value().to_string();
                if let Some(tab) = this.tabs.get(this.active).map(|t| t.view().clone()) {
                    tab.update(cx, |v, cx| v.set_query(q, cx));
                }
            }
            InputEvent::PressEnter { .. } => this.focus_active(window, cx),
            _ => {}
        }));
        subs.push(cx.subscribe_in(&search, window, |this, input, ev: &InputEvent, window, cx| {
            // (Stephen's patch: the Windows look's search box searches as it is typed in, in the folder alone or with its subfolders)
            if cx.global::<crate::settings::Settings>().windows_file_explorer_theme {
                match ev {
                    InputEvent::Change => {
                        let q = input.read(cx).value().to_string();
                        this.search_typed(q, cx);
                    }
                    InputEvent::PressEnter { .. } => {
                        let q = input.read(cx).value().trim().to_string();
                        if !q.is_empty() {
                            crate::settings::update(cx, |s| remember_search(&mut s.search_history, &q));
                        }
                        this.search_soon = None;
                        this.search_now(q, cx);
                        this.focus_active(window, cx);
                    }
                    InputEvent::Focus => {
                        this.search_mode = true;
                        cx.notify();
                    }
                    InputEvent::Blur => {
                        this.search_mode = false;
                        cx.notify();
                    }
                }
                return;
            }
            if let InputEvent::PressEnter { .. } = ev {
                // Enter: search this folder and all subfolders.
                let q = input.read(cx).value().trim().to_string();
                this.run_search(q, window, cx);
                return;
            }
            if let InputEvent::Change = ev {
                let q = input.read(cx).value().to_string();
                if let Some(tab) = this.tabs.get(this.active).map(|t| t.view().clone()) {
                    tab.update(cx, |v, cx| v.set_query(q, cx));
                }
            }
            // clicking elsewhere: the Omnibar shows the path again (the query stays as a chip)
            if let InputEvent::Blur = ev {
                if this.search_mode {
                    this.search_mode = false;
                    cx.notify();
                }
            }
        }));

        // Repaint the status-bar renderer badge when the hybrid renderer switches devices.
        cx.spawn(async move |this, cx| {
            let mut last = (gpui_windows::hybrid::switch_count(), gpui_windows::hybrid::mode());
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(800)).await;
                let now = (gpui_windows::hybrid::switch_count(), gpui_windows::hybrid::mode());
                if now != last {
                    last = now;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }
        })
        .detach();

        cx.observe_global::<crate::settings::Settings>(|this, cx| {
            // the language may have changed: the jump list follows
            update_jump_list(this.places.read(cx));
            // another window may have dragged the preview pane's height
            this.sync_preview_height(cx);
            let s = cx.global::<crate::settings::Settings>();
            // a file dialog keeps its own preview state (`picker_preview_open`)
            if this.picker.is_none() {
                this.preview_open = s.preview_open;
                this.sidebar_rail = s.sidebar_rail;
            }
            this.sidebar_open = s.sidebar_open;
            cx.notify();
        })
        .detach();
        cx.observe_global::<crate::tags::Tags>(|_, cx| cx.notify()).detach();
        // The system's light / dark switch reaches the window as an event only; nothing else redraws it. The palette and the glass's tint
        // (`set_dark`) are decided in `render`, so a window left alone would keep the old theme until the next click.
        cx.observe_window_appearance(window, |_: &mut Self, window, cx| {
            let dark = matches!(window.appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark);
            crate::settings::system_appearance_changed(dark);
            crate::icon_theme::clear_caches();
            crate::image_cache::clear_for_pack_change(cx);
            crate::settings::prewarm_icon_pack(cx);
            window.refresh();
            cx.notify();
        })
        .detach();
        cx.observe_window_activation(window, |_: &mut Self, window, cx| {
            // (a drag picture left on the screen after a drag goes when rustyfiles comes to the front: issue 80)
            if window.is_window_active() {
                rf_win::dnd::sweep_drag_images();
            }
            if crate::settings::windows_file_explorer_theme() {
                cx.notify();
            }
        })
        .detach();
        // Keep the latest placement while the HWND is alive. Closing the native frame can
        // destroy it before GPUI is able to update the workspace from its should-close callback.
        remember_placement(window, cx);
        cx.observe_window_bounds(window, |this: &mut Self, window, cx| {
            if this.picker.is_none() {
                remember_placement(window, cx);
            }
            this.preview.update(cx, |pv, _| pv.invalidate_host());
            cx.notify();
        })
        .detach();
        let ws = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            if let Some(ws) = ws.upgrade() {
                ws.update(cx, |w, cx| w.save_session(window, cx));
            }
            Self::release_preview_host(window);
            true
        });
        let prefs = cx.global::<crate::settings::Settings>().clone();
        {
            let entry = (window.window_handle(), cx.entity().downgrade());
            let list = &mut cx.default_global::<OpenWorkspaces>().0;
            list.retain(|(_, w)| w.upgrade().is_some());
            list.push(entry);
        }
        let shelf = cx.new(crate::shelf_view::ShelfView::new);
        let shelf_sub = cx.subscribe_in(&shelf, window, |this, _, ev, window, cx| this.on_shelf_event(ev, window, cx));

        let mut this = Self {
            tabs: Vec::new(),
            active: 0,
            closed: Vec::new(),
            places,
            images,
            ops,
            preview,
            quick_look: None,
            preview_open: prefs.preview_open,
            shelf,
            shelf_open: false,
            address,
            editing_address: false,
            search_mode: false,
            search_soon: None,
            search_named: None,
            search_drive: false,
            search_origin: None,
            icon_applied: None,
            edit_address_pending: EDIT_ADDRESS_ON_OPEN.swap(false, std::sync::atomic::Ordering::Relaxed),
            frame_dark: None,
            applied_backdrop: None,
            backdrop_pref_seen: None,
            glass_hwnd: 0,
            glass_dark: None,
            glass_failed: false,
            glass_shown: false,
            glass_capture: rf_win::glass::CaptureMode::Off,
            glass_gen: 0,
            sidebar_lens: false,
            sidebar_lens_claimed: std::cell::Cell::new(false),
            tab_lens: false,
            tab_lens_claimed: false,
            plus_lens_claimed: false,
            addr_suggest: Vec::new(),
            addr_sel: None,
            _addr_task: None,
            search,
            filter_bar: false,
            filter_input,
            sidebar_open: prefs.sidebar_open,
            compact: None,
            sidebar_w: if prefs.windows_file_explorer_theme {
                prefs.sidebar_width_for_explorer_look()
            } else {
                prefs.sidebar_width
            }
            .clamp(SIDEBAR_MIN, SIDEBAR_MAX),
            sidebar_width_explorer_mode: prefs.windows_file_explorer_theme,
            sidebar_rail: prefs.sidebar_rail,
            rail_peek: [false; 2],
            rail_peek_bg: None,
            rail_peek_open: false,
            rail_peek_closing: false,
            rail_peek_serial: 0,
            preview_w: prefs.preview_width.clamp(PREVIEW_MIN, PREVIEW_MAX),
            preview_dock: preview_dock::Dock::new(prefs.preview_height),
            _width_save: None,
            session_name: None,
            palette: None,
            bulk: None,
            last_title: String::new(),
            tab_scroll: ScrollHandle::new(),
            sidebar_scroll_hovered: false,
            sidebar_edge: 0,
            _sidebar_edge_task: None,
            tab_scrolled_to: None,
            tab_anim: None,
            tab_anim_serial: 0,
            tab_closing: None,
            tab_w_last: 0.,
            tab_pill: None,
            tab_pill_ix: None,
            tab_drag_x: None,
            tab_shift: Vec::new(),
            tab_drag_watch: None,
            tab_shift_ticker: None,
            strip_fade_ticker: None,
            dialog_pulse: None,
            pulse_ticker: None,
            tab_merge: None,
            tab_merge_settle: false,
            section_ticker: None,
            pane_slide: None,
            drag_hover_tab: None,
            sidebar_ext_drag: false,
            side_tree: Default::default(),
            picker: None,
            picker_size_gen: 0,
            viewport_w: 1300.,
            crumb_room: Default::default(),
            hd_installed: crate::addons::installed(crate::hyperdownload::ID).is_some(),
            hd_seen: crate::addons::CHANGES.load(std::sync::atomic::Ordering::Relaxed),
            last_session: Vec::new(),
            _bulk_sub: None,
            _palette_sub: None,
            _subs: { let mut s = subs; s.push(shelf_sub); s },
        };
        match start {
            Some(loc) => {
                let select = START_SELECT.lock().unwrap().take();
                this.open_tab_selecting(loc, select, window, cx)
            }
            // a saved session asked for by name (`open_named_session`): its tabs, its split panes, its active tab
            None if PENDING_NAMED.lock().unwrap().is_some() => {
                let named = PENDING_NAMED.lock().unwrap().take().unwrap_or_default();
                this.session_name = Some(named.name.clone());
                for t in &named.tabs {
                    this.open_tab(session_place(t), window, cx);
                }
                if this.tabs.is_empty() {
                    this.open_tab(Location::Home, window, cx);
                }
                for (ix, loc, active) in panes_to_restore(&named.panes, this.tabs.len()) {
                    this.open_second_pane(ix, loc, active, window, cx);
                }
                let a = named.active.min(this.tabs.len() - 1);
                this.activate(a, window, cx);
            }
            None if prefs.startup == crate::settings::StartupPref::Continue && !prefs.session_tabs.is_empty() => {
                for t in &prefs.session_tabs {
                    this.open_tab(session_place(t), window, cx);
                }
                // the tabs that were split in two get their second pane back, at its own folder and with the focus where it was
                for (ix, loc, active) in panes_to_restore(&prefs.session_panes, this.tabs.len()) {
                    this.open_second_pane(ix, loc, active, window, cx);
                }
                let a = prefs.session_active.min(this.tabs.len() - 1);
                this.activate(a, window, cx);
            }
            None if prefs.startup == crate::settings::StartupPref::Pages && !prefs.startup_pages.is_empty() => {
                for t in &prefs.startup_pages {
                    let loc = parse_location(t).unwrap_or(Location::Home);
                    this.open_tab(loc, window, cx);
                }
                this.activate(0, window, cx);
            }
            None => this.open_tab(Location::Home, window, cx),
        }
        // The tabs a window opens WITH are simply there: the opening animation is for a tab that is opened in a window one is looking
        // at. WHY: `open_tab` started it for the first tab too, so every new window spent its first third of a second growing its
        // tab and sliding the "+" in (seen frame by frame, 2026-11-16: the folder is listed in the first picture, the tab strip moves
        // for 280 ms more), and the speed test, which waits for the picture to stand still, counted that as "not open yet".
        this.tab_anim = None;
        this
    }

    /// Open/Save dialog window: its answer, filter and session (see `picker`).
    /// The preview pane on/off: the saved setting, or only this window when it is a file dialog.
    fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        let v = !self.preview_open;
        if self.picker.is_some() {
            self.preview_open = v;
            crate::settings::update(cx, |s| s.picker_preview_open = v);
            cx.notify();
        } else {
            crate::settings::update(cx, |s| s.preview_open = v);
        }
    }

    pub(crate) fn set_picker(&mut self, session: std::rc::Rc<crate::picker::PickSession>, window: &mut Window, cx: &mut Context<Self>) {
        let (patterns, folders_only) = (session.patterns(), session.folders_only());
        for t in &self.tabs {
            for v in std::iter::once(&t.left).chain(t.right.as_ref()) {
                v.update(cx, |v, cx| v.set_picking(patterns.clone(), folders_only, cx));
            }
        }
        // (Stephen's patch: the dialog holds its app shut; a click on the app makes the dialog's border pulse)
        let (dialog_hwnd, owner) = (crate::look::window::hwnd_of(window), session.req.owner);
        let accent = gpui_kit::Rgba::from(Palette::for_window(window).accent);
        let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
        rf_win::window::set_border_color(dialog_hwnd, byte(accent.r), byte(accent.g), byte(accent.b));
        if owner != 0 {
            cx.spawn(async move |this, cx| {
                let mut was_down = false;
                loop {
                    cx.background_executor().timer(std::time::Duration::from_millis(25)).await;
                    if !rf_win::window::click_on_blocked_app(dialog_hwnd, owner, &mut was_down) {
                        continue;
                    }
                    // the click took the front (to another window that lay over the app): it was not one on the app
                    cx.background_executor().timer(std::time::Duration::from_millis(90)).await;
                    if !rf_win::window::is_foreground(dialog_hwnd) {
                        continue;
                    }
                    if this
                        .update(cx, |ws, cx| {
                            ws.dialog_pulse = Some(std::time::Instant::now());
                            crate::motion::drive(&mut ws.pulse_ticker, DIALOG_PULSE, cx);
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        self.picker = Some(session);
        cx.default_global::<MainPlacements>().0.remove(&window.window_handle().window_id());
        // the dialog's size is kept once the user resized it, a moment after the last change (issue 89)
        cx.observe_window_bounds(window, |this: &mut Self, window, cx| {
            let s = window.bounds().size;
            let want = [f32::from(s.width).round() as u16, f32::from(s.height).round() as u16];
            this.picker_size_gen += 1;
            let generation = this.picker_size_gen;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(600)).await;
                let _ = this.update(cx, |this, cx| {
                    if this.picker_size_gen == generation && cx.global::<crate::settings::Settings>().picker_size != Some(want) {
                        crate::settings::update(cx, |s| s.picker_size = Some(want));
                    }
                });
            })
            .detach();
        })
        .detach();
        // the preview pane helps picking (Windows' dialogs have one too): on until it is closed in a dialog, which the next dialogs
        // remember (issue 87); (Stephen's patch) the sidebar is open, as in the main window: as a strip of icons it opened over the
        // list only while hovered
        self.preview_open = cx.global::<crate::settings::Settings>().picker_preview_open;
        self.sidebar_rail = false;
        // closing the window (X, Alt+F4) cancels; it is not the user's session
        let ws = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            if let Some(ws) = ws.upgrade() {
                ws.update(cx, |ws, _| crate::picker::answer_cancel(ws));
            }
            Self::release_preview_host(window);
            true
        });
        cx.notify();
    }

    pub(crate) fn picker(&self) -> Option<std::rc::Rc<crate::picker::PickSession>> {
        self.picker.clone()
    }

    pub(crate) fn active_view(&self) -> Entity<FolderView> {
        self.active_tab().clone()
    }

    /// Open/Save dialog: another file type chosen (1-based).
    pub(crate) fn set_pick_filter(&mut self, ix: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pk) = self.picker.clone() else { return };
        let before = pk.patterns();
        pk.filter_ix.set(ix);
        let patterns = pk.patterns();
        // Save: the name's extension follows the chosen type, as in Windows' own dialog (issue 424)
        if pk.req.mode == rustyfiles_dialog::proto::Mode::Save {
            let typed = pk.name.read(cx).value().to_string();
            if let Some(name) = crate::picker::renamed_for_type(&typed, &before, &patterns) {
                pk.name.update(cx, |st, cx| st.set_value(name, window, cx));
            }
        }
        for t in &self.tabs {
            for v in std::iter::once(&t.left).chain(t.right.as_ref()) {
                v.update(cx, |v, cx| v.set_picking(patterns.clone(), pk.folders_only(), cx));
            }
        }
        cx.notify();
    }

    fn save_session(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.picker.is_some() {
            return;
        }
        let placement = MainPlacement::capture(window, cx);
        if let Some(placement) = &placement {
            cx.default_global::<MainPlacements>().0.insert(window.window_handle().window_id(), placement.clone());
        }
        let (tabs, panes) = self.session_now(cx);
        let active = self.active;
        cx.update_global::<crate::settings::Settings, _>(|s, _| {
            s.session_tabs = tabs;
            s.session_panes = panes;
            s.session_active = active;
            if let Some(placement) = placement {
                placement.apply(s);
            }
        });
        // synchronous: the process is about to exit
        cx.global::<crate::settings::Settings>().save();
    }

    /// The tabs as the session keeps them, now ([`session_record`]).
    fn session_now(&self, cx: &App) -> (Vec<String>, Vec<crate::settings::SessionPane>) {
        let tabs: Vec<(Location, Option<(Location, bool)>)> =
            self.tabs.iter().map(|t| (t.left.read(cx).location().clone(), t.right.as_ref().map(|r| (r.read(cx).location().clone(), t.right_active)))).collect();
        session_record(&tabs)
    }

    /// Gives tab `ix` its second pane at `loc` (a tab of the last session that was split); `active`: that pane has the focus.
    fn open_second_pane(&mut self, ix: usize, loc: Location, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() || self.tabs[ix].right.is_some() {
            return;
        }
        let view = self.new_view(loc, window, cx);
        view.update(cx, |v, _| v.dual = true);
        self.tabs[ix].left.update(cx, |v, _| v.dual = true);
        self.tabs[ix].right = Some(view);
        self.tabs[ix].right_active = active;
    }

    fn active_tab(&self) -> &Entity<FolderView> {
        self.tabs[self.active].view()
    }

    /// Tab (`forward`) and Shift+Tab: the keyboard goes round the window's panes, the address bar, the folder tree (when it is on
    /// screen) and the file list, as Explorer's Tab does (issue 38: "TAB does not work anywhere"). A rename in the list keeps it.
    fn cycle_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab().read(cx).renaming.is_some() {
            // (in the rename box Tab goes on to the next item's name, issue 395)
            self.active_tab().update(cx, |v, cx| v.rename_step(forward, window, cx));
            return;
        }
        let tree = self.tree_focus(cx);
        let here = if self.editing_address {
            Pane::Address
        } else if tree.as_ref().is_some_and(|f| f.is_focused(window)) {
            Pane::Tree
        } else {
            Pane::List
        };
        match next_pane(here, forward, tree.is_some()) {
            Pane::Address => self.begin_address_edit(window, cx),
            to => {
                if self.editing_address {
                    self.editing_address = false;
                    self.clear_suggestions();
                }
                // (the pane the keyboard comes to shows where it is: its row in view, the first one when none was chosen; issue 38)
                match (to, tree) {
                    (Pane::Tree, Some(f)) => {
                        window.focus(&f, cx);
                        self.tree_keyboard_entered(cx);
                    }
                    _ => {
                        self.focus_active(window, cx);
                        self.active_tab().clone().update(cx, |v, cx| v.keyboard_entered(cx));
                    }
                }
                cx.notify();
            }
        }
    }

    fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        let fh = self.active_tab().read(cx).focus.clone();
        window.focus(&fh, cx);
    }

    fn new_view(&mut self, loc: Location, window: &mut Window, cx: &mut Context<Self>) -> Entity<FolderView> {
        let places = self.places.clone();
        let images = self.images.clone();
        let tab = cx.new(|cx| FolderView::new(loc, places, images, cx));
        if let Some(pk) = self.picker.clone() {
            tab.update(cx, |v, cx| v.set_picking(pk.patterns(), pk.folders_only(), cx));
        }
        let sub = cx.subscribe_in(&tab, window, |this, emitter, ev: &FolderEvent, window, cx| match ev {
            FolderEvent::Picked(paths) => crate::picker::picked(this, paths.clone(), window, cx),
            FolderEvent::SidebarMenu(path) => this.sidebar_menu(path.clone(), window, cx),
            FolderEvent::ToOtherPane(kind, paths) => {
                if let Some(other) = this.other_pane(emitter) {
                    let dest = match other.read(cx).location() {
                        Location::Path(p) if !rf_win::ftp::is_ftp(p) && rf_win::network::server_root(p).is_none() => Some(p.clone()),
                        _ => None,
                    };
                    if let Some(dest) = dest {
                        crate::status_center::transfer(cx, *kind, paths.clone(), dest);
                    }
                }
            }
            FolderEvent::OpenInOtherPane(loc) => {
                if let Some(other) = this.other_pane(emitter) {
                    other.update(cx, |v, cx| v.navigate(loc.clone(), cx));
                }
            }
            FolderEvent::OpenInNewTab(loc) => {
                let keep = this.active;
                this.open_tab(loc.clone(), window, cx);
                // a view asked for by name (disk usage) is what the user wants to see now
                let wanted = matches!(loc, Location::DiskUsage(_));
                if !wanted && !cx.global::<crate::settings::Settings>().focus_new_tab {
                    this.activate(keep, window, cx);
                }
            }
            FolderEvent::OpenInNewWindow(loc) => {
                let loc = loc.clone();
                let mut b = window.bounds();
                b.origin.x += px(36.);
                b.origin.y += px(36.);
                // (Stephen's patch: the new window is the one in front. The menu it was asked from gives the focus back to this window
                // as it closes, a moment later, and this window came up over the new one: the new one is brought up again after that)
                cx.defer(move |cx| {
                    let Some(h) = crate::open_main_window_handle(Some(loc), None, Some(WindowBounds::Windowed(b)), cx) else { return };
                    cx.spawn(async move |cx| {
                        for wait in [60u64, 200] {
                            cx.background_executor().timer(std::time::Duration::from_millis(wait)).await;
                            let _ = cx.update(|cx| {
                                h.update(cx, |_, window, _| {
                                    window.activate_window();
                                    rf_win::window::bring_to_front(crate::look::window::hwnd_of(window));
                                })
                            });
                        }
                    })
                    .detach();
                });
            }
            FolderEvent::QuickLook => this.toggle_quick_look(cx),
            // (Windows' own Open / Save dialog closes on Escape: ours too, issue 389)
            FolderEvent::Escape => {
                if this.picker.is_some() {
                    crate::picker::cancel(this, window);
                }
            }
            FolderEvent::StartFilter(text) => {
                // the first letter opens the bar with it; the next ones are typed into the bar, which has the focus now
                let q = format!("{}{text}", emitter.read(cx).filter.query);
                this.filter_bar = true;
                this.filter_input.update(cx, |s, cx| {
                    s.set_value(q.clone(), window, cx);
                    s.focus(window, cx);
                });
                emitter.update(cx, |v, cx| v.set_query(q, cx));
                cx.notify();
            }
            FolderEvent::NeedPassword(archive, wrong) => {
                let view = emitter.downgrade();
                crate::archive_view::ask_password(archive.clone(), *wrong, window, cx, move |cx| {
                    let _ = view.update(cx, |v, cx| v.refresh(cx));
                });
            }
            FolderEvent::BulkRename(paths) => this.open_bulk_rename(paths.clone(), window, cx),
            FolderEvent::AddToShelf(paths) => {
                let paths = paths.clone();
                this.shelf.update(cx, |s, cx| {
                    s.add(paths, cx);
                });
                this.shelf_open = true;
                cx.notify();
            }
        });
        self._subs.push(sub);
        cx.observe(&tab, |_, _, cx| cx.notify()).detach();
        tab
    }

    /// `open_tab`, then selects `select` (a name in that folder) once it is listed.
    pub fn open_tab_selecting(&mut self, loc: Location, select: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.open_tab(loc, window, cx);
        if let Some(name) = select {
            self.active_tab().update(cx, |v, _| v.set_reselect(name));
        }
    }

    /// A tab for `loc` at the end of the strip, left in the background (no animation, the active tab stays).
    #[allow(dead_code)]
    pub(crate) fn add_quiet_tab(&mut self, loc: Location, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.new_view(loc, window, cx);
        self.tabs.push(Tab { left: view, right: None, right_active: false });
    }

    /// Another tab that shows Settings: Settings is opened once per window, a second request goes to that tab (issue 281).
    fn settings_tab_elsewhere(&self, cx: &App) -> Option<usize> {
        self.tabs.iter().enumerate().find_map(|(i, t)| {
            let shows = std::iter::once(&t.left).chain(t.right.as_ref()).any(|v| matches!(v.read(cx).location(), Location::Settings));
            (i != self.active && shows).then_some(i)
        })
    }

    /// A tab that shows `loc` in one of its panes: the active one when it does, else the first.
    fn tab_showing(&self, loc: &Location, cx: &App) -> Option<usize> {
        let shows = |t: &Tab| std::iter::once(&t.left).chain(t.right.as_ref()).any(|v| v.read(cx).location() == loc);
        if self.tabs.get(self.active).is_some_and(shows) { Some(self.active) } else { self.tabs.iter().position(shows) }
    }

    pub fn open_tab(&mut self, loc: Location, window: &mut Window, cx: &mut Context<Self>) {
        // Settings and the Recycle Bin are one tab per window: a second request goes to the tab that is there (issues 281, 300).
        // Home is not in this rule: a new tab IS a Home tab.
        if matches!(loc, Location::Settings | Location::RecycleBin)
            && let Some(ix) = self.tab_showing(&loc, cx)
        {
            self.activate(ix, window, cx);
            return;
        }
        let view = self.new_view(loc, window, cx);
        self.tabs.push(Tab { left: view.clone(), right: None, right_active: false });
        let ix = self.tabs.len() - 1;
        // Settings → Appearance → Animations: a new tab grows into the strip. Purely visual:
        // the tab is already open and usable.
        let animate = crate::settings::animations();
        cx.set_reduce_motion(!animate);
        if animate {
            self.tab_anim_serial += 1;
            let serial = self.tab_anim_serial;
            self.tab_anim = Some((view, serial));
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(TAB_ANIM_MS + PLUS_ANIM_MS + 100)).await;
                let _ = this.update(cx, |ws, cx| {
                    if ws.tab_anim.as_ref().is_some_and(|(_, s)| *s == serial) {
                        ws.tab_anim = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.activate(ix, window, cx);
        // Settings → "Open new tabs in dual pane"
        if cx.global::<crate::settings::Settings>().dual_pane_new_tabs && self.tabs[ix].left.read(cx).location().path().is_some() {
            self.toggle_dual_pane(window, cx);
        }
    }

    /// Files are being dragged; `over` tells whether the pointer is on tab `i`. Held on an
    /// inactive tab for a moment, that tab comes forward so the files can be dropped into it.
    fn drag_over_tab(&mut self, i: usize, over: bool, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.drag_hover_tab.map(|(t, _)| t);
        if !over {
            if current == Some(i) {
                self.drag_hover_tab = None;
            }
            return;
        }
        if i == self.active || current == Some(i) {
            return;
        }
        self.tab_anim_serial += 1;
        let serial = self.tab_anim_serial;
        self.drag_hover_tab = Some((i, serial));
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(DRAG_HOVER_MS)).await;
            let _ = this.update_in(cx, |ws, window, cx| {
                // still on the same tab and still dragging
                if ws.drag_hover_tab == Some((i, serial)) && cx.has_active_drag() && i < ws.tabs.len() {
                    ws.drag_hover_tab = None;
                    ws.activate(i, window, cx);
                }
            });
        })
        .detach();
    }

    /// Opens/closes the second pane of the current tab (it starts at the same folder).
    fn toggle_dual_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.active;
        if self.tabs[ix].right.is_some() {
            self.tabs[ix].right = None;
            self.tabs[ix].right_active = false;
            self.tabs[ix].left.update(cx, |v, _| v.dual = false);
        } else {
            let loc = self.tabs[ix].left.read(cx).location().clone();
            if matches!(loc, Location::Settings) {
                return; // Settings stays a single pane (issue 281)
            }
            let view = self.new_view(loc, window, cx);
            view.update(cx, |v, _| v.dual = true);
            self.tabs[ix].left.update(cx, |v, _| v.dual = true);
            self.tabs[ix].right = Some(view);
            self.tabs[ix].right_active = true;
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Names the pane that owns the settings page's lens: the focused pane of the shown tab when `owner`, else none.
    fn assign_settings_lens(&self, owner: bool, cx: &mut Context<Self>) {
        let tab = &self.tabs[self.active];
        let focused = tab.view().clone();
        for v in std::iter::once(&tab.left).chain(tab.right.as_ref()) {
            let on = owner && *v == focused;
            if v.read(cx).lens_owner != on {
                v.update(cx, |v, _| v.lens_owner = on);
            }
        }
    }

    /// The pane next to `view` when its tab is split.
    fn other_pane(&self, view: &Entity<FolderView>) -> Option<Entity<FolderView>> {
        self.tabs.iter().find_map(|t| match &t.right {
            Some(r) if r == view => Some(t.left.clone()),
            Some(r) if &t.left == view => Some(r.clone()),
            _ => None,
        })
    }

    fn set_active_pane(&mut self, right: bool, cx: &mut Context<Self>) {
        let t = &mut self.tabs[self.active];
        if t.right.is_some() && t.right_active != right {
            t.right_active = right;
            cx.notify();
        }
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.active = ix;
        let q = self.active_tab().read(cx).filter.query.clone();
        self.search.update(cx, |s, cx| s.set_value(q, window, cx));
        self.editing_address = false;
        self.focus_active(window, cx);
        cx.notify();
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        // the active index may stay the same while the tab under it changes: re-scroll
        self.tab_scrolled_to = None;
        if self.tabs.len() <= 1 {
            self.save_session(window, cx);
            Self::release_preview_host(window);
            window.remove_window();
            return;
        }
        let tab = self.tabs.remove(ix);
        // (the tabs after it glide into its place)
        if crate::motion::enabled() && self.tab_w_last > 0. {
            self.tab_anim_serial += 1;
            self.tab_closing = Some((ix, self.tab_w_last, self.tab_anim_serial, std::time::Instant::now()));
        }
        self.closed.push(tab.view().read(cx).location().clone());
        let next = if self.active > ix || self.active >= self.tabs.len() {
            self.active.saturating_sub(1)
        } else {
            self.active
        };
        self.activate(next.min(self.tabs.len() - 1), window, cx);
    }

    /// Opens the saved session `name` in this window: its tabs (with their split panes and its active tab) take the place of the ones
    /// that were open, which go to the closed tabs (Ctrl+Shift+T brings them back).
    fn take_named_session(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(named) = cx.global::<crate::settings::Settings>().saved_sessions.iter().find(|s| s.name == name).cloned() else { return };
        let old = self.tabs.len();
        for t in &named.tabs {
            self.open_tab(session_place(t), window, cx);
        }
        if self.tabs.len() == old {
            // (a session with no tab leaves the window as it is)
            return;
        }
        for (ix, loc, active) in panes_to_restore(&named.panes, self.tabs.len() - old) {
            self.open_second_pane(old + ix, loc, active, window, cx);
        }
        for i in (0..old).rev() {
            let tab = self.tabs.remove(i);
            self.closed.push(tab.view().read(cx).location().clone());
        }
        self.tab_scrolled_to = None;
        self.session_name = Some(named.name.clone());
        let a = named.active.min(self.tabs.len() - 1);
        self.activate(a, window, cx);
    }

    fn close_other_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keep = self.active;
        for i in (0..self.tabs.len()).rev() {
            if i != keep {
                let tab = self.tabs.remove(i);
                self.closed.push(tab.view().read(cx).location().clone());
            }
        }
        self.tab_scrolled_to = None;
        self.activate(0, window, cx);
    }

    /// A new tab asked for by the user (Ctrl+T, "+", the tab menu): Home, or the folder of the tab in front when the setting says so.
    fn open_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // (Stephen's patch: an Open / Save dialog has no tabs)
        if self.picker.is_some() {
            return;
        }
        let current = cx.global::<crate::settings::Settings>().new_tab_opens == crate::settings::NewTabOpens::Current;
        let front = self.tabs.get(self.active).map(|t| t.view().read(cx).location().clone());
        self.open_tab(new_tab_start(current, front), window, cx);
        if cx.global::<crate::settings::Settings>().new_tab_address {
            // (on the next frame: the new tab's address bar is not drawn yet, and a focus target outside the frame is dropped)
            cx.on_next_frame(window, |this, window, cx| this.begin_address_edit(window, cx));
        }
    }

    /// Closes every tab and leaves one at Home (the closed ones can be reopened, Ctrl+Shift+T).
    fn close_all_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.tabs.len();
        self.open_tab(Location::Home, window, cx);
        // (the new tab is the last one)
        for i in (0..old.min(self.tabs.len().saturating_sub(1))).rev() {
            let tab = self.tabs.remove(i);
            self.closed.push(tab.view().read(cx).location().clone());
        }
        self.tab_scrolled_to = None;
        self.activate(0, window, cx);
    }

    fn close_tabs_to_side(&mut self, ix: usize, right: bool, window: &mut Window, cx: &mut Context<Self>) {
        let range: Vec<usize> = if right { (ix + 1..self.tabs.len()).collect() } else { (0..ix).collect() };
        for i in range.into_iter().rev() {
            let tab = self.tabs.remove(i);
            self.closed.push(tab.view().read(cx).location().clone());
        }
        let ix = if right { ix } else { 0 };
        self.tab_scrolled_to = None;
        self.activate(ix.min(self.tabs.len() - 1), window, cx);
    }

    /// Stephen's patch: a window dragged by its tab is over this window's tabs, its tab's left edge at `tab_left` (this window's
    /// logical px) showing `held`, or it left (`None`).
    fn set_merge_hover(&mut self, held: Option<(f32, Location)>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((x, loc)) = held else {
            self.drop_merge_preview(window, cx);
            return;
        };
        let slot = self.tab_w_last.max(TAB_MIN_W) + 4.;
        let left = x - f32::from(self.tab_scroll.bounds().origin.x) - f32::from(self.tab_scroll.offset().x);
        if let Some(m) = self.tab_merge.as_mut() {
            let left = left.clamp(0., 4. + self.tabs.len().saturating_sub(1) as f32 * slot);
            if (m.left - left).abs() > 0.4 {
                m.left = left;
                cx.notify();
            }
            return;
        }
        if self.tabs.is_empty() {
            return;
        }
        let before = self.tabs[self.active].left.clone();
        // (Settings and the Recycle Bin are one tab per window: the one here is shown)
        let there = matches!(loc, Location::Settings | Location::RecycleBin).then(|| self.tab_showing(&loc, cx)).flatten();
        let (ix, added) = match there {
            Some(ix) => (ix, false),
            None => {
                let at = (((left - 4.) / slot).round().max(0.) as usize).min(self.tabs.len());
                let view = self.new_view(loc, window, cx);
                self.tab_shift.resize(self.tabs.len(), crate::motion::Tween::at(0., crate::motion::PANE));
                self.tabs.insert(at, Tab { left: view, right: None, right_active: false });
                self.tab_shift.insert(at, crate::motion::Tween::at(0., crate::motion::PANE));
                // (the tabs after it glide out of its way)
                for t in self.tab_shift.iter_mut().skip(at + 1) {
                    t.jump(-slot);
                    t.aim(0.);
                }
                crate::motion::drive(&mut self.tab_shift_ticker, crate::motion::PANE, cx);
                (at, true)
            }
        };
        let view = self.tabs[ix].left.clone();
        let left = left.clamp(0., 4. + self.tabs.len().saturating_sub(1) as f32 * slot);
        self.tab_merge = Some(MergePreview { view, added, before, left });
        self.tab_anim = None;
        self.tab_pill = None;
        self.tab_pill_ix = None;
        self.tab_scrolled_to = None;
        self.activate(ix, window, cx);
    }

    /// The held tab left: it goes, the tabs close up and the tab selected before is again.
    fn drop_merge_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.tab_merge.take() else { return };
        let slot = self.tab_w_last.max(TAB_MIN_W) + 4.;
        if m.added && let Some(ix) = self.tabs.iter().position(|t| t.left == m.view) {
            // (where each tab stands on the screen now, to glide from there to its place)
            let stood: Vec<f32> = (0..self.tabs.len()).map(|j| j as f32 * slot + self.tab_shift.get(j).map_or(0., |t| t.value())).collect();
            self.tabs.remove(ix);
            self.tab_shift = vec![crate::motion::Tween::at(0., crate::motion::PANE); self.tabs.len()];
            for (j, t) in self.tab_shift.iter_mut().enumerate() {
                let old = stood[j + usize::from(j >= ix)];
                t.jump(old - j as f32 * slot);
                t.aim(0.);
            }
            self.tab_merge_settle = true;
            crate::motion::drive(&mut self.tab_shift_ticker, crate::motion::PANE, cx);
        }
        let back = self.tabs.iter().position(|t| t.left == m.before).unwrap_or(0).min(self.tabs.len().saturating_sub(1));
        self.tab_pill = None;
        self.tab_pill_ix = None;
        self.tab_scrolled_to = None;
        self.activate(back, window, cx);
    }

    /// The held window was let go: with `commit` the preview here stays as its tab, at the place it is held over; else it goes.
    /// Whether a preview was kept.
    fn take_merge_hover(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !commit {
            self.drop_merge_preview(window, cx);
            return false;
        }
        let Some(m) = self.tab_merge.take() else { return false };
        if let Some(from) = self.tabs.iter().position(|t| t.left == m.view)
            && m.added
        {
            let slot = self.tab_w_last.max(TAB_MIN_W) + 4.;
            let to = (((m.left - 4.) / slot).round().max(0.) as usize).min(self.tabs.len() - 1);
            self.move_tab(from, to, window, cx);
        }
        // (they stand where the preview had them: nothing glides again)
        for t in self.tab_shift.iter_mut() {
            t.jump(0.);
        }
        self.tab_merge_settle = false;
        self.tab_pill = None;
        self.tab_pill_ix = None;
        cx.notify();
        true
    }

    fn move_tab(&mut self, from: usize, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let active_left = self.tabs[self.active].left.clone();
        let t = self.tabs.remove(from);
        self.tabs.insert(to, t);
        self.active = self.tabs.iter().position(|t| t.left == active_left).unwrap_or(0);
        let _ = window;
        cx.notify();
    }

    /// Asks for a name and saves this window's tabs under it (`settings::NamedSession`); a name already taken is replaced.
    fn save_named_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tabs, panes) = self.session_now(cx);
        let active = self.active;
        let count = cx.global::<crate::settings::Settings>().saved_sessions.len();
        let first = self.session_name.clone().unwrap_or_else(|| format!("{} {}", t!("Oturum"), count + 1));
        let me = cx.entity().downgrade();
        crate::prompt::show(
            t!("Oturumu kaydet"),
            Some(t!("Bu penceredeki sekmeler bu adla kaydedilir; sekme menüsündeki Oturum aç ile yeni bir pencerede açılır.").to_string()),
            Some((first, String::new())),
            vec![
                crate::prompt::Button::new(t!("Kaydet"), crate::prompt::Kind::Primary, move |text, _, cx| {
                    let name = text.unwrap_or_default().trim().to_string();
                    if name.is_empty() {
                        return Err(t!("Bir ad yazın.").to_string());
                    }
                    let session = crate::settings::NamedSession { name: name.clone(), tabs: tabs.clone(), panes: panes.clone(), active };
                    crate::settings::update(cx, move |s| remember_named(&mut s.saved_sessions, session));
                    // (the window now holds that session: its name goes beside the tabs)
                    let _ = me.update(cx, |ws, cx| {
                        ws.session_name = Some(name.clone());
                        cx.notify();
                    });
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    fn tab_menu(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{Item, Menu, MenuIcon};
        let me = cx.entity().downgrade();
        let act = |f: fn(&mut Workspace, usize, &mut Window, &mut Context<Workspace>)| {
            let me = me.clone();
            move |w: &mut Window, cx: &mut App| {
                let _ = me.update(cx, |ws, cx| f(ws, ix, w, cx));
            }
        };
        let n = self.tabs.len();
        let items = vec![
            Item::action(t!("Yeni sekme"), MenuIcon::Lucide(L::Plus), act(|ws, _, w, cx| ws.open_new_tab(w, cx))).hint("Ctrl+T"),
            Item::action(t!("Sekmeyi çoğalt"), MenuIcon::Lucide(L::Copy), act(|ws, ix, w, cx| {
                if let Some(loc) = ws.tabs.get(ix).map(|t| t.view().read(cx).location().clone()) {
                    ws.open_tab(loc, w, cx);
                }
            }))
            .hint("Ctrl+Shift+K"),
            Item::action(t!("Yeni pencereye taşı"), MenuIcon::Lucide(L::AppWindow), act(|ws, ix, w, cx| ws.detach_tab(ix, w, cx))).enabled(n > 1),
            Item::Separator,
            Item::action(t!("Diğer sekmeleri kapat"), MenuIcon::None, act(|ws, ix, w, cx| {
                ws.active = ix;
                ws.close_other_tabs(w, cx)
            }))
            .enabled(n > 1),
            Item::action(t!("Soldaki sekmeleri kapat"), MenuIcon::None, act(|ws, ix, w, cx| ws.close_tabs_to_side(ix, false, w, cx))).enabled(ix > 0),
            Item::action(t!("Sağdaki sekmeleri kapat"), MenuIcon::None, act(|ws, ix, w, cx| ws.close_tabs_to_side(ix, true, w, cx))).enabled(ix + 1 < n),
            Item::action(t!("Tüm sekmeleri kapat"), MenuIcon::None, act(|ws, _, w, cx| ws.close_all_tabs(w, cx))),
            Item::action(t!("Sekmeyi kapat"), MenuIcon::Lucide(L::X), act(|ws, ix, w, cx| ws.close_tab(ix, w, cx))).hint("Ctrl+W"),
            Item::Separator,
            Item::action(t!("Kapatılan sekmeyi yeniden aç"), MenuIcon::Lucide(L::RotateCcw), act(|ws, _, w, cx| {
                if let Some(loc) = ws.closed.pop() {
                    ws.open_tab(loc, w, cx);
                }
            }))
            .hint("Ctrl+Shift+T")
            .enabled(!self.closed.is_empty()),
            Item::Separator,
            Item::action(t!("Oturumu kaydet…"), MenuIcon::Lucide(L::Save), act(|ws, _, w, cx| ws.save_named_session(w, cx))),
        ];
        // the saved sessions: each opens in a new window; a second list removes one
        let saved: Vec<String> = cx.global::<crate::settings::Settings>().saved_sessions.iter().map(|s| s.name.clone()).collect();
        let mut items = items;
        if !saved.is_empty() {
            let open: Vec<Item> = saved
                .iter()
                .map(|n| {
                    let n = n.clone();
                    let me = me.clone();
                    Item::action(n.clone(), MenuIcon::None, move |w, cx| {
                        // (in this window when the setting says so: issue 41)
                        if cx.global::<crate::settings::Settings>().sessions_in_this_window
                            && let Some(ws) = me.upgrade()
                        {
                            ws.update(cx, |ws, cx| ws.take_named_session(&n, w, cx));
                        } else {
                            open_named_session(&n, cx);
                        }
                    })
                })
                .collect();
            let remove: Vec<Item> = saved
                .iter()
                .map(|n| {
                    let n = n.clone();
                    Item::action(n.clone(), MenuIcon::None, move |_, cx| {
                        let n = n.clone();
                        crate::settings::update(cx, move |s| s.saved_sessions.retain(|x| x.name != n));
                    })
                })
                .collect();
            items.push(Item::sub(t!("Oturum aç"), MenuIcon::Lucide(L::FolderOpen), open));
            items.push(Item::sub(t!("Oturumu sil"), MenuIcon::Lucide(L::Trash), remove));
        }
        crate::fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    /// Breadcrumb chevron: pick a subfolder of `dir` (or a drive when `dir` is None).
    fn crumb_menu(&mut self, dir: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let is_drives = dir.is_none();
        // List on a worker (can stall on network/optical drives); the shell thread only shows the menu.
        let listing = cx.background_spawn(async move {
            let mut entries: Vec<(String, PathBuf)> = match &dir {
                None => rf_win::drives::visible_drives().into_iter().map(|d| (crate::places::drive_name(&d), d.root)).collect(),
                Some(d) => {
                    let mut v = Vec::new();
                    let _ = rf_win::list_dir(d, 4096, &|| false, &mut |b| {
                        for e in b {
                            if e.is_dir() && !e.is_hidden() {
                                v.push((e.name.to_string(), d.join(&*e.name)));
                            }
                        }
                    });
                    v.sort_by(|a, b| rf_core::sort::natural_cmp(&a.0, &b.0));
                    v
                }
            };
            entries.truncate(80);
            entries
        });
        let pos = window.mouse_position() + point(px(-12.), px(14.));
        cx.spawn_in(window, async move |this, cx| {
            use crate::fluent_menu::{Item, Menu, MenuIcon};
            let entries = listing.await;
            let _ = this.update_in(cx, |_, window, cx| {
                let me = cx.entity().downgrade();
                let folder = MenuIcon::Tinted(L::Folder, crate::theme::kind_color(crate::icons::Category::Folder, true));
                let items: Vec<Item> = if entries.is_empty() {
                    vec![Item::action(t!("(alt klasör yok)"), MenuIcon::None, |_, _| {}).enabled(false)]
                } else {
                    entries
                        .into_iter()
                        .map(|(n, path)| {
                            let me = me.clone();
                            let icon = if is_drives { MenuIcon::Lucide(L::HardDrive) } else { folder.clone() };
                            Item::action(n, icon, move |w, cx| {
                                let p = path.clone();
                                let _ = me.update(cx, |ws, cx| ws.navigate(Location::Path(p), w, cx));
                            })
                        })
                        .collect()
                };
                // (the surface of the file list's menu in either look, issue 294: in the Explorer look this list came on the other
                // menus' material while the context menu beside it was Explorer's opaque one)
                crate::fluent_menu::show_context_original_icons(Menu { quick: Vec::new(), items }, pos, window, cx);
            });
        })
        .detach();
    }

    /// Boşluk: DirectLook'a (ayrı süreç) aç/kapat iletisi. DirectLook kapalıyken bir şey yapmaz.
    fn toggle_quick_look(&mut self, cx: &mut Context<Self>) {
        use std::sync::atomic::Ordering;
        // Settings › DirectLook › "Space opens QuickLook": the file goes to QuickLook (a file inside an archive has no path it can open)
        if cx.global::<crate::settings::Settings>().space_quicklook {
            match self.active_tab().read(cx).preview_target() {
                Some((path, _)) if crate::archive_view::split_inside(&path).is_none() => crate::quicklook::space(path),
                target => log::info!("quicklook: Space with nothing QuickLook can open ({:?})", target.map(|(p, _)| p)),
            }
            return;
        }
        if !cx.global::<crate::settings::Settings>().directlook_enabled {
            return;
        }
        let open = crate::folder_view::QUICK_LOOK_OPEN.load(Ordering::Relaxed);
        let target = self.active_tab().read(cx).preview_target().map(|(p, e)| (p, e.size));
        match (open, target) {
            (true, _) => {
                crate::look::ipc::send(crate::look::ipc::Msg::Close, false);
                crate::folder_view::QUICK_LOOK_OPEN.store(false, Ordering::Relaxed);
                *LOOK_FOLLOWED.lock().unwrap() = None;
            }
            (false, Some((path, size))) => {
                *LOOK_FOLLOWED.lock().unwrap() = Some(path.clone());
                // an item inside an archive is extracted first
                crate::archive_view::look_send(path, size, false);
                crate::folder_view::QUICK_LOOK_OPEN.store(true, Ordering::Relaxed);
            }
            (false, None) => {}
        }
        cx.notify();
    }

    fn release_drive(&mut self, letter: char, cx: &mut Context<Self>) {
        let views: Vec<Entity<FolderView>> =
            self.tabs.iter().flat_map(|t| std::iter::once(t.left.clone()).chain(t.right.clone())).collect();
        let mut moved = false;
        for v in views {
            let here = v.read(cx).location().path().is_some_and(|p| on_drive(p, letter));
            if here {
                v.update(cx, |v, cx| v.navigate(Location::Home, cx));
                moved = true;
            }
        }
        self.close_quick_look(cx);
        self.preview.update(cx, |pv, cx| pv.release_drive(letter, cx));
        self.images.update(cx, |c, _| c.cancel_pending());
        if moved {
            log::info!("{letter}: is being removed; its panes went Home");
        }
        cx.notify();
    }

    fn close_quick_look(&mut self, cx: &mut Context<Self>) {
        if let Some(ql) = self.quick_look.take() {
            // release the hosted preview window before the pane takes it back
            ql.update(cx, |pv, _| pv.set_occluded(true));
        }
        crate::folder_view::QUICK_LOOK_OPEN.store(false, std::sync::atomic::Ordering::Relaxed);
        cx.notify();
    }

    fn open_bulk_rename(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        use crate::bulk_rename::{BulkRename, BulkRenameEvent};
        if paths.len() < 2 {
            return;
        }
        let br = cx.new(|cx| BulkRename::new(paths, window, cx));
        self._bulk_sub = Some(cx.subscribe_in(&br, window, |this, _, ev: &BulkRenameEvent, window, cx| match ev {
            BulkRenameEvent::Close => {
                this.bulk = None;
                this._bulk_sub = None;
                this.with_tab(cx, |v, cx| v.soft_reload(cx));
                this.focus_active(window, cx);
                cx.notify();
            }
        }));
        self.bulk = Some(br);
        cx.notify();
    }

    /// The command palette (Ctrl+Shift+P), with past folders among the commands unless the setting turned that off.
    fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let with_folders = cx.global::<crate::settings::Settings>().palette_folder_history;
        self.toggle_palette(crate::command_palette::PaletteMode::Commands { with_folders }, window, cx)
    }

    /// Opens the palette listing what `mode` says, or closes it when it is open.
    fn toggle_palette(&mut self, mode: crate::command_palette::PaletteMode, window: &mut Window, cx: &mut Context<Self>) {
        use crate::command_palette::{CommandPalette, PaletteEvent, PaletteMode};
        if self.palette.take().is_some() {
            self._palette_sub = None;
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        let folders = match mode {
            PaletteMode::Commands { with_folders: false } => Vec::new(),
            _ => crate::folder_history::snapshot(),
        };
        // the tab search: this window's open tabs, then the closed ones, the last closed first
        let tabs = if mode == PaletteMode::Tabs {
            use crate::command_palette::TabEntry;
            let open = self.tabs.iter().enumerate().map(|(i, t)| {
                let v = t.view().read(cx);
                let detail = v.location().path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                TabEntry { label: v.title(cx), detail, closed: false, id: i }
            });
            let closed = self.closed.iter().enumerate().rev().take(30).map(|(i, loc)| TabEntry {
                label: loc.title(),
                detail: loc.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
                closed: true,
                id: i,
            });
            open.chain(closed).collect()
        } else {
            Vec::new()
        };
        let pal = cx.new(|cx| CommandPalette::new(mode, folders, tabs, window, cx));
        self._palette_sub = Some(cx.subscribe_in(&pal, window, |this, _, ev: &PaletteEvent, window, cx| {
            this.palette = None;
            this._palette_sub = None;
            this.focus_active(window, cx);
            match ev {
                PaletteEvent::Dismiss => {}
                PaletteEvent::Run(action) => window.dispatch_action(action.boxed_clone(), cx),
                PaletteEvent::Navigate(p) => {
                    if let Some(loc) = parse_location(&p.to_string_lossy()) {
                        this.navigate(loc, window, cx);
                    }
                }
                PaletteEvent::Tab { closed: false, id } => {
                    if *id < this.tabs.len() {
                        this.activate(*id, window, cx);
                    }
                }
                PaletteEvent::Tab { closed: true, id } => {
                    if *id < this.closed.len() {
                        let loc = this.closed.remove(*id);
                        this.open_tab(loc, window, cx);
                    }
                }
            }
            cx.notify();
        }));
        self.palette = Some(pal);
        cx.notify();
    }

    /// The "Filter by" strip: typing filters this folder by name; closing clears the filter.
    fn toggle_filter_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_bar = !self.filter_bar;
        if self.filter_bar {
            self.filter_input.update(cx, |s, cx| s.focus(window, cx));
        } else {
            self.filter_input.update(cx, |s, cx| s.set_value("", window, cx));
            self.with_tab(cx, |v, cx| v.set_query(String::new(), cx));
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    fn render_filter_bar(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.filter_bar {
            return None;
        }
        // follow the folder: entering another folder clears its filter
        let q = self.active_tab().read(cx).filter.query.clone();
        if self.filter_input.read(cx).value().as_ref() != q.as_str() {
            self.filter_input.update(cx, |s, cx| s.set_value(q, window, cx));
        }
        Some(
            h_flex()
                .px_4()
                .py_2()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(p.divider)
                .child(Icon::new(L::Folder).size(px(16.)).text_color(crate::theme::kind_color(crate::icons::Category::Folder, true)))
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Şunlara göre filtrele")))
                .child(
                    div()
                        .w(px(200.))
                        .h(px(30.))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded(theme::RADIUS_SM)
                        .bg(p.hover)
                        .border_1()
                        .border_color(p.border)
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            if ev.keystroke.key == "escape" {
                                this.toggle_filter_bar(window, cx);
                                cx.stop_propagation();
                            }
                        }))
                        .child(Input::new(&self.filter_input).appearance(false).cleanable(true)),
                )
                .into_any_element(),
        )
    }

    fn navigate(&mut self, loc: Location, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(loc, Location::Settings) && let Some(ix) = self.settings_tab_elsewhere(cx) {
            self.activate(ix, window, cx);
            return;
        }
        // Settings and the Recycle Bin in a tab of their own when the setting says so, unless the tab in front shows nothing to keep:
        // Home, or one of the two pages (issue 386: "prevent the user from losing their current position")
        if matches!(loc, Location::Settings | Location::RecycleBin)
            && cx.global::<crate::settings::Settings>().pages_in_new_tab
            && !matches!(self.active_tab().read(cx).location(), Location::Home | Location::Settings | Location::RecycleBin)
        {
            self.open_tab(loc, window, cx);
            return;
        }
        // Settings always gets a single pane: asked for from a split tab, it opens in a tab of its own (issue 281).
        if matches!(loc, Location::Settings) && self.tabs[self.active].right.is_some() {
            self.open_tab(loc, window, cx);
            return;
        }
        self.active_tab().clone().update(cx, |v, cx| v.navigate(loc, cx));
        self.search_drive = false;
        self.search_origin = None;
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.focus_active(window, cx);
    }

    fn toggle_shelf(&mut self, cx: &mut Context<Self>) {
        self.shelf_open = !self.shelf_open;
        if self.shelf_open {
            self.shelf.update(cx, |s, cx| s.prune(cx));
        }
        cx.notify();
    }

    fn on_shelf_event(&mut self, ev: &crate::shelf_view::ShelfEvent, window: &mut Window, cx: &mut Context<Self>) {
        use crate::shelf_view::ShelfEvent;
        match ev {
            ShelfEvent::Transfer(kind, items) => {
                let dest = match self.active_tab().read(cx).location() {
                    Location::Path(p)
                        if !rf_win::ftp::is_ftp(p) && rf_win::network::server_root(p).is_none() =>
                    {
                        Some(p.clone())
                    }
                    _ => None,
                };
                if let Some(dest) = dest {
                    crate::status_center::transfer(cx, *kind, items.clone(), dest);
                    if *kind == rf_win::fileops::Transfer::Move {
                        // moved items leave their old place; the shelf is done with them
                        self.shelf.update(cx, |s, cx| s.clear(cx));
                    }
                }
            }
            ShelfEvent::Reveal(p) => {
                if let Some(parent) = p.parent() {
                    self.navigate(Location::Path(parent.to_path_buf()), window, cx);
                }
            }
            ShelfEvent::Close => {
                self.shelf_open = false;
                cx.notify();
            }
        }
    }

    /// The corner button's menu, like Files' "Tab actions": new window, compact overlay,
    /// split / arrange / close panes — plus the sidebar toggle that used to live there.
    fn tab_actions_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{Item, Menu, MenuIcon};
        let me = cx.entity().downgrade();
        let with = |f: fn(&mut Workspace, &mut Window, &mut Context<Workspace>)| {
            let me = me.clone();
            move |w: &mut Window, cx: &mut App| {
                let _ = me.update(cx, |ws, cx| f(ws, w, cx));
            }
        };
        let split = self.tabs[self.active].right.is_some();
        let vertical = cx.global::<crate::settings::Settings>().dual_pane_vertical;
        let mut items = vec![
            Item::action(t!("Yeni pencere"), MenuIcon::Lucide(L::AppWindow), |w, cx| w.dispatch_action(Box::new(NewWindow), cx)).hint("Ctrl+N"),
            if self.compact.is_some() {
                Item::action(t!("Kompakt görünümden çık"), MenuIcon::Lucide(L::Maximize2), with(|ws, w, cx| ws.toggle_compact(w, cx)))
            } else {
                Item::action(t!("Kompakt görünüme geç"), MenuIcon::Lucide(L::PictureInPicture2), with(|ws, w, cx| ws.toggle_compact(w, cx)))
            },
        ];
        if split {
            items.push(Item::sub(
                t!("Bölmeleri düzenle"),
                MenuIcon::Lucide(L::LayoutPanelLeft),
                vec![
                    Item::action(t!("Yan yana"), MenuIcon::Lucide(L::Columns2), with(|ws, w, cx| ws.arrange_panes(true, w, cx))).checked(vertical),
                    Item::action(t!("Üst üste"), MenuIcon::Lucide(L::Rows2), with(|ws, w, cx| ws.arrange_panes(false, w, cx))).checked(!vertical),
                ],
            ));
            items.push(Item::action(t!("Etkin bölmeyi kapat"), MenuIcon::Lucide(L::X), with(|ws, w, cx| ws.close_active_pane(w, cx))));
        } else {
            items.push(Item::sub(
                t!("Bölmeyi ayır"),
                MenuIcon::Lucide(L::LayoutPanelLeft),
                vec![
                    Item::action(t!("Yan yana"), MenuIcon::Lucide(L::Columns2), with(|ws, w, cx| ws.split_pane(true, w, cx))).hint("Ctrl+Shift+D"),
                    Item::action(t!("Üst üste"), MenuIcon::Lucide(L::Rows2), with(|ws, w, cx| ws.split_pane(false, w, cx))),
                ],
            ));
        }
        items.push(Item::Separator);
        items.push(
            Item::action(t!("Kenar çubuğu"), MenuIcon::Lucide(L::PanelLeft), |w, cx| w.dispatch_action(Box::new(ToggleSidebar), cx))
                .checked(self.sidebar_open)
                .hint("Ctrl+B"),
        );
        let tree_on = cx.global::<crate::settings::Settings>().sidebar_tree;
        items.push(Item::action(t!("Klasör ağacı"), MenuIcon::Lucide(L::FolderTree), |_, cx| crate::settings::update(cx, |s| s.sidebar_tree = !s.sidebar_tree)).checked(tree_on));
        // where the preview pane sits (Alt+P shows and hides it); a file dialog's window keeps it at the right, so it has no choice to offer
        if self.picker.is_none() {
            let preview_pos = cx.global::<crate::settings::Settings>().preview_position;
            for (pos, label, icon) in [(rf_core::previewpane::PreviewPos::Right, t!("Önizleme sağda"), L::PanelRight), (rf_core::previewpane::PreviewPos::Bottom, t!("Önizleme altta"), L::PanelBottom)] {
                items.push(Item::action(label, MenuIcon::Lucide(icon), move |_, cx| preview_dock::set_preview_position(cx, pos)).checked(preview_pos == pos));
            }
        }
        // (Stephen's patch: the toolbar (New, Cut, Paste ...) and the preview pane shown or not, from here too)
        if self.picker.is_none() {
            items.push(Item::Separator);
            items.push(
                Item::action(crate::i18n::t("Toolbar"), MenuIcon::Lucide(L::PanelTop), |w, cx| w.dispatch_action(Box::new(ToggleToolbar), cx))
                    .checked(cx.global::<crate::settings::Settings>().show_toolbar),
            );
            items.push(
                Item::action(crate::i18n::t("Preview pane"), MenuIcon::Lucide(L::PanelRight), |w, cx| w.dispatch_action(Box::new(TogglePreview), cx))
                    .checked(self.preview_open)
                    .hint("Alt+P"),
            );
        }
        // (Stephen's patch: a way into Windows' own File Explorer, at the current tab's place, even while rustyfiles is the default)
        items.push(Item::Separator);
        let explorer_icon = self
            .images
            .update(cx, |images, cx| crate::app_icon::explorer_menu_icon(images, cx))
            .map_or(MenuIcon::Lucide(L::FolderOpen), MenuIcon::Image);
        items.push(Item::action(crate::i18n::t("Open in File Explorer"), explorer_icon, with(|ws, _, cx| ws.open_in_file_explorer(cx))));
        // (Stephen's patch: Settings here, at the menu's end, instead of at the bottom of the sidebar)
        items.push(Item::Separator);
        // (in a tab of its own, the tab chosen: Stephen's patch)
        items.push(Item::action(t!("Ayarlar"), MenuIcon::Lucide(L::Settings), with(|ws, w, cx| ws.open_tab(Location::Settings, w, cx))));
        let pos = point(px(6.), theme::titlebar_h());
        crate::fluent_menu::show_context(
            Menu {
                quick: Vec::new(),
                items,
            },
            pos,
            window,
            cx,
        );
    }

    /// Stephen's patch: the current tab's place in Windows' File Explorer. A place Explorer has no name for here (Settings, a tag,
    /// a search's results) opens This PC.
    fn open_in_file_explorer(&mut self, cx: &mut Context<Self>) {
        let target = explorer_target(self.active_tab().read(cx).location());
        std::thread::spawn(move || {
            if let Err(e) = rf_win::shell::open_in_file_explorer(&target) {
                log::warn!("open in File Explorer {target:?}: {e:#}");
                let _ = rf_win::shell::open_in_file_explorer(Path::new("shell:MyComputerFolder"));
            }
        });
    }

    fn split_pane(&mut self, side_by_side: bool, window: &mut Window, cx: &mut Context<Self>) {
        crate::settings::update(cx, |s| s.dual_pane_vertical = side_by_side);
        if self.tabs[self.active].right.is_none() {
            self.toggle_dual_pane(window, cx);
        }
    }

    fn arrange_panes(&mut self, side_by_side: bool, _: &mut Window, cx: &mut Context<Self>) {
        crate::settings::update(cx, |s| s.dual_pane_vertical = side_by_side);
        cx.notify();
    }

    /// Closes the focused pane of a split tab; the other one stays.
    fn close_active_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t = &mut self.tabs[self.active];
        let Some(right) = t.right.take() else { return };
        if !t.right_active {
            t.left = right;
        }
        t.right_active = false;
        t.left.update(cx, |v, _| v.dual = false);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The preview pane shows documents in a window of the shell thread that this window owns. Destroying this window would wait
    /// for that thread to destroy it: the picker of an app's Open dialog hung on the screen with the PDF it previewed (issue 146).
    /// So the host is let go first, whenever this window is about to close.
    pub(crate) fn release_preview_host(window: &Window) {
        if let Some(owner) = Self::hwnd(window) {
            // (without waiting for the shell thread: it may be the one that is busy, see `detach_from`)
            rf_win::preview_host::detach_from(owner);
        }
    }

    fn hwnd(window: &Window) -> Option<isize> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
            _ => None,
        }
    }

    /// Files' "compact overlay": a small always-on-top window with just the file list (sidebar
    /// and preview hidden); leaving restores the previous size, position and z-order.
    fn toggle_compact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hwnd) = Self::hwnd(window) else { return };
        // The window is moved and resized from a TASK, never from inside this update. These calls deliver the new size and place at
        // once, while the app is still borrowed, and GPUI then drops them ("handling resize ...: RefCell already borrowed" in the
        // log): the window changes, but the content, and with it every place a click is tested against, stays at the old size
        // until the next resize. That is one way a click on the close button could land on something else (issue 31: "after ...
        // toggling window states ... the first click forces it to exit fullscreen / resize down"). `look/window.rs` found the same
        // with its own window.
        if let Some(r) = self.compact.take() {
            let (rect, maximized, topmost) = (r.rect, r.maximized, r.topmost);
            cx.spawn(async move |_, _| {
                rf_win::window::set_min_size(hwnd, None);
                rf_win::window::place(hwnd, rect);
                if maximized {
                    rf_win::window::maximize(hwnd);
                }
                if !topmost {
                    let _ = rf_win::window::set_topmost(hwnd, false);
                }
            })
            .detach();
        } else {
            let Some((rect, maximized)) = rf_win::window::rect(hwnd) else { return };
            // restore to the normal (not maximized) rectangle later
            let normal = if maximized { None } else { Some(rect) };
            let topmost = rf_win::window::is_topmost(hwnd);
            let scale = window.scale_factor();
            let (w, h) = ((COMPACT_W * scale) as i32, (COMPACT_H * scale) as i32);
            // keep the top-right corner where it was: the overlay hugs the side it came from
            let (right, top) = (rect[2], rect[1].max(0));
            let restore = normal.unwrap_or_else(|| {
                let b = window.bounds();
                let o = |v: Pixels| (f32::from(v) * scale) as i32;
                [o(b.origin.x), o(b.origin.y), o(b.origin.x + b.size.width), o(b.origin.y + b.size.height)]
            });
            let small = [right - w, top, right, top + h];
            cx.spawn(async move |_, _| {
                rf_win::window::set_min_size(hwnd, Some((COMPACT_MIN.0, COMPACT_MIN.1)));
                rf_win::window::place(hwnd, small);
                let _ = rf_win::window::set_topmost(hwnd, true);
            })
            .detach();
            self.compact = Some(CompactRestore { rect: restore, maximized, topmost });
        }
        cx.notify();
    }

    fn toggle_always_on_top(&mut self, window: &mut Window) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(h) = window.window_handle() {
            if let RawWindowHandle::Win32(w) = h.as_raw() {
                let hwnd = w.hwnd.get();
                let on = !rf_win::window::is_topmost(hwnd);
                if let Err(e) = rf_win::window::set_topmost(hwnd, on) {
                    log::warn!("always on top: {e}");
                }
            }
        }
    }

    fn with_tab(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut FolderView, &mut Context<FolderView>)) {
        self.active_tab().clone().update(cx, f);
    }

    fn clear_suggestions(&mut self) {
        self.addr_suggest.clear();
        self.addr_sel = None;
        self._addr_task = None;
    }

    /// Folder completions for the address text, computed off the UI thread (network paths can
    /// be slow); stale answers are dropped with the task.
    fn update_suggestions(&mut self, text: String, cx: &mut Context<Self>) {
        // "@pro": the matching folder aliases
        if text.trim_start().starts_with(crate::aliases::PREFIX) && !text.contains(['\\', '/']) {
            self._addr_task = None;
            self.addr_suggest = crate::aliases::matches(&text).into_iter().map(|(_, p)| p).take(8).collect();
            self.addr_sel = None;
            cx.notify();
            return;
        }
        let expanded = expand_env(text.trim());
        if !rf_win::complete::completable(&expanded) {
            self.clear_suggestions();
            cx.notify();
            return;
        }
        let hidden = cx.global::<crate::settings::Settings>().show_hidden;
        let work = cx.background_spawn(async move { rf_win::complete::complete_dirs(&expanded, 8, hidden) });
        self._addr_task = Some(cx.spawn(async move |this, cx| {
            let list = work.await;
            let _ = this.update(cx, |ws, cx| {
                if ws.editing_address {
                    ws.addr_suggest = list;
                    ws.addr_sel = None;
                    cx.notify();
                }
            });
        }));
    }

    /// Tab (arrives as the input's unhandled `IndentInline`): takes the highlighted (or first)
    /// completion into the text and lists its children.
    fn accept_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_address && self.addr_suggest.is_empty() {
            // no suggestion to take: Tab goes on to the next pane, as it does from the list (issue 38)
            self.cycle_focus(true, window, cx);
            return;
        }
        if !self.editing_address || self.addr_suggest.is_empty() {
            cx.propagate();
            return;
        }
        let pick = self.addr_sel.unwrap_or(0);
        if let Some(p) = self.addr_suggest.get(pick).cloned() {
            let text = format!("{}\\", p.to_string_lossy().trim_end_matches('\\'));
            self.address.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
            self.update_suggestions(text, cx);
        }
    }

    /// Up/Down move the highlight; Escape closes the list.
    fn address_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing_address || self.addr_suggest.is_empty() {
            return;
        }
        let n = self.addr_suggest.len();
        match ev.keystroke.key.as_str() {
            "down" => {
                self.addr_sel = Some(self.addr_sel.map_or(0, |i| (i + 1) % n));
                cx.stop_propagation();
                cx.notify();
            }
            "up" => {
                self.addr_sel = Some(self.addr_sel.map_or(n - 1, |i| (i + n - 1) % n));
                cx.stop_propagation();
                cx.notify();
            }
            "escape" => {
                self.clear_suggestions();
                cx.notify();
            }
            _ => {}
        }
    }

    /// The folder the search box looks in: the open one, or the one a search runs in.
    fn search_root(&self, cx: &App) -> PathBuf {
        let folder = self.search_folder(cx);
        if self.search_drive {
            // (the drive of the folder: "C:\" for anything on C:)
            return folder.ancestors().last().map(Path::to_path_buf).unwrap_or(folder);
        }
        folder
    }

    /// The folder the search box belongs to: the open one, the one a search runs in, or the one the whole-drive search was started from.
    fn search_folder(&self, cx: &App) -> PathBuf {
        if let Some(o) = &self.search_origin {
            return o.clone();
        }
        match self.active_tab().read(cx).location() {
            Location::Search { root, .. } => root.clone(),
            l => l.path().map(Path::to_path_buf).unwrap_or_default(),
        }
    }

    /// Whether the search box's search goes into subfolders (always for the whole drive).
    fn search_deep(&self, cx: &App) -> bool {
        // (no folder, Home: the search is of every indexed drive, whatever the scope button says)
        self.search_drive || cx.global::<crate::settings::Settings>().search_subfolders || self.search_folder(cx).as_os_str().is_empty()
    }

    /// The PC button: the whole drive of the open folder, or back to the folder.
    fn toggle_search_drive(&mut self, cx: &mut Context<Self>) {
        if self.search_drive {
            self.search_drive = false;
        } else {
            if self.search_folder(cx).as_os_str().is_empty() {
                return;
            }
            self.search_origin = Some(self.search_folder(cx));
            self.search_drive = true;
        }
        let q = self.search.read(cx).value().to_string();
        self.search_soon = None;
        if !q.trim().is_empty() || !self.search_drive {
            self.search_now(q, cx);
        }
        if !self.search_drive {
            self.search_origin = None;
        }
        cx.notify();
    }

    /// Stephen's patch: the search box's text changed. In the open folder alone it filters the list at once; with the subfolders, the
    /// search starts when the typing pauses (220 ms), so that a word typed is one search, not one for each letter.
    fn search_typed(&mut self, q: String, cx: &mut Context<Self>) {
        if !self.search_deep(cx) || q.trim().is_empty() {
            self.search_soon = None;
            self.search_now(q, cx);
            return;
        }
        self.search_soon = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(220)).await;
            let _ = this.update(cx, |this, cx| {
                this.search_soon = None;
                this.search_now(q, cx);
            });
        }));
    }

    /// Runs the search box's search now, in the scope the box is set to.
    fn search_now(&mut self, q: String, cx: &mut Context<Self>) {
        let root = self.search_root(cx);
        // (an empty search goes back to the folder it was started from, not to the drive)
        let folder = self.search_folder(cx);
        let deep = self.search_deep(cx);
        let tab = self.active_tab().clone();
        tab.update(cx, |v, cx| {
            if deep && !q.trim().is_empty() {
                v.set_query(String::new(), cx);
                v.live_search(root, q, cx);
            } else {
                // (from a search with the subfolders back to the folder, filtered)
                v.live_search(folder, String::new(), cx);
                v.set_query(q, cx);
            }
        });
        cx.notify();
    }

    /// The search box's scope buttons: the open folder alone, or with its subfolders. A search typed already runs again in the new one.
    fn set_search_scope(&mut self, subfolders: bool, cx: &mut Context<Self>) {
        crate::settings::update(cx, |s| s.search_subfolders = subfolders);
        // (choosing the folder's scope leaves the whole drive)
        self.search_drive = false;
        let q = self.search.read(cx).value().to_string();
        if !q.trim().is_empty() {
            self.search_soon = None;
            self.search_now(q, cx);
        }
    }

    /// The Windows look's search box, right of the address bar (Stephen's patch, as File Explorer has it).
    fn render_search_box(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let deep = cx.global::<crate::settings::Settings>().search_subfolders;
        let drive = self.search_drive;
        let focused = self.search_mode;
        let popups_open = self.popups_open(cx);
        let button = |id: &'static str, on: bool, tip: String| {
            div()
                .id(id)
                .size(px(28.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::RADIUS_SM)
                .when(on, |d| d.bg(p.selection))
                .hover(|s| s.bg(p.hover))
                .when(!popups_open, |d| d.tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(w, cx)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };
        // the whole drive of the open folder ("C:" in its tooltip)
        let drive_name = {
            let folder = self.search_folder(cx);
            folder.ancestors().last().map(|d| d.to_string_lossy().trim_end_matches('\\').to_string()).unwrap_or_default()
        };
        let pc = button(
            "search-drive",
            drive,
            if drive { format!("{} {drive_name}", crate::i18n::t("Searching all of")) } else { format!("{} {drive_name}", crate::i18n::t("Search all of")) },
        )
        .text_color(if drive { p.text } else { p.text_secondary })
        .child(Icon::new(L::Monitor).size(px(15.)))
        .on_click(cx.listener(|this, _, _, cx| this.toggle_search_drive(cx)));
        // one picture for the scope, the one in use; a click changes it
        let scope = button(
            "search-scope",
            false,
            crate::i18n::t(if deep { "Searching this folder and its subfolders" } else { "Searching this folder only" }).to_string(),
        )
        .when(drive, |d| d.opacity(0.5))
        .child(crate::twotone::scope_element(deep, px(16.), p.text))
        .on_click(cx.listener(move |this, _, _, cx| this.set_search_scope(!deep, cx)));
        h_flex()
            .id("search-box")
            .flex_shrink_0()
            .w(px((self.viewport_w * 0.25).clamp(220., 420.)))
            .h(px(40.))
            .pl_3()
            .pr_1()
            .gap_1()
            .items_center()
            .rounded(theme::RADIUS)
            // (Stephen's patch: on Acrylic the box is the tab strip's darker surface, not the file list's)
            .bg(if crate::settings::acrylic_backdrop() { p.titlebar_bg } else { p.content_bg })
            .border_1()
            .border_color(if focused { p.accent } else { p.border })
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    this.search_soon = None;
                    this.exit_search(window, cx);
                    cx.stop_propagation();
                    return;
                }
                crate::rtl::handle_key_down(&this.search, ev, cx);
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                this.search_mode = true;
                this.search.update(cx, |s, cx| s.focus(window, cx));
                cx.notify();
            }))
            // (Stephen's patch: the magnifying glass stands before the words, "Search Downloads", not at the box's right end)
            .child(Icon::new(L::Search).size(px(14.)).text_color(p.text_secondary).flex_shrink_0())
            .child(div().flex_1().min_w_0().overflow_hidden().child(Input::new(&self.search).appearance(false).cleanable(true)))
            .child(pc)
            .child(scope)
            .into_any_element()
    }

    /// Searches the active tab's folder and its subfolders for `q`, and remembers the search.
    fn run_search(&mut self, q: String, window: &mut Window, cx: &mut Context<Self>) {
        // (a page that is no folder, Home: every indexed drive, the empty root; it searched nothing at all before, issue 377)
        let root = match self.active_tab().read(cx).location() {
            Location::Search { root, .. } => root.clone(),
            l => l.path().map(Path::to_path_buf).unwrap_or_default(),
        };
        if q.is_empty() {
            return;
        }
        crate::settings::update(cx, |s| remember_search(&mut s.search_history, &q));
        self.active_tab().clone().update(cx, |v, cx| v.navigate(Location::Search { root, query: q }, cx));
        self.focus_active(window, cx);
    }

    /// Under the empty search box: the searches run before (a click runs one again).
    fn render_search_history(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.search_mode || !self.search.read(cx).value().trim().is_empty() {
            return None;
        }
        let history = cx.global::<crate::settings::Settings>().search_history.clone();
        if history.is_empty() {
            return None;
        }
        let mut list = v_flex().absolute().top(px(38.)).left_0().right_0().py_1().rounded(theme::RADIUS).bg(p.card_bg).border_1().border_color(p.border).shadow_lg();
        let row = |id: ElementId| h_flex().id(id).mx_1().px_2().h(px(28.)).gap_2().items_center().rounded(theme::RADIUS_SM).text_sm().hover(|s| s.bg(p.hover)).cursor_pointer();
        for (i, q) in history.into_iter().enumerate() {
            let query = q.clone();
            list = list.child(
                row(("search-hist", i).into())
                    .child(Icon::new(L::Clock).size(px(14.)).text_color(p.text_secondary))
                    .child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(q))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.search.update(cx, |s, cx| s.set_value(query.clone(), window, cx));
                            this.run_search(query.clone(), window, cx);
                            cx.notify();
                        }),
                    ),
            );
        }
        list = list.child(
            row("search-hist-clear".into())
                .text_color(p.text_secondary)
                .child(Icon::new(L::Trash).size(px(14.)))
                .child(t!("Önceki aramaları temizle"))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                        crate::settings::update(cx, |s| s.search_history.clear());
                        cx.notify();
                    }),
                ),
        );
        Some(deferred(list).with_priority(2).into_any_element())
    }

    fn render_suggestions(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.editing_address || self.addr_suggest.is_empty() {
            return None;
        }
        let alias_mode = self.address.read(cx).value().trim_start().starts_with(crate::aliases::PREFIX);
        let mut list = v_flex()
            .absolute()
            .top(px(38.))
            .left_0()
            .right_0()
            .py_1()
            .rounded(theme::RADIUS)
            .bg(p.card_bg)
            .border_1()
            .border_color(p.border)
            .shadow_lg();
        for (i, path) in self.addr_suggest.iter().enumerate() {
            let sel = self.addr_sel == Some(i);
            let target = path.clone();
            list = list.child(
                h_flex()
                    .id(("addr-sug", i))
                    .mx_1()
                    .px_2()
                    .h(px(28.))
                    .gap_2()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .text_sm()
                    .when(sel, |d| d.bg(p.selection))
                    .hover(|s| s.bg(p.hover))
                    .cursor_pointer()
                    .child(Icon::new(L::Folder).size(px(14.)).text_color(p.accent))
                    .children(alias_mode.then(|| crate::aliases::name_of(path)).flatten().map(|n| {
                        div().flex_shrink_0().font_weight(FontWeight::SEMIBOLD).child(format!("@{n}"))
                    }))
                    .child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().when(alias_mode, |d| d.text_color(p.text_secondary)).child(path.to_string_lossy().into_owned()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.clear_suggestions();
                            this.editing_address = false;
                            this.navigate(Location::Path(target.clone()), window, cx);
                            this.focus_active(window, cx);
                            cx.notify();
                        }),
                    ),
            );
        }
        Some(deferred(list).with_priority(2).into_any_element())
    }

    fn begin_address_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = match self.active_tab().read(cx).location() {
            Location::Path(p) => p.to_string_lossy().into_owned(),
            Location::Search { root, .. } => root.to_string_lossy().into_owned(),
            _ => String::new(),
        };
        self.editing_address = true;
        self.address.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        cx.notify();
    }

    // ---------- rendering ----------

    /// A menu, flyout or the Status Center is open: buttons under it show no tooltips (one
    /// would be painted over the popup).
    fn popups_open(&self, cx: &App) -> bool {
        crate::fluent_menu::is_open(cx) || crate::flyout::is_open(cx) || self.ops.read(cx).open
    }

    /// Stephen's patch: an Open / Save dialog's title bar: the asking app's picture and "Open — Discord", and the close button only.
    /// No tabs, no window buttons: it is a dialog, not a window.
    fn picker_titlebar(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(pk) = self.picker.clone() else { return div().into_any_element() };
        let icon = pk.app_exe.as_ref().and_then(|exe| {
            let dir = exe.parent()?.to_path_buf();
            let name = exe.file_name()?.to_string_lossy().into_owned();
            let e = rf_core::Entry::new(&name, rf_core::EntryKind::File, 0, 0, 0, 0x20);
            self.images.update(cx, |c, cx| c.icon_sized(&dir, &e, 32, cx))
        });
        // (the drag area and the close button side by side, as the component's own bar has them: a button inside the drag area is
        // taken for part of it, and the X did nothing)
        h_flex()
            .id("picker-titlebar")
            .flex_shrink_0()
            .w_full()
            .h(theme::titlebar_h())
            .bg(p.titlebar_bg)
            .items_center()
            .child(
                h_flex()
                    .id("picker-drag")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .pl(px(12.))
                    .gap_2()
                    .window_control_area(WindowControlArea::Drag)
                    .children(icon.map(|im| img(im).size(px(16.)).flex_shrink_0()))
                    .child(div().min_w_0().truncate().text_sm().text_color(p.text).child(crate::picker::dialog_title(&pk.req))),
            )
            .child(
                div()
                    .id("picker-close")
                    .w(px(46.))
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(p.text)
                    .hover(|s| s.bg(gpui_kit::rgb(0xC42B1C)).text_color(gpui_kit::rgb(0xFFFFFF)))
                    .window_control_area(WindowControlArea::Close)
                    .child(Icon::new(L::X).size(px(14.))),
            )
            .into_any_element()
    }

    /// Stephen's patch: the swell of an Open / Save dialog's accent border, twice, when the app behind it is clicked.
    fn dialog_border(&self, p: &Palette) -> Option<Div> {
        self.picker.as_ref()?;
        let t = self.dialog_pulse.map_or(1., |at| at.elapsed().as_secs_f32() / DIALOG_PULSE.as_secs_f32()).clamp(0., 1.);
        // two beats that die away: 1 at the click, 0 at a quarter, back to a half, 0 again
        let a = if t >= 1. { 0. } else { (1. - t) * (0.5 + 0.5 * (4. * std::f32::consts::PI * t).cos()) };
        let c = Hsla { l: p.accent.l + (1. - p.accent.l) * 0.55 * a, ..p.accent };
        // (the resting 1 px is Windows' own border, `set_border_color`: it reaches the top and follows the corners; this adds the swell)
        (a > 0.).then(|| div().absolute().top_0().left_0().size_full().rounded(px(8.)).border_color(c).border(px(3. * a)))
    }

    fn render_titlebar(&mut self, p: &Palette, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.picker.is_some() {
            return self.picker_titlebar(p, cx);
        }
        self.render_tabs_titlebar(p, window, cx).into_any_element()
    }

    fn render_tabs_titlebar(&mut self, p: &Palette, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let popups_open = self.popups_open(cx);
        // the saved session this window holds, at the far left of the tabs
        let session_label = self.session_name.clone().filter(|n| cx.global::<crate::settings::Settings>().saved_sessions.iter().any(|s| &s.name == n)).map(|name| {
            h_flex()
                .id("session-name")
                .flex_shrink_0()
                .max_w(px(180.))
                .h(px(26.))
                .mb(px(3.))
                .ml_1()
                .px_2()
                .gap_1p5()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .bg(p.hover)
                .border_1()
                .border_color(p.border)
                .text_xs()
                .text_color(p.text_secondary)
                .when(!popups_open, |d| d.tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Kayıtlı oturum")).build(w, cx)))
                .child(Icon::new(L::Layers).size(px(13.)).text_color(p.accent))
                .child(div().min_w_0().truncate().child(name))
        });
        let mut tabs = h_flex()
            .id("tabs")
            // content-sized, shrinks (and scrolls) only when there is not enough room
            .flex_shrink(1.)
            .min_w_0()
            .h_full()
            .items_end()
            .gap_1()
            .pl_1()
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll)
            .on_drag_move::<TabDrag>(cx.listener(|this, ev: &DragMoveEvent<TabDrag>, window, cx| {
                if !TAB_LIVE.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                let x = f32::from(ev.event.position.x - ev.bounds.origin.x) - f32::from(this.tab_scroll.offset().x);
                this.tab_drag_x = Some(x);
                // (how far past the first or the last place the tab is pulled: the watch lets it come off past the threshold)
                let raw = x - f32::from_bits(TAB_GRAB.load(std::sync::atomic::Ordering::Relaxed));
                let last = 4. + this.tabs.len().saturating_sub(1) as f32 * (this.tab_w_last + 4.);
                let pull = (raw - last).max(-raw).max(0.);
                TAB_PULL.store(pull.to_bits(), std::sync::atomic::Ordering::Relaxed);
                this.watch_tab_release(window, cx);
                cx.notify();
            }))
            .on_drop(cx.listener(|this, d: &TabDrag, window, cx| {
                if TAB_TORN.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                let Some(x) = this.tab_drag_x.take() else { return };
                TAB_DRAGGING.store(0, std::sync::atomic::Ordering::Relaxed);
                let n = this.tabs.len();
                let tab_w = this.tab_w_last;
                let left = x - f32::from_bits(TAB_GRAB.load(std::sync::atomic::Ordering::Relaxed));
                let to = ((((left - 4.) / (tab_w + 4.)).round().max(0.)) as usize).min(n.saturating_sub(1));
                for t in this.tab_shift.iter_mut() {
                    t.jump(0.);
                }
                if to != d.ix {
                    this.move_tab(d.ix, to, window, cx);
                }
                cx.notify();
            }));
        // (Stephen's patch) the selected tab's fill as one gliding shape: the strip's first child, behind the tabs. Not over glass
        // (the engine's lens glides there) and not with tabs as wide as their names (their places are not known before they are built).
        let tab_pill_wanted = !self.tab_lens && !cx.global::<crate::settings::Settings>().tabs_fit_names;
        // (Stephen's patch: the tabs stand on the strip's bottom, the selected one open into the row under it: `theme::joined_tabs`)
        let joined = theme::joined_tabs(p) && !self.tab_lens;
        let tab_h = if joined { f32::from(theme::titlebar_h()) - 8. } else { 28. };
        if self.tab_scrolled_to != Some(self.active) {
            // only when the active tab changes, so manual scrolling is not fought every frame
            self.tab_scrolled_to = Some(self.active);
            self.tab_scroll.scroll_to_item(self.active + usize::from(tab_pill_wanted));
        }
        // Equal-width tabs that share the strip (like Files / WinUI TabView "Equal"): wide
        // while there are few, shrinking as more open, scrolling only below the minimum.
        let strip = (self.viewport_w - 150. - TITLEBAR_LEAD - 40.).max(120.);
        let n = self.tabs.len().max(1) as f32;
        let tab_w = ((strip - 4.) / n - 4.).clamp(TAB_MIN_W, TAB_MAX_W);
        // (Stephen's patch) a tab dragged in the strip: it follows the pointer, and the tabs between its place and where it would go
        // slide aside (Fluent's point-to-point, 200 ms). Tabs of one width only (their places are known before they are built).
        let live = !cx.global::<crate::settings::Settings>().tabs_fit_names && !self.tab_lens;
        TAB_LIVE.store(live, std::sync::atomic::Ordering::Relaxed);
        let dragged = TAB_DRAGGING.load(std::sync::atomic::Ordering::Relaxed);
        if dragged == 0 || !live {
            self.tab_drag_x = None;
        }
        let slot_w = tab_w + 4.;
        let base_x = |i: usize| 4. + i as f32 * slot_w;
        let drag_state = self.tab_drag_x.filter(|_| dragged > 0 && dragged <= self.tabs.len()).map(|x| {
            let from = dragged - 1;
            // (past the first or the last place it still follows the pointer, less and less: `tab_rubber`)
            let raw = x - f32::from_bits(TAB_GRAB.load(std::sync::atomic::Ordering::Relaxed));
            let last = base_x(self.tabs.len().saturating_sub(1));
            let left = if raw > last {
                last + tab_rubber(raw - last)
            } else if raw < 0. {
                -tab_rubber(-raw)
            } else {
                raw
            };
            let to = (((left - 4.) / slot_w).round().max(0.) as usize).min(self.tabs.len().saturating_sub(1));
            (from, left, to)
        });
        // (another window's tab held over the strip is drawn as a dragged one: under the pointer, the others making room)
        let drag_state = drag_state.or_else(|| {
            let m = self.tab_merge.as_ref().filter(|m| live && m.added)?;
            let from = self.tabs.iter().position(|t| t.left == m.view)?;
            let left = m.left.clamp(0., base_x(self.tabs.len().saturating_sub(1)));
            let to = (((left - 4.) / slot_w).round().max(0.) as usize).min(self.tabs.len().saturating_sub(1));
            Some((from, left, to))
        });
        self.tab_shift.resize(self.tabs.len(), crate::motion::Tween::at(0., crate::motion::PANE));
        let mut sliding = false;
        let merge_live = live && (self.tab_merge.is_some() || self.tab_merge_settle);
        for (j, tw) in self.tab_shift.iter_mut().enumerate() {
            let target = match drag_state {
                Some((from, _, to)) if from < to && j > from && j <= to => -slot_w,
                Some((from, _, to)) if to < from && j >= to && j < from => slot_w,
                _ => 0.,
            };
            if drag_state.is_none() && !merge_live {
                tw.jump(0.);
            } else if (tw.target() - target).abs() > 0.01 {
                tw.aim(target);
                sliding = true;
            }
        }
        // (the gap closed and the tabs are back: nothing more to slide)
        if self.tab_merge.is_none() && self.tab_merge_settle && !sliding && !self.tab_shift.iter().any(|t| t.running()) {
            self.tab_merge_settle = false;
        }
        if sliding {
            crate::motion::drive(&mut self.tab_shift_ticker, crate::motion::PANE, cx);
        }
        // Settings > Appearance > "Tabs as wide as their names" (issue 119): each tab its measured name plus its icon and buttons, within
        // the same limits; the buttons are in that width, so they always show
        let fit_names = cx.global::<crate::settings::Settings>().tabs_fit_names;
        // Settings > Appearance > "Terminal button on tabs" (issue 119: off, nothing is in the way of a click on a narrow tab)
        let tab_terminal = cx.global::<crate::settings::Settings>().tab_terminal_button;
        // Settings > Appearance > "The folder's path on tabs" (issue 162: "show whatever number of characters it can on the tab")
        let tab_path = cx.global::<crate::settings::Settings>().tab_shows_path;
        let (name_px, name_style) = (rems(0.875).to_pixels(window.rem_size()), window.text_style());
        let roomy = fit_names || tab_w >= 110.;
        let mut tab_claimed = false;
        let windows_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        // tabs of folders with the same name: each gets a folder above it that tells them apart (issue 243)
        let hints = tab_hints(&self.tabs.iter().map(|t| t.view().read(cx).location().path().map(Path::to_path_buf)).collect::<Vec<_>>());
        // (Stephen's patch) the place of a tab that has just closed: it narrows to nothing over Fluent's 200 ms and the tabs after it
        // glide along. Only while the tabs keep their width (few tabs): when closing one makes the others wider, they fill the room
        // at once, as before.
        if self.tab_closing.is_some_and(|(_, w, _, since)| since.elapsed() >= crate::motion::PANE || (w - tab_w).abs() > 0.5 || fit_names) {
            self.tab_closing = None;
        }
        self.tab_w_last = tab_w;
        if tab_pill_wanted {
            // where the selected tab stands in the strip (4 px before the first tab and between tabs)
            let x = match drag_state {
                // (the selected tab's fill goes with the selected tab: under the pointer, or slid aside)
                Some((from, left, _)) if from == self.active => left,
                _ => 4. + self.active as f32 * (tab_w + 4.) + self.tab_shift.get(self.active).map_or(0., |t| t.value()),
            };
            let chosen_anew = self.tab_pill_ix.is_some_and(|ix| ix != self.active);
            self.tab_pill_ix = Some(self.active);
            let pill = self.tab_pill.get_or_insert_with(|| crate::motion::Tween::at(x, crate::motion::PANE));
            if !chosen_anew && !pill.running() {
                pill.jump(x);
            }
            let at = pill.aim(x);
            if pill.running() {
                window.request_animation_frame();
            }
            tabs = tabs.child(
                div()
                    .absolute()
                    .left(px(at))
                    .bottom(px(if joined { 0. } else { 2. }))
                    .w(px(tab_w))
                    .h(px(tab_h))
                    .map(|d| if joined { d.rounded_t(theme::RADIUS) } else { d.rounded(theme::RADIUS) })
                    .bg(p.tab_active),
            );
        } else {
            self.tab_pill = None;
            self.tab_pill_ix = None;
        }
        let closing_place = |at: usize| {
            self.tab_closing.filter(|(ix, ..)| *ix == at).map(|(_, w, serial, _)| {
                div().flex_shrink_0().h(px(1.)).with_animation(("tab-close", serial), crate::motion::point(crate::motion::PANE), move |el, d| el.w(px((w + 4.) * (1. - d))))
            })
        };
        for (i, tab) in self.tabs.iter().enumerate() {
            tabs = tabs.children(closing_place(i));
            let (title, icon, location) = {
                let view = tab.view().read(cx);
                (view.title(cx), view.tab_icon(), view.location().clone())
            };
            let tab_dir = location.path().map(Path::to_path_buf);
            let shell_tab_icon = if windows_theme && !crate::settings::own_glyphs() && matches!(&location, Location::Path(_)) {
                tab_dir.as_ref().and_then(|path| {
                    // (Stephen's patch: a plain folder is Windows' plain folder picture, not its own with a preview of what is in it;
                    // a drive and a special folder (Desktop, Downloads...) keep theirs)
                    let s = path.to_string_lossy();
                    let b = s.as_bytes();
                    let drive_root = (2..=3).contains(&b.len()) && b[1] == b':';
                    // (a special folder is one with a name of its own: `is_known` says only that its name was looked up, which every folder
                    // shown is, and every tab showed its folder's own picture)
                    if drive_root || rf_win::localized::label_if_known(path).is_some() {
                        self.images.update(cx, |images, cx| images.shell_icon_ui(&s, 16, cx))
                    } else {
                        // (the shell's picture of an empty folder of the app's own, which never has anything to preview)
                        crate::icons::plain_folder().and_then(|plain| self.images.update(cx, |images, cx| images.shell_icon_ui(&plain, 16, cx)))
                    }
                })
            } else if windows_theme && matches!(&location, Location::Home) {
                // (Stephen's patch: Explorer's own Home picture, as in the sidebar)
                self.images.update(cx, |images, cx| images.shell_icon_ui(crate::icons::WINDOWS_HOME_PARSING, 16, cx))
            } else {
                None
            };
            let windows_home_tab = windows_theme && matches!(&location, Location::Home);
            let term_dir = tab_terminal.then(|| tab_terminal_dir(&location)).flatten();
            let path_title: Option<SharedString> = tab_dir.as_ref().filter(|_| tab_path).map(|d| d.display().to_string().into());
            let shown: SharedString = path_title.clone().unwrap_or_else(|| title.clone().into());
            let hint: Option<SharedString> = hints.get(i).cloned().flatten().filter(|_| path_title.is_none()).map(|h| format!("@{h}").into());
            let tab_w = if fit_names {
                let measured = match &hint {
                    Some(h) => format!("{shown}  {h}"),
                    None => shown.to_string(),
                };
                let name = window.text_system().layout_line(measured.as_str(), name_px, &[name_style.to_run(measured.len())], None).width;
                (f32::from(name) + TAB_CHROME_W + if term_dir.is_some() { TAB_TERMINAL_W } else { 0. }).clamp(TAB_MIN_W, TAB_MAX_W)
            } else {
                tab_w
            };
            let active = i == self.active;
            let drag = TabDrag { ix: i, title: title.clone().into() };
            let accent = p.accent;
            let drop_bg = p.selection;
            // Over glass the selected tab is a lens the engine draws behind the scene (the tab's rectangle made taller downwards by its
            // corner, cut flat by the strip) instead of the Fluent fill. A stable key per tab, so another selection slides the lens.
            let tab_lens = (active && self.tab_lens && !tab_claimed).then(|| crate::glass::key_of(&tab.left.entity_id().as_u64()));
            tab_claimed |= tab_lens.is_some();
            let lens_tab = tab_lens.is_some();
            let anim = self.tab_anim.as_ref().filter(|(v, _)| *v == tab.left).map(|(_, s)| *s);
            let el = h_flex()
                    .id(("tab", i))
                    .group("tab")
                    .flex_shrink_0()
                    // (the closed shape is 28 px and stands 2 px above the strip's bottom: its icon and title are then level with the
                    // tab actions button on its left, issue 168: "the tabs should have some more space to the top, so the icons ... align")
                    .h(px(if self.tab_lens { 32. } else { tab_h }))
                    .w(px(tab_w))
                    .pl_3()
                    .pr_1()
                    .gap_2()
                    .items_center()
                    // A closed shape that stands a little above the strip's bottom (issue 168: "since the base of the tab shape doesn't
                    // rest on anything, it looks strange"): nothing under the strip continues the tab, so a tab open at the bottom
                    // looked cut off. Over glass the selected tab is the engine's lens, whose shape is drawn standing on the strip.
                    .when(self.tab_lens || joined, |d| d.rounded_t(theme::RADIUS))
                    .when(!self.tab_lens && !joined, |d| d.rounded(theme::RADIUS).mb(px(2.)))
                    // (Stephen's patch) a line between two tabs, where neither is the selected one
                    .when(joined && i > 0 && i != self.active && i != self.active + 1, |d| {
                        d.relative().child(div().absolute().left(px(-2.5)).top(px(tab_h * 0.25)).h(px(tab_h * 0.5)).w(px(1.)).bg(p.divider))
                    })
                    .text_sm()
                    // while the tab moves (tabs open or close beside it, the window is resized) the scene paints the fill itself: the
                    // engine's lens would trail the tab (see glass::LensPhase)
                    .when(active && !tab_pill_wanted && (tab_lens.is_none() || crate::glass::lens_phase(self.glass_hwnd, crate::glass::SLOT_TAB) != crate::glass::LensPhase::Rest), |d| d.bg(p.tab_active))
                    .when_some(tab_lens, |d, key| {
                        d.relative().child(crate::glass::lens_probe_shaped(
                            crate::glass::SLOT_TAB,
                            key,
                            crate::glass::LensShape::Tab { radius: f32::from(theme::RADIUS) },
                        ))
                    })
                    .when(!active, |d| d.text_color(p.text_secondary).hover(|s| s.bg(p.hover)))
                    .child(match shell_tab_icon {
                        Some(image) => {
                            img(image).size(px(14.)).flex_shrink_0().into_any_element()
                        }
                        None if windows_home_tab => crate::icons::windows_home_icon(px(14.)),
                        None => Icon::new(icon).size(px(14.)).flex_shrink_0().text_color(if active { p.accent } else { p.text_secondary }).into_any_element(),
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(path_title.is_some(), |d| d.text_xs())
                            .map(|d| match hint.clone() {
                                // the name first, the telling folder after it in a lighter colour; the name gives way last
                                Some(h) => d.child(
                                    h_flex()
                                        .min_w_0()
                                        .gap_1()
                                        .child(div().min_w_0().flex_shrink_0().max_w(relative(0.7)).overflow_hidden().text_ellipsis().child(shown.clone()))
                                        .child(div().min_w_0().overflow_hidden().text_ellipsis().text_color(p.text_tertiary).child(h)),
                                ),
                                None => d.child(shown.clone()),
                            }),
                    )
                    // the folder's whole path on hover (issue 162: "I am unable to see a way to see the full path on tabs")
                    .when_some(tab_dir.clone().filter(|_| !popups_open), |d, dir| {
                        let path = dir.display().to_string();
                        d.tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(path.clone()).build(w, cx))
                    })
                    .when_some(term_dir, |d, dir| {
                        d.child(
                            div()
                                .id(("tab-term", i))
                                .size(px(22.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(theme::RADIUS_SM)
                                .text_color(if active { p.text_secondary } else { p.text_tertiary })
                                .when(!active, |d| d.invisible())
                                .when(!roomy, |d| d.hidden())
                                .group_hover("tab", |s| s.visible())
                                .hover(|s| s.bg(p.pressed).text_color(p.text))
                                .when(!popups_open, |d| {
                                    d.tooltip(|w, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(t!("Terminalde aç")).build(w, cx)
                                    })
                                })
                                .child(Icon::new(L::SquareTerminal).size(px(12.)))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |_this, _, _, cx| {
                                    let dir = dir.clone();
                                    cx.background_spawn(async move {
                                        let _ = rf_win::shell::open_terminal(&dir);
                                    })
                                    .detach();
                                })),
                        )
                    })
                    .child(
                        div()
                            .id(("tab-close", i))
                            .size(px(22.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(theme::RADIUS_SM)
                            // like Files: every tab shows its close button while there is room
                            .when(!roomy && !active, |d| d.invisible())
                            .group_hover("tab", |s| s.visible())
                            .hover(|s| s.bg(p.pressed))
                            .child(Icon::new(L::X).size(px(12.)))
                            // the press stays with the x: the tab's own press would bring the tab forward first, so closing a tab in the
                            // back showed it for a moment (#145)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab(i, window, cx);
                            })),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            // Keep the title bar from turning a tab drag into a window move.
                            cx.stop_propagation();
                            this.activate(i, window, cx)
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| this.close_tab(i, window, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| this.tab_menu(i, window, cx)),
                    )
                    // files dragged over a tab and held there switch to it (Explorer / Files)
                    .on_drag_move::<ExternalPaths>(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, window, cx| {
                        let over = ev.bounds.contains(&ev.event.position);
                        this.drag_over_tab(i, over, window, cx);
                    }))
                    .on_drag(drag, |d: &TabDrag, offset: Point<Pixels>, _, cx| {
                        TAB_DRAGGING.store(d.ix + 1, std::sync::atomic::Ordering::Relaxed);
                        TAB_GRAB.store(f32::from(offset.x).to_bits(), std::sync::atomic::Ordering::Relaxed);
                        TAB_PULL.store(0, std::sync::atomic::Ordering::Relaxed);
                        TAB_TORN.store(false, std::sync::atomic::Ordering::Relaxed);
                        cx.new(|_| d.clone())
                    })
                    // The drop marker of a tab that carries the glass lens must not change its box: the lens is measured from the box, and a
                    // 2 px left border made the pill jump and narrow while a dragged tab hovered the selected one. It gets a tint instead.
                    .drag_over::<TabDrag>(move |s, _, _, _| {
                        // (the tabs slide aside instead, Stephen's patch)
                        if TAB_LIVE.load(std::sync::atomic::Ordering::Relaxed) {
                            s
                        } else if lens_tab {
                            s.bg(accent.opacity(0.22))
                        } else {
                            s.border_l_2().border_color(accent)
                        }
                    })
                    .on_drop(cx.listener(move |this, d: &TabDrag, window, cx| {
                        // (the strip places a tab dragged in it: `tab_drag_x`; a tab pulled off is gone)
                        if this.tab_drag_x.is_some() || TAB_TORN.load(std::sync::atomic::Ordering::Relaxed) {
                            return;
                        }
                        TAB_DRAGGING.store(0, std::sync::atomic::Ordering::Relaxed);
                        this.move_tab(d.ix, i, window, cx)
                    }))
                    .when_some(tab_dir, |d, dir| {
                        d.drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                            .on_drag_move::<ExternalPaths>(crate::folder_view::drop_effect_over(dir.clone()))
                            .on_drop(move |paths: &ExternalPaths, _, cx| drop_files(paths, dir.clone(), cx))
                    });
            // (Stephen's patch) the dragged tab under the pointer, drawn above the others; the others where they slide to
            let el = match drag_state {
                Some((from, left, _)) if from == i => {
                    // (on the strip's own colour, made solid, with the tab's face over it: the tabs sliding under it do not show
                    // through; the selected one's face is the selected tab's fill)
                    let strip_face = Hsla { a: 1.0, ..p.titlebar_bg };
                    let face = if i == self.active { p.tab_active } else { p.hover };
                    let lifted = div()
                        .relative()
                        .left(px(left - base_x(i)))
                        .rounded_t(theme::RADIUS)
                        .bg(strip_face)
                        .shadow_md()
                        .child(div().absolute().inset_0().rounded_t(theme::RADIUS).bg(face))
                        .child(el);
                    tabs = tabs.child(deferred(lifted).with_priority(1));
                    continue;
                }
                Some(_) => el.relative().left(px(self.tab_shift.get(i).map_or(0., |t| t.value()))),
                None if merge_live => el.relative().left(px(self.tab_shift.get(i).map_or(0., |t| t.value()))),
                None => el,
            };
            tabs = match anim {
                // grows from a compact width to its full size, contents fading in
                Some(serial) => tabs.child(el.overflow_hidden().with_animation(
                    ("tab-open", serial),
                    crate::motion::point(std::time::Duration::from_millis(TAB_ANIM_MS)),
                    move |el, d| el.w(px(28. + (tab_w - 28.) * d)).h(px(28. + 4. * d)).opacity(0.25 + 0.75 * d),
                )),
                None => tabs.child(el),
            };
        }
        tabs = tabs.children(closing_place(self.tabs.len()));
        self.tab_lens_claimed = tab_claimed;
        // over glass the "+" sits in a round lens (a constant key: it never slides)
        let plus_lens = self.tab_lens;
        self.plus_lens_claimed = plus_lens;
        // outside the scrolling strip: always reachable
        let fluent_plus = || {
            div()
                .size(px(14.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(14.))
                .child("+")
                .into_any_element()
        };
        let new_tab_icon = if windows_theme {
            #[cfg(target_os = "windows")]
            {
                crate::icons::windows_theme_icon_glyph(L::Plus)
                    .map(|glyph| crate::icons::windows_theme_glyph(glyph, px(14.)))
                    .unwrap_or_else(fluent_plus)
            }
            #[cfg(not(target_os = "windows"))]
            {
                fluent_plus()
            }
        } else {
            Icon::new(L::Plus).size(px(14.)).into_any_element()
        };
        let new_tab = div()
            .id("new-tab")
            .flex_shrink_0()
            .ml_1()
            .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Yeni sekme  (Ctrl+T)")).build(w, cx))
            .size(px(28.))
            // (level with the tabs and the tab actions button in both looks: issue 168)
            .mb(px(2.))
            .flex()
            .items_center()
            .justify_center()
            .when(!plus_lens, |d| d.rounded(theme::RADIUS_SM))
            .when(plus_lens, |d| {
                d.relative().rounded_full().child(crate::glass::lens_probe_shaped(
                    crate::glass::SLOT_NEW_TAB,
                    crate::glass::key_of("new-tab"),
                    crate::glass::LensShape::Circle,
                ))
            })
            .when(
                plus_lens && crate::glass::lens_phase(self.glass_hwnd, crate::glass::SLOT_NEW_TAB) != crate::glass::LensPhase::Rest,
                |d| d.bg(p.tab_active),
            )
            .text_color(p.text_secondary)
            .hover(|s| s.bg(p.hover))
            .child(new_tab_icon)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| this.open_new_tab(window, cx)));
        // after the new tab has grown, the next "+" slides out from behind it
        let new_tab: AnyElement = match self.tab_anim.as_ref().map(|(_, s)| *s) {
            Some(serial) => {
                let total = (TAB_ANIM_MS + PLUS_ANIM_MS) as f32;
                let start = TAB_ANIM_MS as f32 / total;
                new_tab
                    .relative()
                    .with_animation(
                        ("plus-in", serial),
                        Animation::new(std::time::Duration::from_millis(TAB_ANIM_MS + PLUS_ANIM_MS)),
                        move |el, d| {
                            let t = ((d - start) / (1. - start)).clamp(0., 1.);
                            let e = ease_out_quint()(t);
                            el.left(px(-26. * (1. - e))).opacity(e)
                        },
                    )
                    .into_any_element()
            }
            None => new_tab.into_any_element(),
        };

        TitleBar::new()
            .h(theme::titlebar_h())
            .bg(p.titlebar_bg)
            .border_color(gpui_kit::transparent_black())
            // (Stephen's patch: the component's 1 px line under the strip showed the black strip between the selected tab and the
            // address row; with the tab joined to the row there is no line)
            .when(theme::joined_tabs(p), |d| d.border_b_0())
            .child(
                h_flex()
                    .h_full()
                    // explicit width: the component's title bar never shrinks its content, so
                    // many tabs would push the window buttons off-screen (min/max/close ~140 px)
                    .w(px((self.viewport_w - 150.).max(200.)))
                    .min_w_0()
                    .overflow_hidden()
                    .items_end()
                    .child(
                        // sidebar toggle in the corner (Files has the pane button here, no app name)
                        // centered over the Back button below (title bar pads 12 px, the nav row 8 px)
                        h_flex().flex_shrink_0().w(px(TITLEBAR_LEAD)).h_full().items_end().child(
                            div()
                                .id("tab-actions")
                                .ml(px(-2.))
                                .mb(px(2.))
                                .size(px(28.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(theme::RADIUS_SM)
                                .text_color(p.text_secondary)
                                .hover(|s| s.bg(p.hover))
                                .when(!popups_open, |d| d.tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Sekme eylemleri")).build(w, cx)))
                                .child(Icon::new(if self.compact.is_some() { L::PictureInPicture2 } else { L::Menu }).size(px(16.)))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if !crate::fluent_menu::toggle_closes("tab-actions", window, cx) {
                                        this.tab_actions_menu(window, cx);
                                        crate::fluent_menu::opened_from("tab-actions");
                                    }
                                })),
                        ),
                    )
                    .children(session_label)
                    .child(tabs)
                    .child(new_tab),
            )
    }

    /// Live pane resize; the width is kept in settings (written with the next session save).
    fn set_pane_width(&mut self, sidebar: bool, w: f32, cx: &mut Context<Self>) {
        if sidebar {
            let rail = if self.sidebar_rail { w < RAIL_SNAP + 30. } else { w < RAIL_SNAP };
            if rail != self.sidebar_rail {
                self.sidebar_rail = rail;
                if self.picker.is_none() {
                    cx.update_global::<crate::settings::Settings, _>(|s, _| s.sidebar_rail = rail);
                }
                cx.notify();
            }
            if rail {
                return;
            }
        }
        let w = if sidebar {
            w.clamp(SIDEBAR_MIN, SIDEBAR_MAX)
        } else {
            // (the list keeps its minimum width beside the pane and the sidebar)
            let side = if !self.sidebar_open { 0. } else if self.sidebar_rail { RAIL_W } else { self.sidebar_w };
            let room = (self.viewport_w - side - rf_core::previewpane::LIST_MIN_W).max(PREVIEW_MIN);
            w.clamp(PREVIEW_MIN, room.min(PREVIEW_MAX))
        };
        let cur = if sidebar { &mut self.sidebar_w } else { &mut self.preview_w };
        if (*cur - w).abs() < 0.5 {
            return;
        }
        *cur = w;
        let explorer_width = self.sidebar_width_explorer_mode;
        cx.update_global::<crate::settings::Settings, _>(|s, _| {
            if sidebar {
                if explorer_width {
                    s.explorer_sidebar_width = Some(w);
                } else {
                    s.sidebar_width = w;
                }
            } else {
                s.preview_width = w;
            }
        });
        // write once the drag has settled
        self._width_save = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(400)).await;
            let _ = cx.update(|cx| {
                let snapshot = cx.global::<crate::settings::Settings>().clone();
                std::thread::spawn(move || snapshot.save());
            });
        }));
        cx.notify();
    }

    /// The pin list as it is right now: the user's list from settings (updated synchronously),
    /// else the defaults shown by `Places`. `Places` itself refreshes asynchronously, so reading it
    /// right after a change would undo that change.
    fn current_pins(&self, cx: &App) -> Vec<PathBuf> {
        cx.global::<crate::settings::Settings>()
            .pinned
            .clone()
            .unwrap_or_else(|| self.places.read(cx).pinned.iter().map(|f| f.path.clone()).collect())
    }

    /// Reorders pinned entries (drag & drop in the sidebar); persisted as the user's pin list.
    /// By path, not index: the drawn list may still show the order from before a previous drag.
    fn move_pin(&mut self, from: &Path, to: &Path, cx: &mut Context<Self>) {
        let mut list = self.current_pins(cx);
        let (Some(from), Some(to)) = (list.iter().position(|p| p == from), list.iter().position(|p| p == to)) else {
            return;
        };
        if from == to {
            return;
        }
        let item = list.remove(from);
        list.insert(to, item);
        crate::settings::update(cx, |s| s.pinned = Some(list));
        self.places.update(cx, |p, cx| p.refresh(cx));
    }

    fn confirm_unpin(
        &mut self,
        path: PathBuf,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let me = cx.entity().downgrade();
        let message = format!("{title}\n\n{}", t!("Bu öğeyi sabitlenenlerden kaldırmak istiyor musunuz?"));
        crate::prompt::show(
            t!("Emin misiniz?"),
            Some(message),
            None,
            vec![
                crate::prompt::Button::new(
                    t!("Tamam"),
                    crate::prompt::Kind::Primary,
                    move |_, _, cx| {
                        let _ = me.update(cx, |ws, cx| ws.set_pinned(path.clone(), false, cx));
                        Ok(())
                    },
                ),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    /// Right-click on a sidebar folder/drive: the Explorer menu (eject, properties, format…)
    /// plus open in new tab/window and pin/unpin.
    fn sidebar_menu(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let shift = unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT.0 as i32) < 0
        };
        self.sidebar_menu_at(path, shift, window.mouse_position(), window, cx);
    }

    /// Stephen's patch: the menu of a phone or camera's row in the sidebar.
    fn device_menu(&mut self, key: String, name: String, place: Location, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{Item, Menu, MenuIcon};
        let me = cx.entity().downgrade();
        let (open, tab) = (place.clone(), place);
        let (me_open, me_tab) = (me.clone(), me);
        let items = vec![
            Item::action(t!("Aç"), MenuIcon::Lucide(L::SquareArrowOutUpRight), move |w, cx| {
                let place = open.clone();
                let _ = me_open.update(cx, |ws, cx| ws.navigate(place, w, cx));
            }),
            Item::action(t!("Yeni sekmede aç"), MenuIcon::Lucide(L::SquarePlus), move |w, cx| {
                let place = tab.clone();
                let _ = me_tab.update(cx, |ws, cx| ws.open_tab(place, w, cx));
            }),
            Item::Separator,
            hide_device_item(key, name),
        ];
        crate::fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    /// The sidebar's folder menu at `at`; `classic`: Windows' own menu (extended verbs) instead of ours.
    fn sidebar_menu_at(&mut self, path: PathBuf, classic: bool, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{Item, Menu, MenuIcon, Sub};
        if classic {
            // the classic Explorer menu, extended verbs included
            let p2 = path.clone();
            rf_win::sta::run(move |owner| {
                let mut pt = windows::Win32::Foundation::POINT::default();
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
                }
                if let Err(e) = rf_win::ctxmenu::show_for_one(owner, &p2, (pt.x, pt.y), true, &[]) {
                    log::warn!("sidebar menu: {e:#}");
                }
            });
            return;
        }
        let me = cx.entity().downgrade();
        let is_pinned = self.current_pins(cx).contains(&path);
        let root = path.parent().is_none();
        let with = |f: fn(&mut Workspace, PathBuf, &mut Window, &mut Context<Workspace>)| {
            let (me, path) = (me.clone(), path.clone());
            move |w: &mut Window, cx: &mut App| {
                let p = path.clone();
                let _ = me.update(cx, |ws, cx| f(ws, p, w, cx));
            }
        };
        // (Stephen's patch: in the Windows look "Open in Terminal" has the terminal's own icon, as Windows' menu does)
        let terminal_icon = cx
            .global::<crate::settings::Settings>()
            .windows_file_explorer_theme
            .then(|| self.images.update(cx, |images, cx| crate::app_icon::terminal_menu_icon(images, cx)))
            .flatten()
            .map_or(MenuIcon::Lucide(L::SquareTerminal), MenuIcon::Image);
        let mut items = vec![
            Item::action(t!("Aç"), MenuIcon::Lucide(L::SquareArrowOutUpRight), with(|ws, p, w, cx| ws.navigate(Location::Path(p), w, cx))),
            Item::action(t!("Yeni sekmede aç"), MenuIcon::Lucide(L::SquarePlus), with(|ws, p, w, cx| {
                let keep = ws.active;
                ws.open_tab(Location::Path(p), w, cx);
                if !cx.global::<crate::settings::Settings>().focus_new_tab {
                    ws.activate(keep, w, cx);
                }
            })),
            Item::action(t!("Yeni pencerede aç"), MenuIcon::Lucide(L::AppWindow), with(|_, p, w, cx| {
                let mut b = w.bounds();
                b.origin.x += px(36.);
                b.origin.y += px(36.);
                cx.defer(move |cx| crate::open_main_window(Some(Location::Path(p)), None, Some(WindowBounds::Windowed(b)), cx));
            })),
            Item::Separator,
            if is_pinned {
                Item::action(t!("Kenar çubuğundan kaldır"), MenuIcon::Lucide(L::PinOff), with(|ws, p, _, cx| ws.set_pinned(p, false, cx)))
            } else {
                Item::action(t!("Kenar çubuğuna sabitle"), MenuIcon::Lucide(L::Pin), with(|ws, p, _, cx| ws.set_pinned(p, true, cx)))
            },
        ];
        // a folder of the user's own in the Drives section (issue 408); a drive is there already
        if !root {
            let listed = cx.global::<crate::settings::Settings>().drive_places.contains(&path);
            let label = if listed { t!("Sürücüler bölümünden kaldır") } else { t!("Sürücüler bölümüne ekle") };
            items.push(Item::action(label, MenuIcon::Lucide(L::HardDrive), with(|_, p, _, cx| crate::places::toggle_drive_place(p, cx))));
        }
        if !root && cx.global::<crate::settings::Settings>().menu.tags && !cx.global::<crate::tags::Tags>().0.defs.is_empty() {
            items.push(Item::sub(t!("Etiketler"), MenuIcon::Lucide(L::Tag), crate::tags::menu_items(std::slice::from_ref(&path), cx)));
        }
        items.extend([
            Item::action(t!("Yolu kopyala"), MenuIcon::Lucide(L::ClipboardCopy), with(|_, p, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(p.display().to_string()))
            })),
            Item::action(t!("Terminalde aç"), terminal_icon, with(|_, p, _, _| {
                std::thread::spawn(move || {
                    let _ = rf_win::shell::open_terminal(&p);
                });
            })),
            // our Properties window (a drive gets its own page there)
            Item::action(t!("Özellikler"), MenuIcon::Lucide(L::Wrench), with(|ws, p, _, cx| {
                crate::properties_view::open(vec![p], ws.images.clone(), cx);
            }))
            .hint("Alt+Enter"),
            Item::Separator,
            Item::Sub { label: t!("Diğer seçenekleri göster").into(), icon: MenuIcon::Lucide(L::Ellipsis), items: Sub::Pending { key: "more", fallback: None }, click: None },
        ]);
        // (Stephen's patch: a device of the Devices section goes by its own list: it comes back from Settings > Sidebar)
        let device = self
            .places
            .read(cx)
            .cloud
            .iter()
            .find(|c| c.path == path && (crate::places::is_cross_device(&c.path) || crate::places::is_wsl(&c.path)))
            .map(|c| (c.path.to_string_lossy().into_owned(), c.title.clone()));
        if let Some((key, name)) = device {
            let at = items.len() - 2;
            items.insert(at, hide_device_item(key, name));
        } else if self.places.read(cx).cloud.iter().any(|c| c.path == path) {
            // a cloud place can be taken off the sidebar on its own (it comes back from Settings > Files and folders)
            let at = items.len() - 2;
            let key = path.to_string_lossy().into_owned();
            items.insert(
                at,
                Item::action(t!("Bu konumu gizle"), MenuIcon::Lucide(L::EyeOff), move |_, cx| {
                    let key = key.clone();
                    crate::settings::update(cx, move |s| {
                        if !s.hidden_places.iter().any(|h| h.eq_ignore_ascii_case(&key)) {
                            s.hidden_places.push(key);
                        }
                    })
                }),
            );
        }
        // a drive can be taken off the lists of places (it comes back from Settings > Files and folders)
        if let Some(letter) = crate::settings_view::drive_letter(&path) {
            let at = items.len() - 2;
            items.insert(
                at,
                Item::action(t!("Bu sürücüyü gizle"), MenuIcon::Lucide(L::EyeOff), move |_, cx| crate::settings::update(cx, move |s| crate::settings_view::set_drive_hidden(s, letter, true))),
            );
        }
        // the row of quick buttons the file list's menu has (issue 53: "Can't do basic functions like copy, cut, delete, rename for
        // the folders at the left pane"). A drive's root can be pasted into, not cut, renamed or deleted.
        let quick = {
            use crate::fluent_menu::Quick;
            let clip = |kind: rf_win::fileops::Transfer| {
                let p = path.clone();
                move |_: &mut Window, _: &mut App| {
                    let p = p.clone();
                    rf_win::sta::run(move |owner| {
                        if let Err(e) = rf_win::clipboard::set_files(owner, &[p], kind) {
                            log::warn!("clipboard: {e:#}");
                        }
                    });
                }
            };
            vec![
                Quick::new(L::Scissors, t!("Kes  (Ctrl+X)"), !root, clip(rf_win::fileops::Transfer::Move)),
                Quick::new(L::Copy, t!("Kopyala  (Ctrl+C)"), true, clip(rf_win::fileops::Transfer::Copy)),
                Quick::new(L::ClipboardPaste, t!("Yapıştır  (Ctrl+V)"), rf_win::clipboard::can_paste(), with(|ws, p, w, cx| {
                    ws.active_tab().clone().update(cx, |v, cx| v.paste_to(p, w, cx))
                })),
                Quick::new(L::TextCursorInput, t!("Yeniden adlandır  (F2)"), !root, with(|ws, p, w, cx| ws.rename_place(p, w, cx))),
                Quick::new(
                    L::Share2,
                    t!("Paylaş"),
                    true,
                    with(|_, p, w, cx| {
                        crate::share::open(crate::look::window::hwnd_of(w), vec![p], cx);
                    }),
                ),
                Quick::new(L::Trash, t!("Sil  (Del)"), !root, with(|ws, p, w, cx| {
                    ws.active_tab().clone().update(cx, |v, cx| v.delete_paths(vec![p], false, w, cx))
                })),
                Quick::new(
                    L::Wrench,
                    t!("Özellikler  (Alt+Enter)"),
                    true,
                    with(|ws, p, _, cx| {
                        crate::properties_view::open(vec![p], ws.images.clone(), cx)
                    }),
                ),
            ]
        };
        // (Stephen's patch: in the Windows look the row has no Share and no Properties, as the file list's menu; Properties is a row
        // of the menu itself)
        let quick: Vec<crate::fluent_menu::Quick> = if cx.global::<crate::settings::Settings>().windows_file_explorer_theme {
            quick.into_iter().filter(|q| !matches!(q.icon, L::Share2 | L::Wrench)).collect()
        } else {
            quick
        };
        let menu = if cx.global::<crate::settings::Settings>().windows_file_explorer_theme {
            crate::fluent_menu::show_context_original_icons(Menu { quick, items }, at, window, cx)
        } else {
            crate::fluent_menu::show(Menu { quick, items }, at, window, cx)
        };
        let view = self.active_tab().downgrade();
        crate::ctx_menu::load_shell_more(menu.downgrade(), rf_win::ctxmenu::ShellTarget::One(path), view, cx);
    }

    /// Renames a folder of the sidebar or the folder tree (its menu's Rename, issue 53): asks the new name, renames it off the
    /// interface's thread, and keeps what pointed at it (a pin, its tags, a tab inside it) pointing at it.
    fn rename_place(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else { return };
        let me = cx.entity().downgrade();
        crate::prompt::show(
            t!("Yeniden adlandır"),
            None,
            Some((old.clone(), String::new())),
            vec![
                crate::prompt::Button::new(t!("Yeniden adlandır"), crate::prompt::Kind::Primary, move |text, _, cx| {
                    let name = text.unwrap_or_default().trim().to_string();
                    // (as in the list's own rename: tidied when the setting is on, issue 370)
                    let name = if cx.global::<crate::settings::Settings>().fix_name_characters { rf_core::rename::tidy_name(&name) } else { name };
                    const INVALID: &[char] = &['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
                    if name.is_empty() || name.contains(INVALID) || name.ends_with('.') {
                        return Err(t!("Dosya adı şu karakterleri içeremez: \\ / : * ? \" < > | ve nokta ile bitemez.").to_string());
                    }
                    if name == old {
                        return Ok(());
                    }
                    let to = path.with_file_name(&name);
                    let case_only = name.to_lowercase() == old.to_lowercase();
                    if !case_only && std::fs::symlink_metadata(&to).is_ok() {
                        return Err(t!("Bu adda bir öğe zaten var. Başka bir ad deneyin.").to_string());
                    }
                    let (from, me) = (path.clone(), me.clone());
                    let done = cx.background_spawn({
                        let (from, name) = (from.clone(), name.clone());
                        async move { rf_win::fileops::rename(&from, &name) }
                    });
                    cx.spawn(async move |cx| match done.await {
                        Ok(true) => {
                            let _ = cx.update(|cx| {
                                crate::undo::push(crate::undo::UndoOp::Renamed { from: from.clone(), to: to.clone() });
                                crate::tags::update(cx, |t| t.moved(&from, &to));
                                let _ = me.update(cx, |ws, cx| ws.place_renamed(&from, &to, cx));
                            });
                        }
                        Ok(false) => {}
                        Err(e) => log::warn!("rename: {e:#}"),
                    })
                    .detach();
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    /// After a sidebar folder was renamed: its pin follows it, and so does every tab that showed it or a folder inside it.
    fn place_renamed(&mut self, from: &std::path::Path, to: &std::path::Path, cx: &mut Context<Self>) {
        let pins = self.current_pins(cx);
        if let Some(list) = crate::places::pins_after(&pins, from, Some(to)) {
            crate::settings::update(cx, |s| s.pinned = Some(list));
        }
        self.places.update(cx, |p, cx| p.refresh(cx));
        for t in &self.tabs {
            for v in std::iter::once(&t.left).chain(t.right.as_ref()) {
                let moved = match v.read(cx).location() {
                    Location::Path(p) => p.strip_prefix(from).ok().map(|rest| to.join(rest)),
                    _ => None,
                };
                if let Some(now) = moved {
                    v.update(cx, |v, cx| v.navigate(Location::Path(now), cx));
                }
            }
        }
    }

    /// Folders dropped on the sidebar's pin area get pinned (files are ignored, as in Explorer).
    fn pin_dropped(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        self.sidebar_ext_drag = false;
        let dirs: Vec<PathBuf> = paths.paths().iter().filter(|p| p.is_dir()).cloned().collect();
        if dirs.is_empty() {
            return;
        }
        let mut list = self.current_pins(cx);
        for d in dirs {
            if !list.contains(&d) {
                list.push(d);
            }
        }
        crate::settings::update(cx, |s| s.pinned = Some(list));
        self.places.update(cx, |p, cx| p.refresh(cx));
    }

    fn set_pinned(&mut self, path: PathBuf, pin: bool, cx: &mut Context<Self>) {
        let mut list = self.current_pins(cx);
        if !pin {
            list.retain(|p| *p != path);
        } else if !list.contains(&path) {
            list.push(path);
        }
        crate::settings::update(cx, |s| s.pinned = Some(list));
        self.places.update(cx, |p, cx| p.refresh(cx));
    }

    /// Moves tab `ix` into a new window (tab dragged onto the content area).
    /// Stephen's patch: while a tab is dragged, the button's release is looked for on its own (Windows takes a drag that leaves the
    /// window, and the app hears nothing more of it): let go outside the window, the tab is pulled off into a window of its own.
    fn watch_tab_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // (a drag that already holds a window, torn off or of one tab, is watched by the window it began in: the new window under the
        // pointer hears the same drag and must not start moving itself as well, which made it shake between two places)
        if self.tab_drag_watch.is_some() || TAB_TORN.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let hwnd = crate::look::window::hwnd_of(window);
        let scale = window.scale_factor();
        // (pulled this far from the tab strip, above or below it, or out of the window: the tab comes off, as in File Explorer)
        let strip_h = f32::from(theme::titlebar_h());
        // (a window of one tab: the tab drags the window itself)
        let single = self.tabs.len() == 1 && self.picker.is_none();
        TAB_TORN.store(false, std::sync::atomic::Ordering::Relaxed);
        self.tab_drag_watch = Some(cx.spawn_in(window, async move |this, cx| {
            use windows::Win32::Foundation::{HWND, POINT, RECT};
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
            use windows::Win32::UI::WindowsAndMessaging::{
                GetCursorPos, GetWindowRect, IsZoomed, SW_RESTORE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, ShowWindow,
            };
            // the window that follows the pointer (a torn-off tab's new one, or this one when it has one tab), and where it is held
            let mut torn: Option<(isize, i32, i32)> = None;
            let mut last_pt = (0, 0);
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(8)).await;
                let down = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0;
                let mut pt = POINT::default();
                let mut r = RECT::default();
                let ok = unsafe { GetCursorPos(&mut pt).is_ok() && GetWindowRect(HWND(hwnd as *mut _), &mut r).is_ok() };
                if ok {
                    last_pt = (pt.x, pt.y);
                }
                if single && torn.is_none() {
                    if !down || !ok {
                        TAB_DRAGGING.store(0, std::sync::atomic::Ordering::Relaxed);
                        let _ = this.update_in(cx, |ws, _, cx| {
                            ws.tab_drag_x = None;
                            ws.tab_drag_watch = None;
                            cx.notify();
                        });
                        break;
                    }
                    // (a maximized window comes down to its own size under the pointer first, as a title bar's drag does)
                    let (mut gx, mut gy) = (pt.x - r.left, pt.y - r.top);
                    unsafe {
                        if IsZoomed(HWND(hwnd as *mut _)).as_bool() {
                            let _ = ShowWindow(HWND(hwnd as *mut _), SW_RESTORE);
                            (gx, gy) = ((crate::TEAR_GRAB.0 * scale) as i32, (crate::TEAR_GRAB.1 * scale) as i32);
                        }
                    }
                    TAB_DRAGGING.store(0, std::sync::atomic::Ordering::Relaxed);
                    TAB_TORN.store(true, std::sync::atomic::Ordering::Relaxed);
                    let _ = this.update_in(cx, |ws, _, cx| {
                        ws.tab_drag_x = None;
                        cx.notify();
                    });
                    torn = Some((hwnd, gx, gy));
                    continue;
                }
                if let Some((new, gx, gy)) = torn {
                    // the window follows the pointer while the button is held, then it stays where it was let go: unless that is
                    // over another window's tabs, which its tab then joins
                    if down && ok {
                        unsafe {
                            let _ = SetWindowPos(HWND(new as *mut _), None, pt.x - gx, pt.y - gy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                        }
                        // (over another window's tabs it shrinks to its tab and they make room: `merge_hover_tick`)
                        let at = (pt.x, pt.y);
                        let _ = this.update_in(cx, |_, _, cx| cx.defer(move |cx| merge_hover_tick(new, at, cx)));
                        continue;
                    }
                    let _ = this.update_in(cx, |ws, _, cx| {
                        ws.tab_drag_watch = None;
                        cx.notify();
                        cx.defer(move |cx| merge_dragged_window(new, last_pt, cx));
                    });
                    break;
                }
                let strip_bottom = r.top as f32 + (strip_h + 56.0) * scale;
                let pulled = f32::from_bits(TAB_PULL.load(std::sync::atomic::Ordering::Relaxed)) > TAB_PULL_OFF;
                let away = ok
                    && (pulled || pt.x < r.left || pt.x >= r.right || (pt.y as f32) > strip_bottom || (pt.y as f32) < r.top as f32 - 24.0 * scale);
                if down && !away {
                    continue;
                }
                let ix = TAB_DRAGGING.load(std::sync::atomic::Ordering::Relaxed);
                let new = this
                    .update_in(cx, |ws, window, cx| {
                        let mut new = None;
                        if away && ix > 0 && ws.tabs.len() > 1 {
                            TAB_DRAGGING.store(0, std::sync::atomic::Ordering::Relaxed);
                            TAB_TORN.store(true, std::sync::atomic::Ordering::Relaxed);
                            TAB_PULL.store(0, std::sync::atomic::Ordering::Relaxed);
                            let at = point(px(pt.x as f32 / scale), px(pt.y as f32 / scale));
                            new = ws.tear_off(ix - 1, at, window, cx);
                        }
                        ws.tab_drag_x = None;
                        for t in ws.tab_shift.iter_mut() {
                            t.jump(0.);
                        }
                        if !down {
                            TAB_DRAGGING.store(0, std::sync::atomic::Ordering::Relaxed);
                            ws.tab_drag_watch = None;
                            // (let go at once as it came off: over another window's tabs it joins them)
                            if let Some(h) = new {
                                cx.defer(move |cx| merge_dragged_window(h, last_pt, cx));
                            }
                        }
                        cx.notify();
                        new
                    })
                    .ok()
                    .flatten();
                if !down {
                    break;
                }
                match new {
                    Some(h) => torn = Some((h, (crate::TEAR_GRAB.0 * scale) as i32, (crate::TEAR_GRAB.1 * scale) as i32)),
                    // (the last tab of a window does not come off: the drag goes on as it was)
                    None => continue,
                }
            }
        }));
    }

    /// Stephen's patch: a tab let go outside the window: it leaves this window and becomes one of its own where it was let go, growing
    /// out from the tab (`crate::tear_off_window`). The last tab of a window stays.
    fn tear_off(&mut self, ix: usize, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Option<isize> {
        if self.tabs.len() < 2 || ix >= self.tabs.len() {
            return None;
        }
        let loc = self.tabs[ix].left.read(cx).location().clone();
        let full = window.bounds().size;
        self.close_tab(ix, window, cx);
        crate::tear_off_window(loc, at, full, cx)
    }

    fn detach_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 || ix >= self.tabs.len() {
            return;
        }
        let loc = self.tabs[ix].left.read(cx).location().clone();
        self.close_tab(ix, window, cx);
        let mut b = window.bounds();
        b.origin.x += px(48.);
        b.origin.y += px(48.);
        cx.defer(move |cx| crate::open_main_window(Some(loc), None, Some(WindowBounds::Windowed(b)), cx));
    }

    /// Right-click on Back/Forward: the history as a menu.
    fn show_history_menu(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.active_tab().clone();
        let titles: Vec<String> = {
            let v = tab.read(cx);
            let it: Box<dyn Iterator<Item = &Location>> =
                if back { Box::new(v.history.back_entries()) } else { Box::new(v.history.forward_entries()) };
            it.take(16)
                .map(|l| match l {
                    Location::Path(p) => p.to_string_lossy().into_owned(),
                    Location::DiskUsage(p) => crate::disk_usage::title(p),
                    other => crate::i18n::td(&other.title()),
                })
                .collect()
        };
        if titles.is_empty() {
            return;
        }
        use crate::fluent_menu::{Item, Menu, MenuIcon};
        let weak = tab.downgrade();
        let items: Vec<Item> = titles
            .into_iter()
            .enumerate()
            .map(|(i, t)| {
                let weak = weak.clone();
                Item::action(t, MenuIcon::Lucide(L::Folder), move |_, cx| {
                    let _ = weak.update(cx, |v, cx| v.jump(back, i + 1, cx));
                })
            })
            .collect();
        crate::fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    fn nav_button(
        &self,
        id: &'static str,
        icon: L,
        enabled: bool,
        p: &Palette,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        #[cfg(target_os = "windows")]
        let windows_nav_icon = cx
            .global::<crate::settings::Settings>()
            .windows_file_explorer_theme
            .then(|| crate::icons::windows_theme_icon_glyph(icon))
            .flatten()
            .map(|glyph| crate::icons::windows_theme_glyph(glyph, px(16.)));
        #[cfg(not(target_os = "windows"))]
        let windows_nav_icon = None;
        div()
            .id(id)
            .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tooltip_text(id)).build(w, cx))
            .size(px(32.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .text_color(if enabled { p.text } else { p.text_tertiary })
            .when(enabled, |d| {
                d.hover(|s| s.bg(p.hover))
                    .active(|s| s.bg(p.pressed))
                    .on_click(cx.listener(move |this, _, window, cx| f(this, window, cx)))
            })
            .child(windows_nav_icon.unwrap_or_else(|| Icon::new(icon).size(px(16.)).into_any_element()))
            .into_any_element()
    }

    /// Navigation row: back / forward / up / refresh, the Omnibar (one box for path, search and
    /// commands, like Files) and the Status Center button.
    fn render_toolbar(&mut self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let popups_open = self.popups_open(cx);
        let explorer_look = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let tab = self.active_tab().read(cx);
        let can_back = tab.history.can_back();
        let can_fwd = tab.history.can_forward();
        let loc = tab.location().clone();
        let can_up = loc.parent().is_some();
        // The Omnibar shows the search box only while it is being typed in; afterwards the path
        // comes back and a small chip keeps the active query visible (and clearable).
        // (Stephen's patch: in the Windows look the search has its own box, right of the address bar)
        let searching = self.search_mode && !explorer_look;
        let live_query = if explorer_look { String::new() } else { self.search.read(cx).value().to_string() };
        let active_query: Option<String> = match &loc {
            Location::Search { query, .. } if !explorer_look => Some(query.clone()),
            _ => (!live_query.is_empty()).then_some(live_query),
        };

        let suggestions = if searching { self.render_search_history(p, cx) } else { self.render_suggestions(p, cx) };
        let field: AnyElement = if searching {
            Input::new(&self.search).appearance(false).cleanable(true).into_any_element()
        } else if self.editing_address {
            Input::new(&self.address).appearance(false).into_any_element()
        } else {
            self.render_breadcrumb(&loc, p, cx).into_any_element()
        };
        let focused = self.editing_address || searching;
        let chip = active_query.filter(|_| !searching).map(|q| {
            h_flex()
                .id("search-chip")
                .flex_shrink_0()
                .max_w(px(220.))
                .h(px(24.))
                .pl_2()
                .gap_1()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .bg(p.selection)
                .text_xs()
                .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Aramayı düzenle")).build(w, cx))
                .child(Icon::new(L::Search).size(px(12.)).text_color(p.accent))
                .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(q))
                .child(
                    div()
                        .id("search-chip-x")
                        .size(px(22.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover(|s| s.bg(p.hover))
                        .child(Icon::new(L::X).size(px(11.)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, window, cx| this.exit_search(window, cx))),
                )
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, window, cx| this.enter_search(window, cx)))
        });
        let mode_btn = |id: &'static str, icon: L, on: bool, tip: &'static str, cx: &mut Context<Self>, f: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            div()
                .id(id)
                .size(px(28.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::RADIUS_SM)
                .text_color(if on { p.accent } else { p.text_secondary })
                .when(on, |d| d.bg(p.selection))
                .hover(|s| s.bg(p.hover))
                .when(!popups_open, |d| d.tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(crate::i18n::t(tip)).build(w, cx)))
                .child(Icon::new(icon).size(px(15.)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| f(this, window, cx)))
        };
        let omnibar = h_flex()
            .id("omnibar")
            .flex_1()
            .min_w(px(160.))
            .h(px(if explorer_look { 40. } else { 36. }))
            .mx_1()
            .pl_2()
            .pr_1()
            .gap_1()
            .items_center()
            .when(explorer_look, |d| d.rounded(theme::RADIUS))
            .when(!explorer_look, |d| d.rounded_full())
            // (Stephen's patch: on Acrylic the box is the tab strip's darker surface, not the file list's)
            .bg(if explorer_look && crate::settings::acrylic_backdrop() { p.titlebar_bg } else { p.content_bg })
            .border_1()
            .border_color(if focused { p.accent } else { p.border })
            .relative()
            .capture_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                if explorer_look {
                    if this.editing_address {
                        crate::rtl::handle_key_down(&this.address, ev, cx);
                    }
                    this.address_key(ev, window, cx);
                    return;
                }
                if this.search_mode && ev.keystroke.key == "escape" {
                    this.exit_search(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if this.search_mode {
                    crate::rtl::handle_key_down(&this.search, ev, cx);
                } else if this.editing_address {
                    crate::rtl::handle_key_down(&this.address, ev, cx);
                }
                if !this.search_mode {
                    this.address_key(ev, window, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &gpui_kit::component::input::IndentInline, window, cx| this.accept_suggestion(window, cx)))
            .on_action(cx.listener(|this, _: &gpui_kit::component::input::OutdentInline, window, cx| {
                if this.editing_address {
                    this.cycle_focus(false, window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .when(searching, |d| d.child(Icon::new(L::Search).size(px(14.)).text_color(p.text_secondary)))
            .child(div().flex_1().min_w_0().overflow_hidden().child(field))
            .children(suggestions)
            .children(chip)
            .child(div().w(px(1.)).h(px(18.)).mx_1().bg(p.divider))
            .child(mode_btn("omni-cmd", L::SquareChevronRight, self.palette.is_some(), "Komut paleti  (Ctrl+Shift+P)", cx, |this, window, cx| {
                this.toggle_command_palette(window, cx)
            }))
            .when(!explorer_look, |d| d.child(mode_btn("omni-search", L::Search, searching, "Ara  (Ctrl+F)", cx, |this, window, cx| this.enter_search(window, cx))))
            .on_click(cx.listener(move |this, _, window, cx| {
                if !this.editing_address && (explorer_look || !this.search_mode) {
                    this.begin_address_edit(window, cx);
                }
            }));
        let search_box = explorer_look.then(|| self.render_search_box(p, cx));

        // (Stephen's patch) with the selected tab joined to the row, the row is laid as the tab is: the tab strip's surface and the
        // row's over it, so that the two are the same colour over a see-through backdrop
        let joined = explorer_look && theme::joined_tabs(p);
        h_flex()
            .h(px(theme::address_row_h(explorer_look)))
            .when(explorer_look && !joined, |d| d.bg(p.address_bg))
            .when(joined, |d| d.relative().bg(p.titlebar_bg).child(div().absolute().inset_0().bg(p.address_bg)))
            .px_2()
            .gap(if explorer_look { px(16.) } else { px(4.) })
            .items_center()
            .child(
                div()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Right, cx.listener(|this, _, window, cx| this.show_history_menu(true, window, cx)))
                    .child(self.nav_button("back", L::ArrowLeft, can_back, p, cx, |this, _, cx| this.with_tab(cx, |v, cx| v.back(cx)))),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Right, cx.listener(|this, _, window, cx| this.show_history_menu(false, window, cx)))
                    .child(self.nav_button("fwd", L::ArrowRight, can_fwd, p, cx, |this, _, cx| this.with_tab(cx, |v, cx| v.forward(cx)))),
            )
            .child(self.nav_button("up", L::ArrowUp, can_up, p, cx, |this, _, cx| this.with_tab(cx, |v, cx| v.up(cx))))
            .child(self.nav_button("refresh", L::RotateCw, true, p, cx, |this, _, cx| this.with_tab(cx, |v, cx| v.refresh(cx))))
            .child(omnibar)
            .children(search_box)
            .child(crate::status_center::render_button(&self.ops, p, cx))
            // Settings as a button of its own (in place of the sidebar's row, when asked for): beside the Status Center, in the row
            // that every page has. On the command bar it was gone wherever the bar is not drawn (Home, the Recycle Bin, Settings
            // itself) and with the bar switched off, and the sidebar's row was gone too (issue 399).
            .when(cx.global::<crate::settings::Settings>().toolbar_extra.iter().any(|k| k == "settings"), |d| {
                d.child(self.nav_button("settings", L::Settings, true, p, cx, |this, w, cx| this.open_tab(Location::Settings, w, cx)))
            })
    }

    fn enter_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_mode = true;
        self.editing_address = false;
        self.clear_suggestions();
        self.search.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn exit_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_mode = false;
        // (back to the folder the whole-drive search started from)
        if let Some(origin) = self.search_origin.take().filter(|_| self.search_drive) {
            self.active_tab().clone().update(cx, |v, cx| {
                if let Location::Search { .. } = v.location() {
                    v.live_search(origin, String::new(), cx);
                }
            });
        }
        self.search_drive = false;
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        if let Some(tab) = self.tabs.get(self.active).map(|t| t.view().clone()) {
            tab.update(cx, |v, cx| {
                v.set_query(String::new(), cx);
                // leave a recursive search result back to its folder
                // (a search started on Home has no folder: back to Home)
                if let Location::Search { root, .. } = v.location().clone() {
                    v.navigate(if root.as_os_str().is_empty() { Location::Home } else { Location::Path(root) }, cx);
                }
            });
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Command bar above the file list (Files' toolbar): create, clipboard and item commands on
    /// the left; sort, view and the preview pane on the right.
    fn render_commandbar(&mut self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        use crate::fluent_menu::{Item, Menu, MenuIcon};

        let tab = self.active_tab().read(cx);
        let in_folder = tab.location().path().is_some();
        let (sel, _, _) = tab.selection_summary();
        let has_sel = sel > 0;
        // a phone's folder takes a cut, a delete and a paste through Windows' engine (issue 221); its items are not renamed here
        let in_shell = matches!(tab.location(), Location::Shell { .. });
        // (Stephen's patch: the Gallery has a Collection button after View)
        let in_gallery = crate::places::is_gallery(tab.location());
        let writable_sel = has_sel;
        let renamable_sel = has_sel && !in_shell;
        let preview_open = self.preview_open;
        let windows_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let command_width = if windows_theme && self.viewport_w >= 1200. { px(46.) } else { px(36.) };
        let sort_label = (windows_theme && self.viewport_w >= 1200.).then(|| crate::i18n::tx("Sırala", "Sort"));
        let view_label = (windows_theme && self.viewport_w >= 1200.).then(|| crate::i18n::tx("Görünüm", "View"));
        let filter_on = self.filter_bar;
        let paste_ok = (in_folder || in_shell) && rf_win::clipboard::can_paste();
        // (Settings > Appearance > Toolbar buttons: the pictures' size, issue 248)
        let icon_px = px(crate::toolbar_layout::icon_px(cx.global::<crate::settings::Settings>().toolbar_icon_size));
        // (Windows' own pictures in the Explorer look, and in the other one when asked for: issue 382)
        // (Stephen's patch: not with the icon theme "Rustyfiles", the app's own glyphs)
        let windows_icons = (windows_theme || cx.global::<crate::settings::Settings>().toolbar_windows_icons) && !crate::settings::own_glyphs();
        let toolbar_icon = |icon: L| {
            #[cfg(target_os = "windows")]
            if windows_icons {
                if let Some(glyph) = crate::icons::windows_theme_icon_glyph(icon) {
                    return crate::icons::windows_theme_glyph(glyph, icon_px);
                }
            }
            Icon::new(icon).size(icon_px).into_any_element()
        };
        // how each button is shown (picture, word or both: issue 374)
        let looks = cx.global::<crate::settings::Settings>().toolbar_look.clone();
        let look = |name: &str| crate::toolbar_layout::look_of(&looks, name);

        // (the pictures in the accent colour, as Files has them: issue 413)
        let accent_icons = cx.global::<crate::settings::Settings>().toolbar_accent_icons;
        // only while the folder is shown in groups (issue 181)
        let (has_groups, all_folded) = (tab.has_groups(), tab.all_groups_folded());

        let cmd = |id: &'static str, icon: L, tip: &'static str, enabled: bool, look: crate::toolbar_layout::Look, cx: &mut Context<Self>, run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            // (the word is the tooltip's, without its key: "Kes  (Ctrl+X)" is "Kes")
            let word = look.word_shown(false).then(|| crate::i18n::t_tip(tip).split("  ").next().unwrap_or_default().to_string());
            div()
                .id(id)
                .h(px(32.))
                .when(word.is_none(), |d| d.w(command_width).justify_center())
                .when(word.is_some(), |d| d.px_2().gap_1p5().text_sm())
                .flex_shrink_0()
                .flex()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .text_color(if enabled { p.text } else { p.text_tertiary })
                .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(crate::i18n::t_tip(tip)).build(w, cx))
                .when(enabled, |d| {
                    d.hover(|s| s.bg(p.hover))
                        .active(|s| s.bg(p.pressed))
                        .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
                })
                .when(look.icon(), |d| {
                    // (Stephen's patch: in the Windows look the two-tone pictures of Explorer's command bar, where there is one)
                    let two = (windows_icons && !accent_icons)
                        .then(|| crate::twotone::element(icon, icon_px, if enabled { p.text } else { p.text_tertiary }, p.dark, enabled))
                        .flatten();
                    d.child(match two {
                        Some(el) => div().flex().child(el),
                        None => div()
                            .flex()
                            .when(accent_icons && enabled, |d| d.text_color(p.accent))
                            .when(!accent_icons && enabled && windows_icons, |d| match crate::fluent_menu::explorer_icon_color(icon, p.dark) {
                                Some(c) => d.text_color(c),
                                None => d,
                            })
                            .child(toolbar_icon(icon)),
                    })
                })
                .children(word.map(|w| div().whitespace_nowrap().child(w)))
        };
        let hidden_shown = self.active_tab().read(cx).filter.show_hidden;
        let (can_undo, can_redo) = {
            let (u, r) = crate::undo::next_labels();
            (u.is_some(), r.is_some())
        };
        let (ext_shown, dual_on, shelf_on) = (cx.global::<crate::settings::Settings>().show_extensions, self.tabs[self.active].right.is_some(), self.shelf_open);
        let popups_open = self.popups_open(cx);
        let drop = |id: &'static str, icon: L, label: Option<&'static str>, tip: &'static str, enabled: bool, look: crate::toolbar_layout::Look, cx: &mut Context<Self>, which: fn(&Self, &App) -> crate::ctx_menu::BarMenu| {
            // (a word of its own, or the tooltip's: "Sırala ve gruplandır")
            let label: Option<SharedString> = look.word_shown(label.is_some()).then(|| label.map(SharedString::from).unwrap_or_else(|| crate::i18n::t(tip).into()));
            h_flex()
                .id(id)
                .h(px(32.))
                .px_2()
                .gap_1()
                .flex_shrink_0()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .text_sm()
                .text_color(if enabled { p.text } else { p.text_tertiary })
                .when(!popups_open, |d| d.tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(crate::i18n::t(tip)).build(w, cx)))
                .when(look.icon(), |d| {
                    // (Stephen's patch: in the Windows look the two-tone pictures of Explorer's command bar, where there is one)
                    let two = (windows_icons && !accent_icons)
                        .then(|| crate::twotone::element(icon, icon_px, if enabled { p.text } else { p.text_tertiary }, p.dark, enabled))
                        .flatten();
                    d.child(match two {
                        Some(el) => div().flex().child(el),
                        None => div()
                            .flex()
                            .when(accent_icons && enabled, |d| d.text_color(p.accent))
                            .when(!accent_icons && enabled && windows_icons, |d| match crate::fluent_menu::explorer_icon_color(icon, p.dark) {
                                Some(c) => d.text_color(c),
                                None => d,
                            })
                            .child(toolbar_icon(icon)),
                    })
                })
                .children(label.map(|l| div().whitespace_nowrap().child(l)))
                // (Explorer's "See more" has no arrow, issue 229; nor with Windows' pictures in the other look, issue 403)
                .when(!(windows_icons && id == "cb-more"), |d| d.child(div().text_color(p.text_secondary).child(toolbar_icon(L::ChevronDown))))
                .when(enabled, |d| {
                    d.hover(|s| s.bg(p.hover)).active(|s| s.bg(p.pressed)).on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        // (Stephen's patch: pressed again, the button closes its menu)
                        if crate::fluent_menu::toggle_closes(id, window, cx) {
                            return;
                        }
                        let menu = which(this, cx);
                        // drop down from under the button (the bar's bottom edge)
                        let bars = theme::address_row_h(windows_theme) + theme::command_bar_h(windows_theme);
                        let pos = point(ev.position().x - px(14.), theme::titlebar_h() + px(bars));
                        this.active_tab().clone().update(cx, |v, cx| v.show_bar_menu(menu, pos, window, cx));
                        crate::fluent_menu::opened_from(id);
                    }))
                })
        };
        let sep = || div().w(px(1.)).h(px(20.)).mx_1().bg(p.divider);
        // which buttons the user wants (Settings > Appearance > Toolbar buttons)
        let (hidden, extras, commands) = {
            let st = cx.global::<crate::settings::Settings>();
            (st.toolbar_hidden.clone(), st.toolbar_extra.clone(), st.toolbar_commands.clone())
        };
        let on = |k: &str| !hidden.iter().any(|h| h == k);
        let extra = |k: &str| extras.iter().any(|h| h == k);
        let mut inline_commands = Vec::new();
        let mut menu_commands = Vec::new();
        for (i, command) in commands.into_iter().enumerate() {
            let picture = command.icon_path()
                .and_then(|path| self.images.update(cx, |cache, cx| cache.shell_icon(&path, 32, cx)));
            if command.in_menu {
                let label = command.menu_label().to_owned();
                let icon = picture.map_or(MenuIcon::Lucide(L::SquareTerminal), MenuIcon::Image);
                let view = self.active_tab().downgrade();
                menu_commands.push(Item::action(label, icon, move |window, cx| {
                    if let Some(view) = view.upgrade() {
                        let view = view.read(cx);
                        crate::quick_commands::run(command.clone(), view.current_dir(), view.selection_paths(), window, cx);
                    }
                }));
            } else {
                inline_commands.push((i, command, picture));
            }
        }
        // The left group, in the saved order ("sep" a line; `toolbar_layout`). Each button as it always was, with the look the user
        // chose for it; a button that is off gives nothing, and the lines next to it are tidied away.
        let order = crate::toolbar_layout::order(&cx.global::<crate::settings::Settings>().toolbar_order, windows_theme);
        let mut slots: Vec<Option<AnyElement>> = Vec::with_capacity(order.len());
        for name in &order {
            let el: Option<AnyElement> = match name.as_str() {
                crate::toolbar_layout::SEP => {
                    slots.push(None);
                    continue;
                }
                "new" => on("new").then(|| {
                    let label = if windows_theme { crate::i18n::tx("Yeni", "New") } else { crate::i18n::t("Yeni") };
                    drop("cb-new", L::CirclePlus, Some(label), "Yeni öğe", in_folder, look("new"), cx, |_, _| crate::ctx_menu::BarMenu::New).into_any_element()
                }),
                "newfolder" => extra("newfolder").then(|| {
                    cmd("cb-newfolder", L::FolderPlus, "Yeni klasör  (Ctrl+Shift+N)", in_folder, look("newfolder"), cx, |_, w, cx| w.dispatch_action(Box::new(NewFolder), cx)).into_any_element()
                }),
                "cut" => on("cut").then(|| {
                    cmd("cb-cut", L::Scissors, "Kes  (Ctrl+X)", writable_sel, look("cut"), cx, |this, w, cx| {
                        this.with_tab(cx, |v, cx| v.copy_to_clipboard(rf_win::fileops::Transfer::Move, w, cx))
                    })
                    .into_any_element()
                }),
                "copy" => on("copy").then(|| {
                    cmd("cb-copy", L::Copy, "Kopyala  (Ctrl+C)", has_sel, look("copy"), cx, |this, w, cx| {
                        this.with_tab(cx, |v, cx| v.copy_to_clipboard(rf_win::fileops::Transfer::Copy, w, cx))
                    })
                    .into_any_element()
                }),
                "paste" => on("paste").then(|| cmd("cb-paste", L::ClipboardPaste, "Yapıştır  (Ctrl+V)", paste_ok, look("paste"), cx, |this, w, cx| this.with_tab(cx, |v, cx| v.paste(w, cx))).into_any_element()),
                "rename" => on("rename").then(|| {
                    cmd("cb-rename", L::TextCursorInput, "Yeniden adlandır  (F2)", renamable_sel, look("rename"), cx, |this, w, cx| this.with_tab(cx, |v, cx| v.rename_selection(w, cx))).into_any_element()
                }),
                "share" => on("share").then(|| cmd("cb-share", L::Share2, "Paylaş", writable_sel, look("share"), cx, |this, w, cx| this.with_tab(cx, |v, cx| v.share(w, cx))).into_any_element()),
                "delete" => on("delete").then(|| {
                    cmd("cb-delete", L::Trash, "Sil  (Del)", writable_sel, look("delete"), cx, |this, w, cx| this.with_tab(cx, |v, cx| v.delete_selected(false, w, cx))).into_any_element()
                }),
                "props" => on("props").then(|| {
                    cmd("cb-props", L::Wrench, "Özellikler  (Alt+Enter)", in_folder, look("props"), cx, |this, _, cx| {
                        this.with_tab(cx, |v, cx| if v.selection_paths().is_empty() { v.folder_properties(cx) } else { v.properties(cx) })
                    })
                    .into_any_element()
                }),
                "edit" => extra("edit").then(|| {
                    cmd("cb-edit", L::FilePen, "Metin düzenleyicide düzenle  (F4)", has_sel, look("edit"), cx, |_, w, cx| w.dispatch_action(Box::new(EditFiles), cx)).into_any_element()
                }),
                "terminal" => extra("terminal").then(|| {
                    cmd("cb-terminal", L::SquareTerminal, "Terminalde aç  (Ctrl+Shift+`)", in_folder, look("terminal"), cx, |_, w, cx| w.dispatch_action(Box::new(OpenTerminal), cx)).into_any_element()
                }),
                // the button shows whether hidden items are shown: an open eye on the selected fill while they are, a struck-out one
                // while they are not (issue 277: it looked switched on either way)
                "hidden" => extra("hidden").then(|| {
                    cmd("cb-hidden", if hidden_shown { L::Eye } else { L::EyeOff }, "Gizli öğeleri göster/gizle  (Ctrl+H)", in_folder, look("hidden"), cx, |_, w, cx| {
                        w.dispatch_action(Box::new(ToggleHidden), cx)
                    })
                    .when(hidden_shown && in_folder, |d| d.bg(p.selection))
                    .into_any_element()
                }),
                // the View menu's switches as buttons of their own, on the selected fill while on (off unless asked for: issue 405)
                "extensions" => extra("extensions").then(|| {
                    cmd("cb-extensions", L::FileType, "Dosya uzantıları", true, look("extensions"), cx, |_, w, cx| {
                        let v = !cx.global::<crate::settings::Settings>().show_extensions;
                        crate::settings::update(cx, |s| s.show_extensions = v);
                        w.refresh();
                    })
                    .when(ext_shown, |d| d.bg(p.selection))
                    .into_any_element()
                }),
                "dual" => extra("dual").then(|| {
                    cmd("cb-dual", L::Columns2, "Çift panel  (Ctrl+Shift+D)", true, look("dual"), cx, |_, w, cx| w.dispatch_action(Box::new(ToggleDualPane), cx))
                        .when(dual_on, |d| d.bg(p.selection))
                        .into_any_element()
                }),
                "shelf" => extra("shelf").then(|| {
                    cmd("cb-shelf", L::Inbox, "Raf", true, look("shelf"), cx, |_, w, cx| w.dispatch_action(Box::new(ToggleShelf), cx))
                        .when(shelf_on, |d| d.bg(p.selection))
                        .into_any_element()
                }),
                "refresh" => extra("refresh").then(|| cmd("cb-refresh", L::RotateCw, "Yenile  (F5)", true, look("refresh"), cx, |_, w, cx| w.dispatch_action(Box::new(Refresh), cx)).into_any_element()),
                // (off unless asked for; issue 258: "keep the Repeat/Undo button visible in the navigation bar")
                // (greyed while there is nothing to undo or redo, as the "..." menu's rows are: issue 414)
                "undo" => extra("undo").then(|| cmd("cb-undo", L::Undo2, "Geri al  (Ctrl+Z)", can_undo, look("undo"), cx, |_, w, cx| w.dispatch_action(Box::new(Undo), cx)).into_any_element()),
                "redo" => extra("redo").then(|| cmd("cb-redo", L::Redo2, "Yinele  (Ctrl+Y)", can_redo, look("redo"), cx, |_, w, cx| w.dispatch_action(Box::new(Redo), cx)).into_any_element()),
                // (off unless asked for; issue 406: the "..." menu's selection commands on the bar)
                "selectall" => extra("selectall").then(|| {
                    cmd("cb-selectall", L::SquareCheck, "Tümünü seç", in_folder, look("selectall"), cx, |this, _, cx| {
                        this.active_tab().clone().update(cx, |v, cx| v.select_all_items(cx))
                    })
                    .into_any_element()
                }),
                "selectnone" => extra("selectnone").then(|| {
                    cmd("cb-selectnone", L::Square, "Hiçbirini seçme", in_folder && has_sel, look("selectnone"), cx, |this, _, cx| {
                        this.active_tab().clone().update(cx, |v, cx| v.select_no_items(cx))
                    })
                    .into_any_element()
                }),
                "invertsel" => extra("invertsel").then(|| {
                    cmd("cb-invertsel", L::ArrowLeftRight, "Seçimi tersine çevir", in_folder, look("invertsel"), cx, |this, _, cx| {
                        this.active_tab().clone().update(cx, |v, cx| v.invert_selected_items(cx))
                    })
                    .into_any_element()
                }),
                "more" => on("more").then(|| drop("cb-more", L::Ellipsis, None, "Diğer", in_folder, look("more"), cx, |_, _| crate::ctx_menu::BarMenu::More).into_any_element()),
                // (in the Explorer look only: in the other one they stand in the right group)
                "sort" => on("sort").then(|| drop("cb-sort", L::ArrowUpDown, sort_label, "Sırala ve gruplandır", in_folder || in_gallery, look("sort"), cx, |_, _| crate::ctx_menu::BarMenu::Sort).into_any_element()),
                "view" => on("view").then(|| {
                    drop("cb-view", L::LayoutGrid, view_label, "Görünüm", true, look("view"), cx, move |this, _| crate::ctx_menu::BarMenu::View { dual: this.tabs[this.active].right.is_some(), shelf: this.shelf_open }).into_any_element()
                }),
                _ => None,
            };
            if let Some(el) = el {
                slots.push(Some(el));
            }
        }
        // (Stephen's patch) inside a compressed folder: Smart Extract makes it a folder in one click (extracted the smart way, the
        // archive to the Recycle Bin, and this tab in the new folder)
        if let Some((archive, _)) = self.active_tab().read(cx).location().path().and_then(crate::archive_view::split) {
            let word = (self.viewport_w >= 900.).then(|| crate::i18n::t("Akıllı çıkar"));
            let tip = crate::i18n::t("Akıllı çıkar");
            let two = windows_icons.then(|| crate::twotone::element(L::FolderOutput, icon_px, p.text, p.dark, true)).flatten();
            let btn = h_flex()
                .id("cb-smart-extract")
                .h(px(32.))
                .px_2()
                .gap_1p5()
                .flex_shrink_0()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .text_sm()
                .text_color(p.text)
                .hover(|s| s.bg(p.hover))
                .active(|s| s.bg(p.pressed))
                .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(w, cx))
                .child(match two {
                    Some(el) => div().flex().child(el),
                    None => div().flex().child(toolbar_icon(L::FolderOutput)),
                })
                .children(word.map(|w| div().whitespace_nowrap().child(w)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let tab = this.active_tab().downgrade();
                    crate::status_center::smart_extract(
                        cx,
                        vec![archive.clone()],
                        Some(Box::new(move |dir, cx| {
                            // (out of the archive before it goes, into what it became)
                            let _ = tab.update(cx, |v, cx| v.navigate(Location::Path(dir), cx));
                        })),
                    );
                }));
            slots.push(None);
            slots.push(Some(btn.into_any_element()));
        }
        // (Stephen's patch) the Gallery: which of its folders is shown, and Windows' dialog that adds and removes them
        if in_gallery {
            // (the folders' pictures for the menu are asked for now, so that they are there when it opens)
            if windows_theme && let Location::Library { file, .. } = self.active_tab().read(cx).location().clone() {
                let folders = self.places.read(cx).libraries.iter().find(|l| l.file == file).map(|l| l.folders.clone()).unwrap_or_default();
                for f in folders {
                    self.images.update(cx, |c, cx| c.shell_icon_ui(&f.to_string_lossy(), 16, cx));
                }
            }
            let label = (self.viewport_w >= 900.).then_some("Collection");
            slots.push(Some(
                drop("cb-collection", L::Images, label, "Collection", true, crate::toolbar_layout::Look::Auto, cx, |_, _| crate::ctx_menu::BarMenu::Collection).into_any_element(),
            ));
        }
        let left_group: Vec<AnyElement> = crate::toolbar_layout::tidy(slots).into_iter().map(|el| el.unwrap_or_else(|| sep().into_any_element())).collect();
        let menu_name = crate::i18n::tx("Özel komutlar", "Custom commands");
        let bar_border = if !windows_theme || p.dark || self.glass_shown { p.divider } else { gpui_kit::rgb(0xDDE2E6).into() };

        h_flex()
            .h(px(theme::command_bar_h(windows_theme)))
            .when(windows_theme, |d| d.bg(p.toolbar_bg))
            .when(windows_theme, |d| d.px_1())
            .when(!windows_theme, |d| d.px_2())
            .gap_0p5()
            .items_center()
            .when(windows_theme, |d| d.border_t_1())
            .border_b_1()
            .border_color(bar_border)
            // the left group, in the order the user put it (Settings > Appearance > Toolbar buttons; issues 373, 248), with their lines
            .children(left_group)
            .children((!inline_commands.is_empty() || !menu_commands.is_empty()).then(sep))
            .when(!inline_commands.is_empty(), |d| {
                d.child(
                    h_flex().id("cb-quick-commands").min_w_0().overflow_x_scroll().gap_1().children(
                        inline_commands.into_iter().map(|(i, command, picture)| {
                            let tip = command.tooltip_text().to_owned();
                            let label = command.button_label().map(str::to_owned);
                            let icon = if let Some(picture) = picture {
                                img(picture).size(px(18.)).object_fit(ObjectFit::Contain).flex_shrink_0().into_any_element()
                            } else {
                                Icon::new(L::SquareTerminal).size(px(18.)).flex_shrink_0().into_any_element()
                            };
                            div()
                                .id(("cb-command", i))
                                .role(Role::Button)
                                .aria_label(tip.clone())
                                .h(px(32.))
                                .max_w(px(160.))
                                .flex_shrink_0()
                                .px_2()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .rounded(theme::RADIUS_SM)
                                .text_sm()
                                .tab_index(0)
                                .cursor_pointer()
                                .hover(|s| s.bg(p.hover))
                                .active(|s| s.bg(p.pressed))
                                .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(w, cx))
                                .when(label.is_none(), |d| d.w(command_width).justify_center())
                                .child(icon)
                                .children(label.map(|label| div().truncate().child(label)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let view = this.active_tab().read(cx);
                                    crate::quick_commands::run(command.clone(), view.current_dir(), view.selection_paths(), window, cx);
                                }))
                        }),
                    ),
                )
            })
            .when(!menu_commands.is_empty(), |d| {
                d.child(
                    h_flex().id("cb-quick-menu")
                        .role(Role::Button).aria_label(menu_name)
                        .h(px(32.)).px_2().gap_1().flex_shrink_0().items_center()
                        .rounded(theme::RADIUS_SM).tab_index(0).cursor_pointer()
                        .hover(|s| s.bg(p.hover)).active(|s| s.bg(p.pressed))
                        .when(!popups_open, |d| d.tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(menu_name).build(w, cx)))
                        .child(Icon::new(L::Layers).size(px(16.)))
                        .child(Icon::new(L::ChevronDown).size(px(12.)).text_color(p.text_secondary))
                        .on_click(move |ev, window, cx| {
                            let bars = if windows_theme { 60. + 58. } else { 48. + 44. };
                            let pos = point(ev.position().x - px(14.), theme::TITLEBAR_H + px(bars));
                            crate::fluent_menu::show(Menu { quick: Vec::new(), items: menu_commands.clone() }, pos, window, cx);
                        }),
                )
            })
            .child(div().flex_1())
            .when(has_groups, |d| {
                let tip = if all_folded { t!("Tüm grupları genişlet") } else { t!("Tüm grupları daralt") };
                d.child(
                    div()
                        .id("cb-groups")
                        .h(px(32.))
                        .w(px(36.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover(|s| s.bg(p.hover))
                        .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(format!("{tip}  (Ctrl+Shift+G)")).build(w, cx))
                        .on_click(cx.listener(|this, _, _, cx| {
                            let tab = this.active_tab().clone();
                            tab.update(cx, |v, cx| v.toggle_all_groups(cx));
                        }))
                        .child(Icon::new(if all_folded { L::ChevronsUpDown } else { L::ChevronsDownUp }).size(px(16.))),
                )
            })
            .children({
                // the right group in the user's order (issue 405); Sort and View stand in the left group of the Explorer look
                let order = crate::toolbar_layout::right_order(&cx.global::<crate::settings::Settings>().toolbar_right_order, windows_theme);
                let mut els: Vec<AnyElement> = Vec::new();
                for key in order {
                    let el: Option<AnyElement> = match key.as_str() {
                        // (Stephen's patch: no filter button; the search box beside the address bar filters the open folder)
                        "filter" => (false && on("filter")).then(|| {
                div()
                    .id("cb-filter")
                    .h(px(32.))
                    .w(command_width)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_SM)
                    .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Filtrele")).build(w, cx))
                    .when(filter_on, |d| d.bg(p.selection).text_color(p.accent))
                    .when(!filter_on, |d| d.hover(|s| s.bg(p.hover)))
                    .when(in_folder, |d| d.on_click(cx.listener(|this, _, window, cx| this.toggle_filter_bar(window, cx))))
                    .when(!in_folder, |d| d.text_color(p.text_tertiary))
                    .child(div().flex().when(accent_icons, |d| d.text_color(p.accent)).child(toolbar_icon(L::ListFilter)))
                        .into_any_element()}),
                        "sort" => (!windows_theme && on("sort")).then(|| drop("cb-sort", L::ArrowUpDown, None, "Sırala ve gruplandır", in_folder, look("sort"), cx, |_, _| crate::ctx_menu::BarMenu::Sort).into_any_element()),
                        "view" => (!windows_theme && on("view")).then(|| {
                            drop("cb-view", L::LayoutGrid, None, "Görünüm", true, look("view"), cx, move |this, _| crate::ctx_menu::BarMenu::View { dual: this.tabs[this.active].right.is_some(), shelf: this.shelf_open }).into_any_element()
                        }),
                        // (the line before it stays with it, wherever it stands)
                        "preview" => on("preview").then(|| h_flex().items_center().child(sep()).child({
                div()
                    .id("cb-preview")
                    .h(px(32.))
                    .w(command_width)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_SM)
                    .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Önizleme bölmesi  (Alt+P)")).build(w, cx))
                    .when(preview_open, |d| d.bg(p.selection).text_color(p.accent))
                    .when(!preview_open, |d| d.hover(|s| s.bg(p.hover)))
                    .child(div().flex().when(accent_icons, |d| d.text_color(p.accent)).child(toolbar_icon(L::PanelRight)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_preview(cx);
                    }))
                        }).into_any_element()),
                        _ => None,
                    };
                    els.extend(el);
                }
                els
            })
            // (Settings, when it is a button of its own, stands in the address row: issue 399)
    }

    fn render_breadcrumb(&mut self, loc: &Location, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let drop_bg = p.selection;
        // (the row fills the box; its own width, measured as it is laid out, is the room the segments have)
        let room = self.crumb_room.clone();
        let mut row = h_flex().flex_1().min_w_0().relative().gap_0p5().items_center().text_sm().overflow_hidden().child(
            canvas(
                move |bounds, window, _| {
                    let w = f32::from(bounds.size.width);
                    if (room.get() - w).abs() > 1.0 {
                        room.set(w);
                        window.refresh();
                    }
                },
                |_, _, _, _| (),
            )
            .absolute()
            .size_full(),
        );
        let crumbs: Vec<(String, Location)> = match loc {
            Location::Path(path) | Location::Search { root: path, .. } => breadcrumbs(path),
            // the shell's own name for the folder (the location may carry none)
            Location::Shell { .. } => {
                let tab = self.active_tab().read(cx);
                let mut crumbs: Vec<(String, Location)> = tab
                    .shell_trail
                    .iter()
                    .map(|(name, parsing)| (name.clone(), Location::Shell { parsing: parsing.clone(), name: name.clone() }))
                    .collect();
                crumbs.push((tab.title(cx), loc.clone()));
                crumbs
            }
            Location::DiskUsage(path) => vec![(crate::disk_usage::title(path), loc.clone())],
            other => vec![(crate::i18n::td(&other.title()), other.clone())],
        };
        // Too long for the address box: hide leading segments after the drive behind "…"
        // (the current folder must stay visible). Widths are estimated from text length.
        let measured = self.crumb_room.get();
        let budget = if measured > 0. { measured + 30. } else { self.viewport_w - 260. - 4. * 36. - 9. * 36. - 90. };
        let est = |l: &str| l.chars().count() as f32 * 7.4 + 30.;
        let mut crumbs = crumbs;
        let mut hidden: Option<Location> = None;
        while crumbs.len() > 2 && crumbs.iter().map(|(l, _)| est(l)).sum::<f32>() + 60. > budget {
            let (_, loc) = crumbs.remove(1);
            hidden = Some(loc);
        }
        let n = crumbs.len();
        let windows_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let home_icon = div()
            .id("crumb-home")
            .px_1()
            .py_0p5()
            .rounded(theme::RADIUS_SM)
            .hover(|s| s.bg(p.hover))
            .child(if windows_theme {
                crate::icons::windows_home_icon(px(14.))
            } else {
                Icon::new(L::House).size(px(14.)).text_color(p.text_secondary).into_any_element()
            })
            .on_click(cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.navigate(Location::Home, window, cx);
            }));
        row = row.child(home_icon);
        let chevron = |id: (&'static str, usize), dir: Option<PathBuf>, p: &Palette, cx: &mut Context<Self>| {
            div()
                .id(id)
                .px_0p5()
                .py_1()
                .rounded(theme::RADIUS_SM)
                .hover(|s| s.bg(p.hover))
                .child(Icon::new(L::ChevronRight).size(px(12.)).text_color(p.text_tertiary))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.crumb_menu(dir.clone(), window, cx);
                }))
        };
        let mut prev_dir: Option<PathBuf> = None;
        let last_dir = crumbs.last().and_then(|(_, t)| t.path().map(Path::to_path_buf));
        for (i, (label, target)) in crumbs.into_iter().enumerate() {
            if i == 1 {
                if let Some(h) = hidden.clone() {
                    // "…" stands for the hidden segments and opens the deepest of them
                    row = row.child(chevron(("crumb-chev-h", 0), prev_dir.clone(), p, cx));
                    prev_dir = h.path().map(Path::to_path_buf);
                    row = row.child(
                        div()
                            .id("crumb-ellipsis")
                            .px_1p5()
                            .py_0p5()
                            .rounded(theme::RADIUS_SM)
                            .text_color(p.text_secondary)
                            .hover(|s| s.bg(p.hover).text_color(p.text))
                            .child("…")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.navigate(h.clone(), window, cx);
                            })),
                    );
                }
            }
            row = row.child(chevron(("crumb-chev", i), prev_dir.clone(), p, cx));
            prev_dir = target.path().map(Path::to_path_buf);
            let last = i + 1 == n;
            row = row.child(
                div()
                    .id(("crumb", i))
                    .px_1p5()
                    .py_0p5()
                    .rounded(theme::RADIUS_SM)
                    .whitespace_nowrap()
                    .when(last, |d| d.font_weight(FontWeight::MEDIUM))
                    .when(!last, |d| d.text_color(p.text_secondary))
                    .hover(|s| s.bg(p.hover).text_color(p.text))
                    .child(crate::rtl::display_text(&label))
                    .when_some(target.path().map(Path::to_path_buf), |d, dir| {
                        d.drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                            .on_drag_move::<ExternalPaths>(crate::folder_view::drop_effect_over(dir.clone()))
                            .on_drop(move |paths: &ExternalPaths, _, cx| drop_files(paths, dir.clone(), cx))
                    })
                    // a folder of the path is a place like the sidebar's: the middle button opens it in a tab of its own and the
                    // right one shows the same menu (issue 331)
                    .when_some(target.path().map(Path::to_path_buf), |d, dir| {
                        d.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.sidebar_menu(dir.clone(), window, cx);
                            }),
                        )
                    })
                    .on_mouse_down(MouseButton::Middle, {
                        let target = target.clone();
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            let keep = this.active;
                            this.open_tab(target.clone(), window, cx);
                            this.activate(keep, window, cx);
                        })
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.navigate(target.clone(), window, cx);
                    })),
            );
        }
        if let Some(d) = last_dir {
            row = row.child(chevron(("crumb-chev", 999), Some(d), p, cx));
        }
        row
    }

    /// The eject button of a drive's row: removed the way Explorer removes it (the shell's verb, on the shell thread); a drive that
    /// is still there afterwards has files open on it, and is told so. The sidebar reads the drives again either way.
    pub(crate) fn eject_drive(&mut self, letter: char, window: &mut Window, cx: &mut Context<Self>) {
        let places = self.places.clone();
        cx.spawn_in(window, async move |_, cx| {
            let done = cx
                .background_executor()
                .spawn(async move {
                    let r = rf_win::sta::call(std::time::Duration::from_secs(30), move || rf_win::volume::eject(letter).map_err(|e| e.to_string()));
                    let still = std::path::Path::new(&format!("{letter}:\\")).exists();
                    (r, still)
                })
                .await;
            let _ = cx.update(|window, cx| {
                places.update(cx, |pl, cx| pl.refresh(cx));
                let (r, still) = done;
                if !matches!(r, Some(Ok(()))) || still {
                    log::warn!("sidebar: {letter}: could not be removed safely: {r:?} (still there: {still})");
                    crate::prompt::notice(crate::i18n::t("Güvenle çıkar"), crate::i18n::t("Kullanımda: açık dosyaları kapatıp yeniden deneyin").to_string(), window, cx);
                }
            });
        })
        .detach();
    }

    fn sidebar_item(
        &self,
        id: ElementId,
        icon: L,
        icon_color: Hsla,
        label: String,
        target: Location,
        active: bool,
        pin_indicator: bool,
        extra: Option<AnyElement>,
        p: &Palette,
        cx: &mut Context<Self>,
        theme_names: &'static [&'static str],
    ) -> impl IntoElement + use<> {
        let target2 = target.clone();
        let target3 = target.clone();
        let drop_dir = target.path().map(Path::to_path_buf);
        let drop_bg = p.selection;
        let drop_border = p.accent;
        // on the rail only the icon; hovering the rail opens the full sidebar over the content
        let rail = self.sidebar_rail;
        let icon_px = if rail { 18. } else { 16. };
        let req_px = crate::image_cache::ICON_PX;
        let themed = if !matches!(crate::settings::icon_theme(), crate::settings::IconThemePref::Freedesktop) {
            None
        } else if let Some(path) = target.path() {
            let dir = path.parent().unwrap_or_else(|| std::path::Path::new(""));
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let folder = theme_names == crate::icon_theme::FOLDER_NAMES;
            let kind = if folder { rf_core::EntryKind::Dir } else { rf_core::EntryKind::File };
            let e = rf_core::Entry::new(&name, kind, 0, 0, 0, if folder { 0x10 | 0x1 } else { 0x20 });
            let mut names: Vec<&'static str> = if folder {
                crate::icon_theme::special_folder_names(path).to_vec()
            } else if theme_names.is_empty() {
                crate::icon_theme::special_folder_names(path).to_vec()
            } else {
                theme_names.to_vec()
            };
            if folder {
                names.extend_from_slice(crate::icon_theme::FOLDER_NAMES);
            }
            match self.images.update(cx, |c, cx| c.themed_or_native_picture(dir, &e, &names, req_px, false, cx)) {
                crate::image_cache::PackPicture::Ready(im) => Some(im),
                _ => None,
            }
        } else if !theme_names.is_empty() {
            let pack = crate::settings::icon_theme_pack();
            match self.images.update(cx, |c, cx| c.pack_picture_for_names(&pack, theme_names, req_px, cx)) {
                crate::image_cache::PackPicture::Ready(im) => Some(im),
                _ => None,
            }
        } else {
            None
        };
        // (Stephen's patch: in the Windows look a place on disk has Windows' own picture: a drive its drive icon, a folder its folder
        // icon, a special folder (Desktop, Documents...) its own)
        // (Stephen's patch: a cloud drive and a library added in Settings always have the shell's own picture of them: Google Drive's,
        // OneDrive's; the folder picture the look gives a folder showed a plain folder)
        let own_picture = std::ptr::eq(theme_names, CLOUD_NAMES) || std::ptr::eq(theme_names, OWN_PICTURE);
        let themed = if own_picture {
            None
        } else if themed.is_none() && cx.global::<crate::settings::Settings>().windows_file_explorer_theme && !crate::settings::own_glyphs() {
            target.path().and_then(|path| {
                let s = path.to_string_lossy();
                let b = s.as_bytes();
                let drive_root = b.len() <= 3 && b.len() >= 2 && b[1] == b':';
                if drive_root {
                    self.images.update(cx, |images, cx| images.shell_icon_ui(&s, 16, cx))
                } else {
                    let dir = path.parent().unwrap_or_else(|| std::path::Path::new(""));
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let e = rf_core::Entry::new(&name, rf_core::EntryKind::Dir, 0, 0, 0, 0x10 | 0x1);
                    self.images.update(cx, |c, cx| c.icon(dir, &e, cx))
                }
            })
        } else {
            themed
        };
        // Over glass the selected row is a lens the engine draws behind the scene: no fill and no accent bar, but a probe that reports
        // the row's place on every paint (a scroll or a resize moves the lens with it). Two rows can be "selected" at once (a folder
        // that is pinned and also a library): the first gets the lens, the other keeps the Fluent selection.
        let lens_key = (active && self.sidebar_lens && !self.sidebar_lens_claimed.replace(true)).then(|| crate::glass::key_of(&target));
        let fluent = active && lens_key.is_none();
        // drives look alike as bare icons: on the rail their letter sits in the icon's corner
        let letter = target3.path().filter(|_| rail).and_then(|p| {
            let s = p.to_str()?;
            let b = s.as_bytes();
            (b.len() <= 3 && b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic()).then(|| (b[0] as char).to_ascii_uppercase())
        });
        let windows_theme = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let pin_target = if pin_indicator && !rail && windows_theme {
            target.path().map(Path::to_path_buf)
        } else {
            None
        };
        let pin_label = label.clone();
        let pin_id = id.clone();
        // a USB stick's or a disc's row: "Güvenle çıkar" at its end, as in Explorer's navigation pane
        let eject_letter = if rail {
            None
        } else {
            target.path().and_then(|path| {
                self.places
                    .read(cx)
                    .drives
                    .iter()
                    .find(|d| d.root == path && matches!(d.kind, rf_win::DriveKind::Removable | rf_win::DriveKind::Optical))
                    .map(|d| d.letter)
            })
        };
        let eject_id = id.clone();
        let eject_hover = p.pressed;
        let windows_home = windows_theme && matches!(&target, Location::Home);
        let recycle_icon_watch = windows_theme && matches!(&target, Location::RecycleBin);
        let shell_icon = if (windows_theme && !crate::settings::own_glyphs()) || own_picture {
            let icon_px = if rail { 18 } else { 16 };
            match &target {
                // (Stephen's patch: Explorer's own Home, the shell's picture of its Home folder)
                Location::Home => self.images.update(cx, |images, cx| images.shell_icon_ui(crate::icons::WINDOWS_HOME_PARSING, icon_px, cx)),
                Location::RecycleBin => {
                    let state = self.places.read(cx).recycle_full.map_or(0, |full| if full { 2 } else { 1 });
                    self.images.update(cx, |images, cx| {
                        images.shell_icon_state_ui("::{645ff040-5081-101b-9f08-00aa002f954e}", icon_px, state, cx)
                    })
                }
                _ => {
                    let parsing = target
                        .path()
                        .map(|path| path.to_string_lossy().into_owned())
                        .or_else(|| match &target {
                            Location::Shell { parsing, .. } => Some(parsing.clone()),
                            // (Stephen's patch: a library has Windows' own picture, Pictures' for Pictures and so on)
                            Location::Library { file, .. } => Some(file.to_string_lossy().into_owned()),
                            _ => None,
                        });
                    parsing.and_then(|path| {
                        self.images.update(cx, |images, cx| {
                            images.shell_icon_ui(&path, icon_px, cx)
                        })
                    })
                }
            }
        } else {
            None
        };
        let tag_dot = target3.path().filter(|p| p.parent().is_some()).and_then(|p| crate::tags::first_color(p, cx));
        h_flex()
            .id(id)
            // A row of the scrolling sidebar never shrinks: squeezed to its least height, a drive's second line ran into the next row.
            .flex_shrink_0()
            // (Stephen's patch: in the Windows look a row is as tall as the folder tree's, 30, so the sections read as one list; it was 36)
            .min_h(px(if rail { 36. } else if windows_theme { 30. } else { 32. }))
            .when(windows_theme, |d| d.pl(if rail { px(8.) } else { px(24.) }).pr(px(4.)))
            .when(!windows_theme, |d| d.px_2())
            .py_1()
            .gap(if windows_theme { px(4.) } else { px(8.) })
            .items_center()
            .when(rail, |d| d.justify_center())
            .rounded(theme::RADIUS_SM)
            .text_sm()
            .relative()
            .when(fluent, |d| d.bg(p.selection).child(theme::selection_pill(p)))
            // while the row moves (the sidebar scrolls) the scene paints the pill itself: the engine's lens would trail the row
            .when(lens_key.is_some() && crate::glass::lens_phase(self.glass_hwnd, crate::glass::SLOT_SIDEBAR) != crate::glass::LensPhase::Rest, |d| {
                d.child(crate::glass::lens_stand_in(p.dark, 32.))
            })
            .when_some(lens_key, |d, key| d.child(crate::glass::lens_probe(crate::glass::SLOT_SIDEBAR, key)))
            .when(!active, |d| d.hover(|s| s.bg(p.hover)))
            .child(
                div()
                    .relative()
                    .flex_shrink_0()
                    .child(match themed.filter(|_| !(windows_home && shell_icon.is_some())) {
                        Some(picture) => img(picture).size(px(icon_px)).object_fit(ObjectFit::Contain).flex_shrink_0().into_any_element(),
                        None => match shell_icon {
                            Some(image) => img(image).size(px(icon_px)).into_any_element(),
                            None if windows_home => crate::icons::windows_home_icon(px(icon_px)),
                            None => Icon::new(icon).size(px(icon_px)).text_color(icon_color).into_any_element(),
                        },
                    })
                    .when_some(tag_dot, |d, c| d.child(crate::tags::corner_dot(c, p.card_bg)))
                    .when_some(letter, |d, l| {
                        d.child(
                            div()
                                .absolute()
                                .right(px(-9.))
                                .bottom(px(-7.))
                                .min_w(px(15.))
                                .h(px(15.))
                                .px(px(2.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .bg(p.sidebar_bg)
                                .border_1()
                                .border_color(p.border)
                                .text_size(px(11.))
                                .line_height(px(13.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text)
                                .child(l.to_string()),
                        )
                    }),
            )
            .when(!rail, |d| {
                d.child(
                    v_flex()
                        .flex_1()
                        .overflow_hidden()
                        // (room for the eject button, which stands over the name's line so the drive's bar keeps its full width)
                        .child(div().whitespace_nowrap().overflow_hidden().text_ellipsis().when(eject_letter.is_some(), |d| d.pr(px(22.))).child(label))
                        .children(extra),
                )
            })
            .when_some(pin_target, |d, path| {
                let pin_title = pin_label.clone();
                d.child(
                    div()
                        .id((pin_id.clone(), "unpin"))
                        // (Stephen's patch: no taller than the row's text, so a pinned row is as tall as any other; near the row's
                        // right edge, as Explorer's pin)
                        .w(px(24.))
                        .h(px(22.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.confirm_unpin(path.clone(), pin_title.clone(), window, cx);
                        }))
                        // (Windows 11's own pin, from its icon font, as Explorer's navigation pane shows it)
                        .text_color(p.text_tertiary)
                        .child(
                            crate::twotone::element(L::Pin, px(14.), p.text_secondary, p.dark, true)
                                .unwrap_or_else(|| crate::icons::windows_theme_glyph(char::from_u32(0xE718).unwrap_or('*'), px(14.))),
                        ),
                )
            })
            .when_some(eject_letter, |d, letter| {
                d.child(
                    div()
                        .id((eject_id.clone(), "eject"))
                        .absolute()
                        .right(px(if windows_theme { 8. } else { 6. }))
                        .top(px(4.))
                        .size(px(24.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover(move |s| s.bg(eject_hover))
                        .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(crate::i18n::t("Güvenle çıkar")).build(w, cx))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.eject_drive(letter, window, cx);
                        }))
                        .child(Icon::new(L::Eject).size(px(14.)).text_color(p.text_tertiary)),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| this.navigate(target.clone(), window, cx)))
            .when(recycle_icon_watch, |d| {
                d.on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.places.update(cx, |places, cx| places.set_recycle_icon_hovered(*hovered, cx));
                }))
            })
            .when_some(target3.path().map(Path::to_path_buf), |d, path| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.sidebar_menu(path.clone(), window, cx);
                    }),
                )
            })
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    // Home and the Recycle Bin that are open already: their tab comes forward, no second one (issue 300)
                    if matches!(target2, Location::Home | Location::RecycleBin)
                        && let Some(ix) = this.tab_showing(&target2, cx)
                    {
                        this.activate(ix, window, cx);
                        return;
                    }
                    let keep = this.active;
                    this.open_tab(target2.clone(), window, cx);
                    this.activate(keep, window, cx);
                }),
            )
            .when_some(drop_dir, |d, dir| {
                d.drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg).border_1().border_color(drop_border))
                    .on_drag_move::<ExternalPaths>(crate::folder_view::drop_effect_over(dir.clone()))
                    .on_drop(move |paths: &ExternalPaths, _, cx| drop_files(paths, dir.clone(), cx))
            })
            // files dropped on the Recycle Bin go into it, as on macOS' Trash and Explorer's own bin (issue 232)
            .when(matches!(target3, Location::RecycleBin), |d| {
                d.drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg).border_1().border_color(drop_border))
                    .on_drag_move::<ExternalPaths>(|ev, _, _| {
                        if ev.bounds.contains(&ev.event.position) {
                            gpui_windows::dnd_hint::set(gpui_windows::dnd_hint::MOVE);
                        }
                    })
                    .on_drop(|paths: &ExternalPaths, _, cx| {
                        let items: Vec<PathBuf> = paths.paths().iter().filter(|p| !rf_win::ftp::is_ftp(p)).cloned().collect();
                        if !items.is_empty() {
                            crate::status_center::delete(cx, items, false);
                        }
                    })
            })
    }

    fn render_sidebar(&mut self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let changes = crate::addons::CHANGES.load(std::sync::atomic::Ordering::Relaxed);
        if changes != self.hd_seen {
            self.hd_seen = changes;
            self.hd_installed = crate::addons::installed(crate::hyperdownload::ID).is_some();
        }
        let cur = self.active_tab().read(cx).location().clone();
        let places = self.places.read(cx);
        let pinned = places.pinned.clone();
        let drives = places.drives.clone();
        // (the pins and drives are read off the UI thread and are there a moment after the window: see the tags below)
        let places_loaded = places.loaded;
        let rail = self.sidebar_rail;
        let explorer_look = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let section_divider = if p.dark { p.divider } else { gpui_kit::rgb(0xD1D1D1).into() };
        // The Windows look's scrollbar, as washes over the sidebar instead of greys of their own: on the plain window they come out
        // as the greys they were (track 303030 / F0F0F0, thumb 606060 / B8B8B8, under the pointer A0A0A0 / 5E5E5E), and over a
        // background colour or picture they take its tone (issue 321: a grey strip stood on a green window).
        let wash = |dark: f32, light: f32| if p.dark { gpui_kit::hsla(0., 0., 1., dark) } else { gpui_kit::hsla(0., 0., 0., light) };
        let scrollbar_track = wash(0.072, 0.059);
        let scrollbar_thumb = wash(0.232, 0.233);
        let scrollbar_thumb_hover = wash(0.541, 0.608);
        let no_fill = gpui_kit::hsla(0., 0., 0., 0.);
        let sidebar_scroll = self.side_tree.scroll_handle().clone();
        let sidebar_scrollable = sidebar_scroll.max_offset().y > px(0.);
        // The Windows look's wide scrollbar with its track and arrows only where Windows itself draws scrollbars always (Settings ›
        // Accessibility › Visual effects); otherwise the thin one that shows while scrolling, as Explorer's own and our list's (issue
        // 419: it stood there wide whatever that setting said).
        let classic_bar = explorer_look && sidebar_scrollable && rf_win::scrollbars::always_shown();
        // (Stephen's patch: a click on a section's heading folds it shut or open again; the rail has no headings to click, so there
        // every section stays open)
        let collapsed_list = cx.global::<crate::settings::Settings>().sidebar_collapsed.clone();
        let collapsed = |key: &str| !rail && collapsed_list.iter().any(|c| c == key);
        // (Stephen's patch) the heading just clicked: its rows slide shut (or open) with its chevron, over Fluent's 167 ms. How much of
        // each of its rows shows (0..=1), while it folds; its rows are built until they are gone.
        let folding = SECTION_TURN.with(|s| s.get()).filter(|(_, since)| since.elapsed() < crate::motion::FAST && crate::motion::enabled());
        let fv = |key: &str| -> Option<f32> {
            let (k, since) = folding?;
            (k == key).then(|| {
                let t = crate::motion::progress(since, crate::motion::FAST, crate::motion::ease_enter);
                if collapsed(key) { 1.0 - t } else { t }
            })
        };
        let hidden_rows = |key: &str| collapsed(key) && fv(key).is_none();
        let header = |key: &'static str, t: &'static str| -> AnyElement {
            if rail {
                let d = div().mx_2().my_2().h(px(1.));
                return if explorer_look { d.flex_shrink_0().bg(section_divider) } else { d.bg(p.divider) }.into_any_element();
            }
            let folded = collapsed(key);
            let hover = p.hover;
            // (the heading just clicked: its chevron turns a quarter, `crate::motion`)
            let turn = SECTION_TURN
                .with(|s| s.get())
                .filter(|(k, _)| *k == key)
                .map(|(_, since)| crate::motion::progress(since, crate::motion::FAST, crate::motion::ease_point))
                .filter(|t| *t < 1.0);
            let chevron = match turn {
                Some(t) => {
                    let quarter = if folded { 1.0 - t } else { t };
                    Icon::new(L::ChevronRight).size(px(12.)).flex_shrink_0().rotate(radians(std::f32::consts::FRAC_PI_2 * quarter))
                }
                None => Icon::new(if folded { L::ChevronRight } else { L::ChevronDown }).size(px(12.)).flex_shrink_0(),
            };
            let d = h_flex()
                .id(SharedString::from(format!("sb-head-{key}")))
                .px_2()
                .pt_3()
                .pb_1()
                .gap_1()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .cursor_pointer()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_tertiary)
                .hover(move |s| s.bg(hover))
                .child(div().flex_1().min_w_0().child(t))
                .child(chevron)
                .on_click(move |_, _, cx| {
                    SECTION_TURN.with(|s| s.set(Some((key, std::time::Instant::now()))));
                    crate::settings::update(cx, move |s| {
                        if let Some(i) = s.sidebar_collapsed.iter().position(|c| c == key) {
                            s.sidebar_collapsed.remove(i);
                        } else {
                            s.sidebar_collapsed.push(key.to_string());
                        }
                    })
                });
            if explorer_look { d.flex_shrink_0().into_any_element() } else { d.into_any_element() }
        };
        // (a heading's chevron is turning: frames until it has turned, then none)
        if SECTION_TURN.with(|s| s.get()).is_some_and(|(_, since)| since.elapsed() < crate::motion::FAST && crate::motion::enabled()) {
            if self.section_ticker.is_none() {
                crate::motion::drive(&mut self.section_ticker, crate::motion::FAST, cx);
            }
        } else {
            SECTION_TURN.with(|s| s.set(None));
            self.section_ticker = None;
        }
        // the "drop here to pin" row lives as long as a file drag does
        if !cx.has_active_drag() {
            self.sidebar_ext_drag = false;
        }
        let ext_drag = self.sidebar_ext_drag;
        let (drop_bg, drop_border) = (p.selection, p.accent);
        let mut col = v_flex()
            .id("sidebar")
            .w_full()
            .flex_1()
            .min_h_0()
            .gap_0p5()
            .overflow_y_scroll()
            .track_scroll(&sidebar_scroll)
            // (Stephen's patch: the rows run on to the sidebar's edge, as Explorer's do; the room for the scrollbar is kept only where
            // Windows always shows scrollbars)
            .when(explorer_look, |d| d.pl(px(2.)).pr(px(4.)).py_2().scrollbar_width(px(if classic_bar { 20. } else { 0. })))
            .when(!explorer_look, |d| d.px_2().py_1())
            .on_drag_move::<ExternalPaths>(cx.listener(|this, ev: &DragMoveEvent<ExternalPaths>, _, cx| {
                if !this.sidebar_ext_drag {
                    this.sidebar_ext_drag = true;
                    cx.notify();
                }
                // near the list's top or bottom edge it scrolls, so that a place out of view can be dropped on (issue 301)
                let (top, bottom, at) = (f32::from(ev.bounds.top()), f32::from(ev.bounds.bottom()), ev.event.position);
                let inside = ev.bounds.contains(&at);
                this.sidebar_drag_edge(drag_edge(inside, top, bottom, f32::from(at.y)), cx);
            }));
        // Home and the pinned folders. With the folder tree on they stand above the sidebar's scrolling part and stay in view while the
        // tree is scrolled (issue 177: "the Pinned section is pushed out of view when the user scrolls down the folder tree"); a long
        // list of pins scrolls on its own, in at most 45% of the sidebar.
        let mut head = v_flex()
            .id("sidebar-pins")
            .w_full()
            // (Stephen's patch: in the Windows look no gap between rows, as in the folder tree)
            .when(!explorer_look, |d| d.gap_0p5())
            .when(explorer_look, |d| d.flex_shrink_0())
            .on_drag_move::<ExternalPaths>(cx.listener(|this, _: &DragMoveEvent<ExternalPaths>, _, cx| {
                if !this.sidebar_ext_drag {
                    this.sidebar_ext_drag = true;
                    cx.notify();
                }
            }));
        // (Stephen's patch: Settings > Sidebar hides any section; this is Home's)
        let section_on = |k: &str| !cx.global::<crate::settings::Settings>().sidebar_hidden.iter().any(|h| h == k);
        let home_on = section_on("home");
        let pinned_on = section_on("pinned");
        let devices_on = section_on("devices");
        let recycle_on = section_on("recycle");
        let gallery_on = section_on("gallery");
        let mut sec_home = v_flex().w_full().flex_shrink_0();
        if home_on {
        sec_home = sec_home.child(self.sidebar_item(
            "sb-home".into(),
            L::House,
            p.accent,
            t!("Ana Sayfa").into(),
            Location::Home,
            cur == Location::Home,
            false,
            None,
            p,
            cx,
            &["user-home", "folder-home"],
        ));
        }
        // (Stephen's patch) the Gallery, under Home as in Explorer: the Pictures library's pictures and videos (Settings > Sidebar hides it)
        if home_on
            && gallery_on
            && let Some(loc) = crate::places::gallery_location()
        {
            let active = cur == loc;
            sec_home = sec_home.child(self.sidebar_item("sb-gallery".into(), L::Images, p.accent, crate::i18n::t("Gallery").to_string(), loc, active, false, None, p, cx, OWN_PICTURE));
        }
        // (Stephen's patch: in the Windows look the cloud drives stand under Home, as in Explorer's navigation pane; WSL stays below)
        // (they belong to Home, every one of them, whatever the look; Settings > Sidebar chooses which are shown)
        let clouds_on_top = home_on;
        // (with the folder tree on they are a little tree of their own here, each opening like any folder)
        let cloud_tree = if clouds_on_top { self.cloud_tree(&cur, false, rail, cx) } else { None };
        if let Some(tree) = cloud_tree {
            // (no shrinking: the tree is a box as tall as its rows, and squeezed its rows lay over what follows)
            sec_home = sec_home.child(div().w_full().flex_shrink_0().child(tree));
        } else if clouds_on_top {
            let top = visible_places(self.places.read(cx).top_cloud.clone(), &cx.global::<crate::settings::Settings>().hidden_places);
            for (i, c) in top.into_iter().enumerate() {
                let loc = Location::Path(c.path.clone());
                let active = cur == loc;
                sec_home = sec_home.child(self.sidebar_item(("sb-cloud-top", i).into(), c.icon, p.accent, crate::i18n::td(&c.title), loc, active, false, None, p, cx, CLOUD_NAMES));
            }
        }
        if !rail && explorer_look {
            sec_home = sec_home.child(div().mx_2().my_2().h(px(1.)).flex_shrink_0().bg(section_divider));
        }
        // Dropping folders on the header pins them. While files are dragged the header itself says so, in its own place and at its
        // own height. (It was a row of its own under the pins, which came with the drag and pushed everything below it down:
        // what one was aiming at moved. Issue 301.)
        let pin_header = if ext_drag && !rail {
            div()
                .px_2()
                .pt_3()
                .pb_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.accent)
                .when(explorer_look, |d| d.flex_shrink_0())
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(Icon::new(L::Pin).size(px(12.)).flex_shrink_0())
                        .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(t!("Sabitlemek için buraya bırakın"))),
                )
                .into_any_element()
        } else {
            header("pinned", t!("Sabitlenenler"))
        };
        let mut sec_pinned = v_flex().w_full().flex_shrink_0();
        if pinned_on {
        sec_pinned = sec_pinned.child(
            div()
                .id("sb-pin-header")
                .flex_shrink_0()
                .rounded(theme::RADIUS_SM)
                .child(pin_header)
                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.pin_dropped(paths, cx))),
        );
        }
        let accent = p.accent;
        // the open folder is already a selected row of the sidebar (a pinned folder or a drive): the tree draws no second selection
        let mut shown_elsewhere = pinned.iter().any(|f| cur == Location::Path(f.path.clone()));
        let pinned = if hidden_rows("pinned") || !pinned_on { Vec::new() } else { pinned };
        for (i, f) in pinned.into_iter().enumerate() {
            let loc = Location::Path(f.path.clone());
            let active = cur == loc;
            let title = crate::i18n::td(&f.title);
            let drag = PinDrag { ix: i, path: f.path.clone(), title: title.clone().into() };
            let target_path = f.path.clone();
            let item = self.sidebar_item(("sb-pin", i).into(), f.icon, p.accent, title, loc, active, true, None, p, cx, crate::icon_theme::FOLDER_NAMES);
            // drag a pin onto another to reorder
            sec_pinned = sec_pinned.child(fold_row(
                fv("pinned"),
                div()
                    .id(("sb-pin-wrap", i))
                    .when(explorer_look, |d| d.flex_shrink_0())
                    .on_drag(drag, |d: &PinDrag, _, _, cx| cx.new(|_| d.clone()))
                    .drag_over::<PinDrag>(move |s, d: &PinDrag, _, _| {
                        // moving down inserts after the target, moving up before it
                        if d.ix < i { s.border_b_2().border_color(accent) } else { s.border_t_2().border_color(accent) }
                    })
                    .on_drop(cx.listener(move |this, d: &PinDrag, _, cx| this.move_pin(&d.path, &target_path, cx)))
                    .child(item),
            ));
        }
        // (the narrow rail has no header to say it in: there the row stays)
        if ext_drag && rail {
            sec_pinned = sec_pinned.child(
                h_flex()
                    .id("sb-pin-drop")
                    .min_h(px(32.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .border_1()
                    .border_dashed()
                    .border_color(p.divider)
                    .text_sm()
                    .text_color(p.text_tertiary)
                    .child(Icon::new(L::Pin).size(px(16.)).flex_shrink_0())
                    .when(!rail, |d| d.child(t!("Sabitlemek için buraya bırakın")))
                    .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg).border_color(drop_border))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.pin_dropped(paths, cx))),
            );
        }
        let pins_apart = self.shows_tree(rail) && !explorer_look;
        if explorer_look && !pins_apart {
            sec_pinned = sec_pinned.child(div().mx_2().my_2().h(px(1.)).flex_shrink_0().bg(section_divider));
        }
        // (Stephen's patch: the sections in the order chosen in Settings > Sidebar; Home and Pinned stand above the rest only where
        // they are kept in view while the tree scrolls)
        let mut sections: Vec<(&'static str, AnyElement)> = Vec::new();
        if pins_apart {
            head = head.child(sec_home).child(sec_pinned);
        } else {
            sections.push(("home", sec_home.into_any_element()));
            sections.push(("pinned", sec_pinned.into_any_element()));
        }
        let pins_top = if pins_apart {
            Some(
                head.px_2()
                    .pt_1()
                    .pb_1()
                    .flex_shrink_0()
                    .max_h(relative(0.45))
                    .overflow_y_scroll()
                    .border_b_1()
                    .border_color(if explorer_look { section_divider } else { p.divider }),
            )
        } else {
            col = col.child(head);
            None
        };
        // the folder tree stands right under the pinned folders, above the drives and the tags (where the user asked for it: the
        // tree is what one works in, the drives and tags are looked at less often)
        let hidden = cx.global::<crate::settings::Settings>().sidebar_hidden.clone();
        let shown = |k: &str| !hidden.iter().any(|h| h == k);
        // (with the folder tree on, the drives are the tree's roots: the user found the second list of them needless)
        let drives = if shown("drives") && !self.shows_tree(rail) { drives } else { Vec::new() };
        shown_elsewhere |= drives.iter().any(|d| cur == Location::Path(d.root.clone()));
        // (Stephen's patch: with the tree on, the section is still "This PC", foldable like the others, and the drives are the tree's
        // roots, each with its bar of how full it is)
        let tree_here = self.shows_tree(rail);
        let mut sec_drives = v_flex().w_full().flex_shrink_0();
        let (with_tree, tree_part) = self.append_tree(col, &cur, shown_elsewhere, rail, header("drives", t!("Bu bilgisayar")), hidden_rows("drives"), fv("drives"), p, cx);
        col = with_tree;
        sec_drives = sec_drives.children(tree_part);
        // the user's own places of the Drives section, after the drives (issue 408)
        let drive_places: Vec<PathBuf> = if shown("drives") { cx.global::<crate::settings::Settings>().drive_places.clone() } else { Vec::new() };
        if !tree_here && (!drives.is_empty() || !drive_places.is_empty()) {
            // (Stephen's patch: the section is called as in Explorer)
            sec_drives = sec_drives.child(header("drives", t!("Bu bilgisayar")));
        }
        let (drives, drive_places) = if hidden_rows("drives") { (Vec::new(), Vec::new()) } else { (drives, drive_places) };
        let space_numbers = cx.global::<crate::settings::Settings>().sidebar_drive_space;
        for (i, d) in drives.into_iter().enumerate() {
            let loc = Location::Path(d.root.clone());
            let active = cur == loc;
            let frac = d.used_fraction();
            let bar = (d.total > 0).then(|| {
                let line = div()
                    .mt(px(5.))
                    .h(px(2.))
                    .w_full()
                    .rounded_full()
                    .bg(p.pressed)
                    .child(div().h_full().rounded_full().bg(if frac > 0.9 { p.danger } else { p.accent }).w(relative(frac)));
                if !space_numbers {
                    return line.into_any_element();
                }
                // (issue 167: "together with the visual size and usage bars, also numbers (example "238/500 GB")")
                v_flex()
                    .w_full()
                    .child(line)
                    .child(div().mt(px(2.)).text_xs().text_color(p.text_tertiary).whitespace_nowrap().child(drive_space_text(d.total, d.free)))
                    .into_any_element()
            });
            sec_drives = sec_drives.child(fold_row(fv("drives"), self.sidebar_item(
                ("sb-drive", i).into(),
                places::drive_icon(&d),
                p.text_secondary,
                crate::places::drive_name(&d),
                loc,
                active,
                false,
                bar,
                p,
                cx,
                places::drive_icon_names(d.kind),
            )));
        }
        for (i, path) in drive_places.into_iter().enumerate() {
            let loc = Location::Path(path.clone());
            let active = cur == loc;
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string_lossy().into_owned());
            sec_drives = sec_drives.child(fold_row(fv("drives"), self.sidebar_item(
                ("sb-drive-place", i).into(),
                L::Folder,
                theme::kind_color(crate::icons::Category::Folder, p.dark),
                name,
                loc,
                active,
                false,
                None,
                p,
                cx,
                crate::icon_theme::FOLDER_NAMES,
            )));
        }
        sections.push(("drives", sec_drives.into_any_element()));
        // phones and cameras under This PC (issue 49: "The phone also doesn't show up as a location in sidebar"); they are no roots of
        // the folder tree, so they are listed with the tree on too
        // (Stephen's patch: less the devices taken off one by one, right click > Hide from sidebar or Settings > Sidebar)
        let off = cx.global::<crate::settings::Settings>().hidden_devices.clone();
        let devices: Vec<_> = if shown("drives") && devices_on {
            self.places.read(cx).devices.iter().filter(|d| !crate::places::device_hidden(&off, &d.parsing)).cloned().collect()
        } else {
            Vec::new()
        };
        // (Stephen's patch: a phone or tablet linked through Windows' Phone Link has a Cross Device folder; it is a device, not a cloud)
        let linked: Vec<crate::places::Pinned> = if shown("drives") && devices_on {
            // (and the WSL distributions: Stephen's patch)
            self.places
                .read(cx)
                .cloud
                .iter()
                .filter(|c| crate::places::is_cross_device(&c.path) || crate::places::is_wsl(&c.path))
                .filter(|c| !crate::places::device_hidden(&off, &c.path.to_string_lossy()))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let mut sec_devices = v_flex().w_full().flex_shrink_0();
        if !devices.is_empty() || !linked.is_empty() {
            sec_devices = sec_devices.child(header("devices", t!("Cihazlar")));
            for (i, d) in devices.into_iter().enumerate().filter(|_| !hidden_rows("devices")) {
                let loc = Location::Shell { parsing: d.parsing.clone(), name: d.name.clone() };
                let active = cur == loc;
                let (key, name, place) = (d.parsing.clone(), d.name.clone(), loc.clone());
                let row = self.sidebar_item(("sb-dev", i).into(), L::Usb, p.text_secondary, d.name.clone(), loc, active, false, None, p, cx, &["drive-removable-media"]);
                // (a phone has no path, so no folder menu: a short one of its own)
                let row = div().w_full().flex_shrink_0().child(row).on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.device_menu(key.clone(), name.clone(), place.clone(), window, cx);
                    }),
                );
                sec_devices = sec_devices.child(fold_row(fv("devices"), row));
            }
            let device_tree = if hidden_rows("devices") || linked.is_empty() { None } else { self.device_tree(&cur, false, rail, cx) };
            let linked = if device_tree.is_some() { Vec::new() } else { linked };
            if let Some(tree) = device_tree {
                let el = match fv("devices") {
                    Some(v) => {
                        let h = tree.read(cx).total_h().min(1200.);
                        div().w_full().flex_shrink_0().h(px(h * v)).overflow_hidden().opacity(v).child(tree)
                    }
                    None => div().w_full().flex_shrink_0().child(tree),
                };
                sec_devices = sec_devices.child(el);
            }
            for (i, d) in linked.into_iter().enumerate().filter(|_| !hidden_rows("devices")) {
                let loc = Location::Path(d.path.clone());
                let active = cur == loc;
                let wsl = crate::places::is_wsl(&d.path);
                let (icon, names): (L, &'static [&'static str]) =
                    if wsl { (L::SquareTerminal, &["utilities-terminal", "terminal"]) } else { (L::Smartphone, &["phone", "drive-removable-media"]) };
                sec_devices = sec_devices.child(fold_row(fv("devices"), self.sidebar_item(("sb-linked", i).into(), icon, p.text_secondary, d.title.clone(), loc, active, false, None, p, cx, names)));
            }
        }
        sections.push(("devices", sec_devices.into_any_element()));
        let mut sec_libraries = v_flex().w_full().flex_shrink_0();
        let libraries = self.places.read(cx).libraries.clone();
        // Libraries duplicate the pinned folders: off unless turned on in Settings. (Stephen's patch: it has Desktop, Downloads,
        // Documents, Pictures, Music and Videos, then what was added in Settings > Sidebar: a Windows library or any folder, each with
        // its own picture)
        if places_loaded && cx.global::<crate::settings::Settings>().show_libraries {
            sec_libraries = sec_libraries.child(header("libraries", t!("Kütüphaneler")));
            let mut rows: Vec<(String, Location, &'static [&'static str])> = crate::places::default_library_folders()
                .into_iter()
                .map(|d| {
                    let name = rf_win::localized::label_if_known(&d).map(|n| n.to_string()).unwrap_or_else(|| rf_core::history::display_name(&d));
                    (name, Location::Path(d), crate::icon_theme::FOLDER_NAMES)
                })
                .collect();
            for extra in cx.global::<crate::settings::Settings>().extra_libraries.clone() {
                let path = std::path::PathBuf::from(&extra);
                let is_lib = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("library-ms"));
                if is_lib {
                    if let Some(l) = libraries.iter().find(|l| l.file.as_os_str().eq_ignore_ascii_case(path.as_os_str())) {
                        rows.push((l.name.clone(), Location::Library { file: l.file.clone(), name: l.name.clone() }, OWN_PICTURE));
                    }
                } else {
                    let name = rf_win::localized::label_if_known(&path).map(|n| n.to_string()).unwrap_or_else(|| rf_core::history::display_name(&path));
                    rows.push((name, Location::Path(path), OWN_PICTURE));
                }
            }
            for (i, (name, loc, names)) in rows.into_iter().enumerate().filter(|_| !hidden_rows("libraries")) {
                let active = cur == loc;
                sec_libraries = sec_libraries.child(fold_row(fv("libraries"), self.sidebar_item(("sb-lib", i).into(), L::Library, p.accent, name, loc, active, false, None, p, cx, names)));
            }
        }
        sections.push(("libraries", sec_libraries.into_any_element()));
        let mut sec_network = v_flex().w_full().flex_shrink_0();
        let network = self.places.read(cx).network.clone();
        if !network.is_empty() && shown("network") {
            sec_network = sec_network.child(header("network", t!("Ağ")));
            for (i, (name, target)) in network.into_iter().enumerate().filter(|_| !hidden_rows("network")) {
                let loc = Location::Path(target);
                let active = cur == loc;
                sec_network = sec_network.child(fold_row(fv("network"), self.sidebar_item(("sb-net", i).into(), L::Network, p.text_secondary, name, loc, active, false, None, p, cx, &["folder-network", "folder-remote", "network-server"])));
            }
        }
        sections.push(("network", sec_network.into_any_element()));
        let mut sec_tags = v_flex().w_full().flex_shrink_0();
        // The tags are known at once, the pins and drives above them a moment later: drawn before those, the coloured tag rows stood
        // at the top of the sidebar for the first 90 ms of a cold start and then jumped down (seen frame by frame: a user's report of
        // a red and blue flash when a folder is opened with the app closed). They wait for the places.
        let tag_defs = if shown("tags") && places_loaded { cx.global::<crate::tags::Tags>().0.defs.clone() } else { Vec::new() };
        if !tag_defs.is_empty() {
            sec_tags = sec_tags.child(header("tags", t!("Etiketler")));
        }
        let tag_defs = if hidden_rows("tags") { Vec::new() } else { tag_defs };
        let tags_fold = fv("tags");
        for d in tag_defs {
            let loc = Location::Tag(d.id);
            let active = cur == loc;
            sec_tags = sec_tags.child(fold_row(tags_fold, self.sidebar_item(
                ("sb-tag", d.id as usize).into(),
                L::Tag,
                crate::tags::color(d.color),
                crate::i18n::td(&d.name),
                loc,
                active,
                false,
                None,
                p,
                cx,
                &[],
            )));
        }
        sections.push(("tags", sec_tags.into_any_element()));
        let mut sec_recycle = v_flex().w_full().flex_shrink_0();
        sec_recycle = sec_recycle.child(div().h_2().when(explorer_look, |d| d.flex_shrink_0()));
        // HyperDownload's page, when the add-on is installed (above the Recycle Bin)
        if self.hd_installed {
            sec_recycle = sec_recycle.child(self.sidebar_item(
                "sb-downloads".into(),
                L::ArrowDownToLine,
                crate::downloads_view::ember(),
                "HyperDownload".into(),
                Location::Downloads,
                cur == Location::Downloads,
                false,
                None,
                p,
                cx,
                &["folder-downloads", "user-downloads"],
            ));
        }
        if recycle_on {
        sec_recycle = sec_recycle.child(self.sidebar_item(
            "sb-recycle".into(),
            L::Trash,
            p.text_secondary,
            t!("Geri Dönüşüm Kutusu").into(),
            Location::RecycleBin,
            cur == Location::RecycleBin,
            false,
            None,
            p,
            cx,
            &["user-trash"],
        ));
        }
        sections.push(("recycle", sec_recycle.into_any_element()));
        let order = crate::settings::sidebar_order(&cx.global::<crate::settings::Settings>().sidebar_order);
        for key in order {
            if let Some(ix) = sections.iter().position(|(k, _)| *k == key) {
                let (_, el) = sections.remove(ix);
                col = col.child(el);
            }
        }
        let settings = self.sidebar_item(
            "sb-settings".into(),
            L::Settings,
            p.text_secondary,
            t!("Ayarlar").into(),
            Location::Settings,
            cur == Location::Settings,
            false,
            None,
            p,
            cx,
            &[],
        );
        // Files: Settings stays at the bottom of the sidebar, under a divider (unless it is a button of its own, in the address row)
        let settings_on_bar = cx.global::<crate::settings::Settings>().toolbar_extra.iter().any(|k| k == "settings");
        v_flex()
            .w(px(if self.sidebar_rail { RAIL_W } else { self.sidebar_w }))
            .h_full()
            .when(explorer_look, |d| d.bg(p.sidebar_bg))
            .child(
                v_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .children(pins_top)
                    .child(col)
                    // the folder tree's sideways bar, while a deep row has the tree moved or able to move (issue 359)
                    .children((!rail).then(|| self.tree_sideways_bar(if classic_bar { 20. } else { 0. }, scrollbar_thumb, scrollbar_thumb_hover, cx)).flatten())
                    // the Windows look's scrollbar, only while there is something to scroll (issue 229: it stood there with nothing to
                    // scroll, a thumb drawn on an empty track)
                    .when(explorer_look && sidebar_scrollable && !classic_bar, |d| {
                        d.child(
                            gpui_kit::component::scroll::Scrollbar::vertical(&sidebar_scroll)
                                .id(if rail { "sidebar-scrollbar-rail" } else { "sidebar-scrollbar" })
                                .mode(crate::folder_view::scrollbar_mode())
                                .viewport_from_layout(),
                        )
                    })
                    .when(classic_bar, |d| d.child(
                        div()
                            .id("sidebar-scrollbar-track")
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(px(20.))
                            .bg(scrollbar_track)
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if this.sidebar_scroll_hovered != *hovered {
                                    this.sidebar_scroll_hovered = *hovered;
                                    cx.notify();
                                }
                            }))
                            .child(
                                gpui_kit::component::scroll::Scrollbar::vertical(&sidebar_scroll)
                                    .id(if rail { "sidebar-scrollbar-rail" } else { "sidebar-scrollbar" })
                                    .mode(gpui_kit::component::scroll::ScrollbarMode::Always)
                                    .viewport_from_layout()
                                    .styles(|styles| {
                                        styles
                                            // (the strip under it is the track: a second wash here would double it)
                                            .track(|track| track.width(px(20.)).bg(no_fill))
                                            .track_hover(|track| track.width(px(20.)).bg(no_fill))
                                            .track_active(|track| track.width(px(20.)).bg(no_fill))
                                            .thumb(|thumb| thumb.width(px(6.)).inset(px(7.)).bg(scrollbar_thumb))
                                            .thumb_hover(|thumb| thumb.width(px(8.)).inset(px(6.)).bg(scrollbar_thumb_hover))
                                            .thumb_active(|thumb| thumb.width(px(8.)).inset(px(6.)).bg(scrollbar_thumb_hover))
                                    }),
                            )
                            .when(self.sidebar_scroll_hovered, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .right_0()
                                        .h(px(14.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(Icon::new(L::ChevronUp).size(px(10.)).text_color(p.text_tertiary)),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .bottom_0()
                                        .left_0()
                                        .right_0()
                                        .h(px(14.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(Icon::new(L::ChevronDown).size(px(10.)).text_color(p.text_tertiary)),
                                )
                            }),
                    )),
            )
            // (the Explorer look: the line runs the sidebar's whole width, under the scrollbar's track too; inset, it stopped 8 px short
            // of the track's right edge and left a notch in the corner, issue 229)
            // (not while Settings is the command bar's button: issue 295)
            // (Stephen's patch: Settings is in the menu of the window's corner button, not at the bottom of the sidebar)
            .when(false && !settings_on_bar, |d| {
                d.child(div().when(!explorer_look, |d| d.mx_2()).h(px(1.)).when(explorer_look, |d| d.flex_shrink_0()).bg(p.divider))
                    .child(div().px_2().py_1().child(settings))
            })
    }

    fn render_statusbar(&mut self, p: &Palette, strip_bar_w: Option<f32>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tab = self.active_tab().read(cx);
        let count = tab.item_count();
        let (sel, sel_size, has_dir) = tab.selection_summary();
        let loading = tab.loading;
        let ms = tab.load_ms;
        let in_folder = tab.location().path().is_some() || matches!(tab.location(), Location::Tag(_) | Location::Library { .. });
        let git = tab.git.clone();
        // Settings → Developer tools → "Open in editor" button
        let ide_button = {
            let prefs = cx.global::<crate::settings::Settings>();
            let show = match prefs.ide_button {
                crate::settings::IdePref::Always => true,
                crate::settings::IdePref::GitRepos => git.is_some(),
                crate::settings::IdePref::Never => false,
            };
            let dir = tab.location().path().map(Path::to_path_buf);
            let ide = prefs.ide_path.clone();
            (show && dir.is_some()).then(|| {
                let dir = dir.unwrap();
                h_flex()
                    .id("open-ide")
                    .h(px(22.))
                    .px_2()
                    .gap_1()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .hover(|s| s.bg(p.hover).text_color(p.text))
                    .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Klasörü düzenleyicide aç")).build(w, cx))
                    .child(Icon::new(L::Code).size(px(12.)))
                    .child(t!("Aç"))
                    .on_click(move |_, _, _| open_in_ide(dir.clone(), ide.clone()))
            })
        };
        let mut left = h_flex().gap_3();
        let mut busy = false;
        if in_folder {
            left = left.child(crate::i18n::items(count));
            if sel > 0 {
                let s = if has_dir || sel_size == 0 {
                    crate::i18n::items_selected(sel)
                } else {
                    format!("{} · {}", crate::i18n::items_selected(sel), format::size(sel_size))
                };
                left = left.child(div().text_color(p.text).child(s));
            }
            if loading {
                // a search says which step it is on (issue 67)
                let text = tab.search_stage.map_or_else(|| t!("Yükleniyor…").to_string(), |s| s.text().to_string());
                left = left.child(text);
                busy = true;
            }
            // values being read for a sort or grouping by a property column
            if let Some(s) = tab.prop_status() {
                left = left.child(s);
                busy = true;
            }
        }
        // a running operation's strip, given what else this bar holds (it takes the room that is left)
        let strip = strip_bar_w.and_then(|bar_w| {
            let held = rf_core::transfer::BarContents {
                items: in_folder,
                selected: in_folder && sel > 0,
                busy,
                git: git.is_some(),
                ide: ide_button.is_some(),
                update: matches!(crate::installer::state(), crate::installer::State::Ready(_)),
            };
            crate::transfer_view::strip(&self.ops, p, rf_core::transfer::strip_room(bar_w, held), cx)
        });
        let perf = cx.global::<crate::settings::Settings>().show_perf_info;
        h_flex()
            .h(px(32.))
            .flex_shrink_0()
            .px_3()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(p.divider)
            .text_xs()
            .text_color(p.text_secondary)
            .child(left)
            // a running operation's progress (Settings → Aktarım ilerlemesi → Durum çubuğu)
            .children(strip)
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .children(git.map(|g| {
                        // Files-style git controls: ↑↓ (sync menu) and the branch (branch menu)
                        let view = self.active_tab().downgrade();
                        let (root, ahead, behind) = (g.root.clone(), g.ahead, g.behind);
                        let pill = |id: &'static str| {
                            h_flex()
                                .id(id)
                                .h(px(22.))
                                .px_2()
                                .gap_1()
                                .items_center()
                                .rounded(theme::RADIUS_SM)
                                .hover(|s| s.bg(p.hover).text_color(p.text))
                                .active(|s| s.bg(p.pressed))
                        };
                        let (v1, r1) = (view.clone(), root.clone());
                        let changes = (!g.is_clean()).then(|| {
                            div().text_color(p.text_tertiary).child(format!("{} {}", g.files.len(), t!("değişiklik")))
                        });
                        h_flex()
                            .gap_1()
                            .items_center()
                            .children(changes)
                            .child(
                                pill("git-sync")
                                    .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Çek / Gönder / Eşitle")).build(w, cx))
                                    .child(Icon::new(L::ArrowDownUp).size(px(12.)))
                                    .child(format!("{behind} / {ahead}"))
                                    .on_click(move |ev: &ClickEvent, window, cx| {
                                        crate::git_ui::sync_menu(v1.clone(), r1.clone(), ahead, behind, ev.position(), window, cx)
                                    }),
                            )
                            .child(
                                pill("git-branch")
                                    .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Dallar")).build(w, cx))
                                    .child(Icon::new(L::GitBranch).size(px(12.)))
                                    .child(g.branch.clone())
                                    .on_click(move |ev: &ClickEvent, window, cx| {
                                        crate::git_ui::branch_menu(view.clone(), root.clone(), ev.position(), window, cx)
                                    }),
                            )
                    }))
                    .children(ide_button)
                    // a downloaded update: one click restarts into it
                    .children(matches!(crate::installer::state(), crate::installer::State::Ready(_)).then(|| {
                        h_flex()
                            .id("update-ready")
                            .h(px(22.))
                            .px_2()
                            .gap_1()
                            .items_center()
                            .rounded(theme::RADIUS_SM)
                            .text_color(p.accent)
                            .hover(|s| s.bg(p.hover))
                            .child(Icon::new(L::RefreshCw).size(px(12.)))
                            .child(t!("Güncelleme hazır"))
                            .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Yeniden başlat ve güncelle")).build(w, cx))
                            .on_click(|_, _, _| {
                                std::thread::spawn(crate::installer::restart_to_update);
                            })
                    }))
                    .children(ms.filter(|_| in_folder && perf).map(|ms| format!("{ms} ms")))
                    .children(perf.then(|| render_backend_badge(p))),
            )
    }
}

/// Title bar: width of the leading corner button, tab width range.
const TITLEBAR_LEAD: f32 = 32.;
/// New tab: the "+" box grows to a tab, then the next "+" slides out from behind it.
const TAB_ANIM_MS: u64 = 200;
const PLUS_ANIM_MS: u64 = 160;
/// Dragged files held over a tab this long open it (Explorer uses about the same).
const DRAG_HOVER_MS: u64 = 500;
const TAB_MIN_W: f32 = 72.;
const TAB_MAX_W: f32 = 220.;
/// A tab's width besides its name: the padding, the icon and its gap, the close button and its gap.
const TAB_CHROME_W: f32 = 12. + 14. + 8. + 8. + 22. + 4. + 2.;
/// The terminal button and its gap, on a tab that has one.
const TAB_TERMINAL_W: f32 = 22. + 8.;
const SIDEBAR_MIN: f32 = 160.;
/// The icons-only sidebar, and the width below which a drag collapses to it.
const RAIL_W: f32 = 56.;
/// The full sidebar's way out of the rail: the spring's time and how far it swings past its place (a little: it is a panel, not a
/// toy); and the time of its way back in, which has no swing.
const RAIL_OUT_MS: u64 = 240;
const RAIL_BOUNCE: f32 = 0.18;
const RAIL_IN_MS: u64 = 130;

/// The width of the sidebar that is coming out of the rail, for how far out it is (0: the rail's own width, 1: the full width;
/// past 1 while the spring swings, by a few px). Never narrower than the rail.
fn rail_peek_width(full: f32, shown: f32) -> f32 {
    (RAIL_W + (full - RAIL_W) * shown).max(RAIL_W)
}
const RAIL_SNAP: f32 = 120.;
const SIDEBAR_MAX: f32 = 420.;
const PREVIEW_MIN: f32 = 220.;
/// The widest a saved preview width is taken. While it is dragged the pane may grow as far as the list keeps its own minimum width
/// (720 px used to be the end: too narrow to read a whole PDF page, a user asked on Threads, 2026-11-18).
const PREVIEW_MAX: f32 = 2400.;

/// Drag payloads for the pane edges.
#[derive(Clone)]
struct ResizeSidebar;
#[derive(Clone)]
struct ResizePreview;
/// The divider between the two panes of a split tab.
#[derive(Clone)]
struct ResizeSplit;

/// The least and the most of a split tab the first pane may take.
const SPLIT_MIN: f32 = 0.15;
const SPLIT_MAX: f32 = 0.85;

/// The first pane's share for a pointer at `at` between `start` and `start + size` (the tab's left and width, or top and height).
fn split_share(at: f32, start: f32, size: f32) -> f32 {
    if size <= 0.0 { 0.5 } else { ((at - start) / size).clamp(SPLIT_MIN, SPLIT_MAX) }
}

struct ResizeGhost;
impl Render for ResizeGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// A thin invisible strip on a pane edge (`left` = on the pane's left edge) that starts a resize.
fn resize_handle<T: Clone + 'static>(id: &'static str, payload: T, left: bool) -> impl IntoElement {
    div()
        .id(id)
        .absolute()
        .top_0()
        .h_full()
        .w(px(6.))
        .when(left, |d| d.left(px(-3.)))
        // the sidebar's right edge: stay inside it, the content card is painted on top
        .when(!left, |d| d.right_0())
        .cursor_col_resize()
        // the press is the handle's alone: it reached the list and the preview under the handle too, which started a selection box
        // and dropped the previewed file (issue 202: "Resizing the preview pane ... starts selecting things and cancels the preview")
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_drag(payload, |_, _, _, cx| cx.new(|_| ResizeGhost))
}

/// For each tab's folder, the name of a folder above it that tells it apart from the other tabs' folders of the same name (issue 243:
/// two "Programs" tabs, one under ProgramData and one under the user's AppData): the nearest level whose name differs, up to five
/// levels; `None` for a tab whose folder name no other tab has, and for places that are no folder.
pub(crate) fn tab_hints(paths: &[Option<PathBuf>]) -> Vec<Option<String>> {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    let level = |p: &Path, up: usize| -> Option<String> { p.ancestors().nth(up).and_then(|a| a.file_name().or_else(|| a.to_str().map(std::ffi::OsStr::new))).map(|n| n.to_string_lossy().trim_end_matches('\\').to_string()) };
    paths
        .iter()
        .map(|me| {
            let me = me.as_deref()?;
            let mine = name(me)?;
            let others: Vec<&Path> = paths
                .iter()
                .flatten()
                .map(PathBuf::as_path)
                .filter(|o| name(o).as_deref() == Some(mine.as_str()) && !o.as_os_str().eq_ignore_ascii_case(me.as_os_str()))
                .collect();
            if others.is_empty() {
                return None;
            }
            (1..=5).find_map(|up| {
                let here = level(me, up)?;
                others.iter().all(|o| level(o, up).is_none_or(|t| !t.eq_ignore_ascii_case(&here))).then_some(here)
            })
        })
        .collect()
}

/// Toolbar tooltips (with shortcuts).
fn tooltip_text(id: &str) -> &'static str {
    match id {
        "back" => t!("Geri  (Alt+←)"),
        "fwd" => t!("İleri  (Alt+→)"),
        "up" => t!("Üst klasör  (Alt+↑)"),
        "refresh" => t!("Yenile  (F5)"),
        "settings" => t!("Ayarlar"),
        "hidden" => t!("Gizli öğeleri göster/gizle  (Ctrl+H)"),
        "terminal" => t!("Terminalde aç"),
        "sort" => t!("Sıralama ve gruplama"),
        "v-details" => t!("Detaylar  (Ctrl+Shift+1)"),
        "v-grid" => t!("Izgara  (Ctrl+Shift+2)"),
        "v-cols" => t!("Sütunlar  (Ctrl+Shift+3)"),
        "v-dual" => t!("Çift panel  (Ctrl+Shift+D)"),
        "v-preview" => t!("Önizleme paneli  (Alt+P)"),
        "v-shelf" => t!("Raf"),
        _ => "",
    }
}

/// Opens the files among `paths` in the text editor `editor` (Settings; empty: Notepad). Folders are left out. Notepad takes one
/// file a run, so it is started once per file (at most 20); any other editor gets them all in one run (they open as its tabs).
pub fn edit_in_text_editor(paths: Vec<PathBuf>, editor: String) {
    std::thread::spawn(move || {
        let files: Vec<PathBuf> = paths.into_iter().filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file())).collect();
        if files.is_empty() {
            return;
        }
        let notepad = editor.is_empty() || Path::new(&editor).file_name().is_some_and(|n| n.eq_ignore_ascii_case("notepad.exe"));
        let program = if editor.is_empty() { "notepad.exe".to_string() } else { editor };
        let runs: Vec<Vec<PathBuf>> = if notepad { files.into_iter().take(20).map(|f| vec![f]).collect() } else { vec![files] };
        for run in runs {
            // (the folder of the first file is the editor's working folder, as Explorer gives it)
            let dir = run[0].parent().map(Path::to_path_buf);
            let mut cmd = std::process::Command::new(&program);
            cmd.args(&run);
            if let Some(d) = dir {
                cmd.current_dir(d);
            }
            if let Err(e) = cmd.spawn() {
                log::warn!("edit in text editor ({program}): {e}");
                return;
            }
        }
    });
}

/// Drop onto a sidebar entry / breadcrumb segment: Explorer rules (same volume = move).
/// Opens `dir` in the user's editor (`ide` path, else VS Code's `code` launcher).
pub fn open_in_ide(dir: PathBuf, ide: String) {
    std::thread::spawn(move || {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let r = if ide.is_empty() {
            // "automatic": the first of the editors we know that is installed (`rf_win::editors`; looked for here, on this thread)
            match rf_win::editors::installed().first() {
                Some(editor) => std::process::Command::new(&editor.exe).arg(&dir).spawn(),
                // none of them: `code` on the PATH, as it always was (a .cmd launcher: through cmd, without a console window)
                None => std::process::Command::new("cmd").args(["/c", "code", "."]).current_dir(&dir).creation_flags(CREATE_NO_WINDOW).spawn(),
            }
        } else {
            std::process::Command::new(&ide).arg(&dir).spawn()
        };
        if let Err(e) = r {
            log::warn!("open in editor: {e}");
        }
    });
}

pub(crate) fn drop_files(paths: &ExternalPaths, dest: PathBuf, cx: &mut App) {
    drop_files_then(paths, dest, cx, |_| {});
}

/// [`drop_files`], then `after` once the transfer is over (a phone's folder is read again: nothing watches it).
pub(crate) fn drop_files_then(paths: &ExternalPaths, dest: PathBuf, cx: &mut App, after: impl FnOnce(&mut App) + 'static) {
    let sources: Vec<PathBuf> = paths.paths().to_vec();
    if sources.is_empty() {
        return;
    }
    let (ctrl, shift) = unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_SHIFT};
        (GetAsyncKeyState(VK_CONTROL.0 as i32) < 0, GetAsyncKeyState(VK_SHIFT.0 as i32) < 0)
    };
    // (a copy into the items' own folder is a duplicate of them, issue 219; a move there is nothing)
    if rf_win::dnd::is_invalid_drop_as(&sources, &dest, crate::ops::drop_transfer(&sources, &dest, ctrl, shift)) {
        return;
    }
    let sources = hold_archiver_drop(sources, &std::env::temp_dir());
    let kind = crate::ops::drop_transfer(&sources, &dest, ctrl, shift);
    crate::status_center::transfer_then(cx, kind, sources, dest, move |_, cx| after(cx));
}

/// Archivers hand a drop the files they extracted into a folder of their own under TEMP (7-Zip `7zE…`, WinRAR `Rar$DRa…`) and delete
/// that folder as soon as the drop returns. Our transfer starts after it (and after a "replace?" question) and found nothing: "The
/// system cannot find the file specified" (issue 139, 131). So while the drop is still going on such files are kept in rustyfiles'
/// own folder under TEMP, hard-linked (instant on the same volume, and the file lives on when the archiver deletes its name) or else
/// copied, and the transfer takes them from there. Anything else is returned as it was: a user's own files are never touched.
fn hold_archiver_drop(sources: Vec<PathBuf>, temp: &Path) -> Vec<PathBuf> {
    // (TEMP can be written short, `C:\Users\OZERO~1\...`, by one side and long by the other: both are compared in their long form)
    let long = |p: &Path| -> PathBuf {
        std::fs::canonicalize(p).map_or_else(|_| p.to_path_buf(), |c| PathBuf::from(c.to_string_lossy().trim_start_matches(r"\\?\").to_string()))
    };
    let temp_long = long(temp);
    let from_archiver = |p: &Path| {
        let p_long = long(p);
        [(p, temp), (p_long.as_path(), temp_long.as_path())].iter().any(|(p, t)| {
            p.strip_prefix(t).ok().and_then(|rest| rest.components().next()).is_some_and(|c| {
                let n = c.as_os_str().to_string_lossy().to_ascii_lowercase();
                n.starts_with("7z") || n.starts_with("rar$")
            })
        })
    };
    if sources.is_empty() || !sources.iter().all(|p| from_archiver(p)) {
        return sources;
    }
    let base = temp.join("rustyfiles-drops");
    // (the drops of earlier days: whatever a transfer left there, links that cost no room, or copies)
    if let Ok(old) = std::fs::read_dir(&base) {
        for e in old.flatten() {
            if e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > std::time::Duration::from_secs(24 * 3600))) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let here = base.join(stamp.to_string());
    let mut held = Vec::with_capacity(sources.len());
    for src in &sources {
        let Some(name) = src.file_name() else { return sources };
        let to = here.join(name);
        if let Err(e) = keep_tree(src, &to) {
            log::warn!("drop from an archiver: could not keep {}: {e}; the transfer takes it from where it is", src.display());
            return sources;
        }
        held.push(to);
    }
    log::info!("drop from an archiver: {} item(s) kept in {}", held.len(), here.display());
    held
}

/// `from` (a file or a folder) at `to`: files hard-linked, else copied; folders made and filled.
fn keep_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            keep_tree(&e.path(), &to.join(e.file_name()))?;
        }
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::hard_link(from, to).or_else(|_| std::fs::copy(from, to).map(|_| ()))
}

/// How near the top or bottom edge of the sidebar's list a drag starts scrolling it, and how far a step goes (one every 16 ms).
const EDGE_ZONE: f32 = 36.0;
const EDGE_STEP: f32 = 12.0;

/// Which way the sidebar's list scrolls for a drag at `y`: -1 up, 1 down, 0 not at all (outside the list, or away from its edges).
fn drag_edge(inside: bool, top: f32, bottom: f32, y: f32) -> i8 {
    if !inside {
        0
    } else if y - top < EDGE_ZONE {
        -1
    } else if bottom - y < EDGE_ZONE {
        1
    } else {
        0
    }
}

impl Workspace {
    /// A file drag is at an edge of the sidebar's list (`dir`: -1 top, 1 bottom) or has left it (0). While it rests there the list
    /// scrolls a step every 16 ms: the pointer need not move, as in Explorer. It ends when the drag does.
    fn sidebar_drag_edge(&mut self, dir: i8, cx: &mut Context<Self>) {
        let was = std::mem::replace(&mut self.sidebar_edge, dir);
        if dir == 0 || was != 0 {
            return;
        }
        self._sidebar_edge_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                let go = this
                    .update(cx, |this, cx| {
                        let dir = this.sidebar_edge;
                        if dir == 0 || !cx.has_active_drag() {
                            this.sidebar_edge = 0;
                            return false;
                        }
                        let scroll = this.side_tree.scroll_handle().clone();
                        let (now, most) = (scroll.offset(), scroll.max_offset());
                        // (the offset runs from 0 down to minus the most)
                        let y = (now.y - px(EDGE_STEP * dir as f32)).clamp(-most.y, px(0.));
                        if y != now.y {
                            scroll.set_offset(point(now.x, y));
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            }
        }));
    }
}

#[cfg(test)]
mod split_tests {
    use super::{SPLIT_MAX, SPLIT_MIN, split_share};

    #[test]
    fn the_divider_follows_the_pointer_and_stops_before_a_pane_is_gone() {
        assert_eq!(split_share(600.0, 100.0, 1000.0), 0.5);
        assert_eq!(split_share(350.0, 100.0, 1000.0), 0.25);
        assert_eq!(split_share(0.0, 100.0, 1000.0), SPLIT_MIN);
        assert_eq!(split_share(5000.0, 100.0, 1000.0), SPLIT_MAX);
        assert_eq!(split_share(10.0, 0.0, 0.0), 0.5, "a tab with no size yet");
    }
}

#[cfg(test)]
mod sidebar_edge_tests {
    use super::drag_edge;

    #[test]
    fn a_drag_near_an_edge_of_the_list_scrolls_it_and_one_elsewhere_does_not() {
        assert_eq!(drag_edge(true, 100.0, 700.0, 110.0), -1);
        assert_eq!(drag_edge(true, 100.0, 700.0, 690.0), 1);
        assert_eq!(drag_edge(true, 100.0, 700.0, 400.0), 0);
        assert_eq!(drag_edge(false, 100.0, 700.0, 110.0), 0, "over the file list, not the sidebar");
    }
}

#[cfg(test)]
mod archiver_drop_tests {
    use super::hold_archiver_drop;

    #[test]
    fn an_archivers_extracted_files_are_kept_after_it_deletes_them_and_other_files_are_left_alone() {
        let temp = std::env::temp_dir().join(format!("rf-archdrop-{}", std::process::id()));
        let seven = temp.join("7zE5A1B2C3D");
        std::fs::create_dir_all(seven.join("folder")).unwrap();
        std::fs::write(seven.join("doc.txt"), b"inside the archive").unwrap();
        std::fs::write(seven.join("folder").join("deep.txt"), b"deeper").unwrap();
        let held = hold_archiver_drop(vec![seven.join("doc.txt"), seven.join("folder")], &temp);
        assert!(held.iter().all(|p| p.starts_with(temp.join("rustyfiles-drops"))), "{held:?}");
        // the archiver deletes its folder when the drop returns: what the transfer will read is still there
        std::fs::remove_dir_all(&seven).unwrap();
        assert_eq!(std::fs::read(&held[0]).unwrap(), b"inside the archive");
        assert_eq!(std::fs::read(held[1].join("deep.txt")).unwrap(), b"deeper");
        // a user's own files (even under TEMP) go to the transfer as they are
        let own = temp.join("mine").join("notes.txt");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, b"x").unwrap();
        assert_eq!(hold_archiver_drop(vec![own.clone()], &temp), vec![own.clone()]);
        // and so does a drop that mixes the two
        assert_eq!(hold_archiver_drop(vec![own.clone(), temp.join("7zEother").join("a")], &temp).len(), 2);
        let _ = std::fs::remove_dir_all(&temp);
    }
}

/// Shows which device draws the window (hybrid renderer) and cycles Auto → GPU → CPU on click.
fn render_backend_badge(p: &Palette) -> impl IntoElement + use<> {
    use gpui_windows::hybrid::{self, RendererMode};
    let mode = hybrid::mode();
    let backend = hybrid::current_backend_label();
    let mode_label = match mode {
        RendererMode::Auto => t!("Oto"),
        RendererMode::Gpu => t!("Sabit"),
        RendererMode::Cpu => t!("Sabit"),
    };
    let is_cpu = backend == "CPU";
    h_flex()
        .id("renderer-badge")
        .px_2()
        .py_0p5()
        .gap_1()
        .items_center()
        .rounded_full()
        .bg(p.hover)
        .hover(|s| s.bg(p.pressed))
        .cursor_pointer()
        .child(Icon::new(if is_cpu { L::Cpu } else { L::Gauge }).size(px(12.)).text_color(if is_cpu { p.danger } else { p.accent }))
        .child(format!("{backend} · {mode_label}"))
        .on_click(|_, _, cx| {
            use crate::settings::RendererPref;
            let next = match hybrid::mode() {
                RendererMode::Auto => RendererPref::Gpu,
                RendererMode::Gpu => RendererPref::Cpu,
                RendererMode::Cpu => RendererPref::Auto,
            };
            crate::settings::update(cx, |s| s.renderer = next);
        })
}

/// "C:\Users\x" → [("C:", C:\), ("Users", C:\Users), ("x", C:\Users\x)]
fn breadcrumbs(path: &Path) -> Vec<(String, Location)> {
    let mut out = Vec::new();
    let mut acc = PathBuf::new();
    for comp in path.components() {
        acc.push(comp.as_os_str());
        if matches!(comp, std::path::Component::RootDir) {
            // merge the root separator into the drive crumb
            if let Some(last) = out.last_mut() {
                let (_, loc): &mut (String, Location) = last;
                *loc = Location::Path(acc.clone());
            }
            continue;
        }
        // (the cache only: this runs while drawing; FolderView::warm_labels fills it from a worker)
        let label = match rf_win::localized::label_if_known(&acc) {
            Some(l) => l.to_string(),
            None => rf_core::history::redact_credentials(comp.as_os_str().to_string_lossy().trim_end_matches('\\')),
        };
        out.push((label, Location::Path(acc.clone())));
    }
    out
}

fn parse_location(text: &str) -> Option<Location> {
    let t = text.trim().trim_matches('"');
    if t.is_empty() {
        return None;
    }
    let lower = t.to_lowercase();
    if lower == "home" || lower == "ana sayfa" {
        return Some(Location::Home);
    }
    // Environment variables like %USERPROFILE%
    let expanded = expand_env(t);
    let mut p = PathBuf::from(&expanded);
    if expanded.starts_with(crate::aliases::PREFIX) {
        // "@name\sub": a folder alias; unknown names fall through as a plain path
        if let Some(r) = crate::aliases::resolve(&expanded) {
            p = PathBuf::from(r);
        }
    }
    if expanded.len() == 2 && expanded.ends_with(':') {
        p = PathBuf::from(format!("{expanded}\\"));
    }
    Some(Location::Path(p))
}

fn expand_env(s: &str) -> String {
    if let Some(r) = crate::aliases::resolve(s) {
        return r;
    }
    // "~\Downloads": the user's folder, as in a shell (issue 212)
    if let Some(r) = std::env::var("USERPROFILE").ok().and_then(|home| rf_core::addrcmd::expand_home(s, &home)) {
        return r;
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let name = &after[..end];
            match std::env::var(name) {
                Ok(v) => out.push_str(&v),
                Err(_) => {
                    out.push('%');
                    out.push_str(name);
                    out.push('%');
                }
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

impl Workspace {
    /// Gives this window the glass (the window is already set transparent). A failure to even start is treated like a failure later:
    /// the window goes to Mica and the settings page says why.
    fn start_glass(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        let hwnd = crate::look::window::hwnd_of(window);
        self.glass_gen = self.glass_gen.wrapping_add(1);
        let attached = hwnd != 0 && rf_win::glass::attach(hwnd, dark);
        if !attached {
            let why = match rf_win::glass::state(hwnd) {
                rf_win::glass::GlassState::Failed(why) => why,
                _ => "the window has no handle".into(),
            };
            self.glass_hwnd = hwnd;
            self.give_up_glass(why, cx);
            return;
        }
        self.glass_hwnd = hwnd;
        self.glass_dark = Some(dark);
        // this is a window the user works in: its glass may freeze while it is not in front, if the setting is on (a dock island or a
        // menu never does)
        rf_win::glass::set_freezable(hwnd, true);
        // The engine reports from its own thread, so ask it: every 50 ms until it has drawn (then the window turns see-through), and
        // after that every 500 ms, so a glass that is lost later (a removed graphics device) is noticed within half a second.
        let generation = self.glass_gen;
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(shown) = this.update_in(cx, |ws, _, _| ws.glass_shown) else { break };
                let ms = if shown { 500 } else { 50 };
                cx.background_executor().timer(std::time::Duration::from_millis(ms)).await;
                let Ok(go_on) = this.update_in(cx, |ws, window, cx| ws.check_glass(generation, window, cx)) else { break };
                if !go_on {
                    break;
                }
            }
        })
        .detach();
    }

    /// One look at the engine's report. False when there is nothing more to watch.
    fn check_glass(&mut self, generation: u32, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if generation != self.glass_gen || self.glass_hwnd == 0 {
            return false;
        }
        match rf_win::glass::state(self.glass_hwnd) {
            rf_win::glass::GlassState::Failed(why) => {
                self.give_up_glass(why, cx);
                false
            }
            // taken off from elsewhere
            rf_win::glass::GlassState::Off => false,
            rf_win::glass::GlassState::Running => {
                if !self.glass_shown {
                    // the glass is on the window: now the scene may be see-through
                    self.glass_shown = true;
                    crate::glass::forget_window(self.glass_hwnd); // a glass that shows now has no lens yet: send them all again
                    crate::glass::set_shown(self.glass_hwnd, true); // the palette thins its washes over the glass
                    window.set_background_appearance(WindowBackgroundAppearance::Transparent);
                    cx.notify();
                }
                let mode = rf_win::glass::capture_mode();
                if mode != self.glass_capture {
                    self.glass_capture = mode;
                    cx.notify(); // the settings page tells whether the windows show in screenshots
                }
                true
            }
            // still starting: the window keeps its Mica
            rf_win::glass::GlassState::Starting => true,
        }
    }

    /// The glass is not kept: the engine lets go of the window, the settings page gets the reason and the next render puts Mica on. The
    /// saved setting stays; choosing it again (or another one and back) tries again.
    fn give_up_glass(&mut self, why: String, cx: &mut Context<Self>) {
        log::warn!("glass: giving up on this window, Mica is used: {why}");
        if self.glass_hwnd != 0 {
            rf_win::glass::detach(self.glass_hwnd);
            crate::glass::set_shown(self.glass_hwnd, false);
            crate::glass::forget_window(self.glass_hwnd); // the engine drops the lenses with the glass
        }
        self.glass_hwnd = 0;
        self.glass_dark = None;
        self.glass_shown = false;
        self.glass_failed = true;
        crate::glass::set_failure(Some(why));
        cx.notify();
    }

    /// Takes the glass off (the backdrop changed). Safe to call without glass.
    fn stop_glass(&mut self, window: &mut Window) {
        self.glass_gen = self.glass_gen.wrapping_add(1);
        if self.glass_hwnd != 0 {
            rf_win::glass::detach(self.glass_hwnd);
            crate::glass::set_shown(self.glass_hwnd, false);
            crate::glass::forget_window(self.glass_hwnd); // the engine drops the lenses with the glass
            self.glass_hwnd = 0;
            self.glass_dark = None;
        }
        self.glass_shown = false;
        // "Transparent" turns on a window accent policy that the Mica calls do not turn off: clear it first so the next material is clean
        window.set_background_appearance(WindowBackgroundAppearance::Opaque);
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        // the window closed
        if self.glass_hwnd != 0 {
            rf_win::glass::detach(self.glass_hwnd);
            crate::glass::set_shown(self.glass_hwnd, false);
            crate::glass::forget_window(self.glass_hwnd); // the engine drops the lenses with the glass
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        {
            static FIRST: std::sync::Once = std::sync::Once::new();
            FIRST.call_once(|| crate::start_mark("first render"));
        }
        crate::image_cache::set_ui_scale(window.scale_factor());
        // (Stephen's patch: Windows' "Animation effects", or the user's own choice, for every animation of the toolkit)
        crate::motion::sync(cx);
        // (Stephen's patch: a window Win+E opened is ready for a path to be typed)
        if std::mem::take(&mut self.edit_address_pending) {
            self.begin_address_edit(window, cx);
        }
        // (Stephen's patch: the Windows look's search box says where it looks, as Explorer's does)
        if cx.global::<crate::settings::Settings>().windows_file_explorer_theme {
            let name = {
                let loc = self.active_tab().read(cx).location().clone();
                match &loc {
                    Location::Search { root, .. } if !root.as_os_str().is_empty() => rf_core::history::display_name(root),
                    Location::Search { .. } | Location::Home => crate::i18n::t("Home").to_string(),
                    l => l.title(),
                }
            };
            if self.search_named.as_deref() != Some(name.as_str()) {
                let text = format!("{} {}", crate::i18n::t("Search"), name);
                self.search.update(cx, |s, cx| s.set_placeholder(text, window, cx));
                self.search_named = Some(name);
            }
        }
        // the text size (Settings > Appearance, issue 89): the window's base size, which the texts are given in
        let rem = crate::settings::rem_for(cx.global::<crate::settings::Settings>().text_percent);
        if f32::from(window.rem_size()) != rem {
            window.set_rem_size(px(rem));
        }
        let prefs = cx.global::<crate::settings::Settings>();
        if self.sidebar_width_explorer_mode != prefs.windows_file_explorer_theme {
            self.sidebar_width_explorer_mode = prefs.windows_file_explorer_theme;
            self.sidebar_w = if self.sidebar_width_explorer_mode {
                prefs.sidebar_width_for_explorer_look()
            } else {
                prefs.sidebar_width
            }
            .clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        }
        // Shortcuts (Ctrl+T, Ctrl+W, …) only reach elements on the focus path: with nothing
        // focused (a window opened from a desktop icon, a closed popup took focus with it) they
        // would do nothing. The current folder takes focus back.
        if window.focused(cx).is_none() && !self.tabs.is_empty() {
            self.focus_active(window, cx);
        }
        // (Stephen's patch: the tab strip fades between its active and inactive colours)
        if let Some(left) = theme::fade_strip(window) {
            crate::motion::drive(&mut self.strip_fade_ticker, left, cx);
        }
        // (and the programs' icons some menu rows have are fetched before a menu asks for them)
        if cx.global::<crate::settings::Settings>().windows_file_explorer_theme {
            self.images.update(cx, |images, cx| {
                crate::app_icon::explorer_menu_icon(images, cx);
                crate::app_icon::terminal_menu_icon(images, cx);
            });
        }
        let mut p = Palette::for_window(window);
        // (Stephen's patch) the background colour reaches the bars too: the address row, the command bar and the selected tab (which
        // must stay the address row's colour) have it mixed in at the chosen strength; they are solid and covered the window's tint
        {
            let prefs = cx.global::<crate::settings::Settings>();
            if let Some(c) = prefs.tint {
                let k = f32::from(prefs.tint_opacity.min(100)) / 100.0;
                let mix = |base: Hsla| -> Hsla {
                    let b: Rgba = base.into();
                    let t: Rgba = rgb(c);
                    let m = |x: f32, y: f32| x + (y - x) * k;
                    // (a see-through bar keeps its alpha but gains some cover, so the colour shows on Acrylic and glass as well)
                    let out = Rgba { r: m(b.r, t.r), g: m(b.g, t.g), b: m(b.b, t.b), a: (b.a + (1.0 - b.a) * k).min(1.0) };
                    out.into()
                };
                p.address_bg = mix(p.address_bg);
                p.toolbar_bg = mix(p.toolbar_bg);
                p.tab_active = mix(p.tab_active);
                // (the strip is no longer pure black: a colour theme shows there as well)
                p.titlebar_bg = mix(p.titlebar_bg);
            }
        }
        // (Stephen's patch) inside a compressed folder the bars are blue, so that it is plain where one is (Settings: "Colorize
        // compressed folder headers", on by default)
        if cx.global::<crate::settings::Settings>().colorize_archives
            && self.active_tab().read(cx).location().path().is_some_and(crate::archive_view::is_browsable_path_by_name)
        {
            let (bars, strip) = if p.dark { (theme::hex(0x263E54), theme::hex(0x09131C)) } else { (theme::hex(0x7BADDB), theme::hex(0xC4E3FF)) };
            p.tab_active = bars;
            p.address_bg = bars;
            p.toolbar_bg = bars;
            p.titlebar_bg = strip;
        }
        // (the Open / Save window is matte, see `Palette::matte`, unless the material is Mica: Mica shows the wallpaper's colour, never
        // the program the window opens over, and a user missed it there, issue 226)
        let picker_matte = self.picker.is_some()
            && !matches!(cx.global::<crate::settings::Settings>().backdrop_in_use(), crate::settings::BackdropPref::Mica | crate::settings::BackdropPref::MicaAlt);
        let p = if picker_matte { p.matte() } else { p };
        // Mica / frame follow the app's theme, not only the system one (re-applied when either
        // changes: GPUI resets it on a system theme switch)
        let prefs = cx.global::<crate::settings::Settings>();
        let (backdrop, tint, bg_image, bg_opacity, show_toolbar, show_statusbar) = (
            prefs.backdrop_in_use(),
            prefs.tint.map(|c| (c, f32::from(prefs.tint_opacity.min(100)) / 100.0)),
            prefs.background_image.clone(),
            prefs.background_opacity,
            prefs.show_toolbar,
            prefs.show_statusbar,
        );
        let windows_theme = prefs.windows_file_explorer_theme;
        let compact = prefs.compact_window;
        // Home and Settings have nothing to count: no empty strip at the bottom
        // where a running operation's progress is shown; a strip brings the status bar up on Home and Settings too
        let surface = crate::transfer_view::surface(cx.global::<crate::settings::Settings>().transfer_progress, show_statusbar, self.picker.is_some());
        let strip_due = surface == crate::transfer_view::Surface::Strip && crate::transfer_view::strip_due(&self.ops, cx);
        let show_statusbar = show_statusbar && (strip_due || !matches!(self.active_tab().read(cx).location(), Location::Home | Location::Settings));
        use crate::settings::BackdropPref;
        // RUSTYFILES_GLASS=1 forces Glass for this run (nothing is saved); a window whose glass failed is on Mica until the setting changes
        if self.backdrop_pref_seen != Some(backdrop) {
            if self.backdrop_pref_seen.is_some() {
                // the user chose again: whatever was said about an earlier failure is old
                crate::glass::set_failure(None);
            }
            self.backdrop_pref_seen = Some(backdrop);
            self.glass_failed = false;
        }
        let backdrop = if crate::glass::forced() { BackdropPref::Glass } else { backdrop };
        let backdrop = if backdrop == BackdropPref::Glass && self.glass_failed { BackdropPref::Mica } else { backdrop };
        // (and it asks for no glass, Acrylic or tinted Mica of its own: the palette paints it; so does the pure black theme, whose
        // black must not let anything through)
        let black = crate::settings::theme_override() == crate::settings::ThemePref::Black;
        let backdrop = if picker_matte || black { BackdropPref::Solid } else { backdrop };
        if self.applied_backdrop != Some(backdrop) {
            let was_glass = self.applied_backdrop == Some(BackdropPref::Glass);
            self.applied_backdrop = Some(backdrop);
            if was_glass {
                self.stop_glass(window);
            }
            window.set_background_appearance(theme::main_window_material(match backdrop {
                BackdropPref::Mica => WindowBackgroundAppearance::MicaBackdrop,
                BackdropPref::MicaAlt => WindowBackgroundAppearance::MicaAltBackdrop,
                BackdropPref::Acrylic => WindowBackgroundAppearance::Blurred,
                // opaque surface painted by the palette; keep Mica under it so a switch back is instant
                BackdropPref::Solid => WindowBackgroundAppearance::MicaBackdrop,
                // The glass is a second DirectComposition target behind the scene, so the scene must become see-through, but only once the
                // engine has drawn (`check_glass` does that): until then, and for good if the engine gives up, the window has Mica.
                BackdropPref::Glass => WindowBackgroundAppearance::MicaBackdrop,
            }));
            // (a main window keeps the system's corners whatever the material: Acrylic asks for a popup's small ones, issue 385)
            rf_win::window::set_system_corners(crate::look::window::hwnd_of(window));
            if backdrop == BackdropPref::Glass {
                self.start_glass(p.dark, window, cx);
            }
        }
        // the theme changed: the glass changes its tint
        if self.glass_hwnd != 0 && self.glass_dark != Some(p.dark) {
            self.glass_dark = Some(p.dark);
            rf_win::glass::set_dark(self.glass_hwnd, p.dark);
        }
        // background color tint and picture (under everything)
        let mut backdrop_layers: Vec<AnyElement> = Vec::new();
        if let Some((c, strength)) = tint {
            let mut h: Hsla = rgb(c).into();
            h.a = strength;
            backdrop_layers.push(div().absolute().inset_0().bg(h).into_any_element());
        }
        if let Some(path) = bg_image {
            backdrop_layers.push(
                img(path)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .opacity(bg_opacity.clamp(0.05, 0.6))
                    .into_any_element(),
            );
        }
        // (Stephen's patch) the icon of the window and of the shortcuts: File Explorer's in the Windows look (unless one is chosen)
        let icon = crate::app_icon::effective(cx.global::<crate::settings::Settings>().app_icon.as_deref());
        if self.icon_applied.as_ref() != Some(&icon) {
            let first = self.icon_applied.is_none();
            self.icon_applied = Some(icon.clone());
            rf_win::window::set_icon_from(crate::look::window::hwnd_of(window), icon.as_deref().map(std::path::Path::new), 0);
            // (the shortcuts follow a change; at start they are written by `app_icon::reapply` for a chosen icon)
            if !first || cx.global::<crate::settings::Settings>().app_icon.is_none() {
                crate::app_icon::write_now(icon);
            }
        }
        let frame_key = (p.dark, window.appearance());
        if self.frame_dark != Some(frame_key) {
            self.frame_dark = Some(frame_key);
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(h) = window.window_handle() {
                if let RawWindowHandle::Win32(w) = h.as_raw() {
                    rf_win::window::set_dark_mode(w.hwnd.get(), p.dark);
                }
            }
        }
        self.viewport_w = f32::from(window.viewport_size().width);
        // (the tab strip's selected tab and "+" button are lenses over glass; they claim them while the strip is built)
        let glass_on = self.glass_shown && self.glass_hwnd != 0;
        // (Stephen's patch: in the Windows look the selected tab is the address row's surface, joined to it, not a lens)
        self.tab_lens = glass_on && !cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        self.tab_lens_claimed = false;
        self.plus_lens_claimed = false;
        let titlebar = self.render_titlebar(&p, window, cx);
        self.tab_lens = false;
        let strip_frame = crate::glass::StripFrame {
            on_screen: true,
            tab_claimed: self.tab_lens_claimed,
            plus_claimed: self.plus_lens_claimed,
        };
        let toolbar = self.render_toolbar(&p, cx);
        // the command bar acts on folder contents: not on Home, Settings, the Recycle Bin…
        // (the Windows look keeps it on Home too, greyed out as Explorer's is: it went away and the page jumped up, issue 229)
        let explorer_look = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let show_commandbar = matches!(self.active_tab().read(cx).location(), Location::Path(_) | Location::Search { .. } | Location::Library { .. } | Location::Tag(_) | Location::Shell { .. })
            || (explorer_look && matches!(self.active_tab().read(cx).location(), Location::Home));
        let commandbar = (show_commandbar && show_toolbar).then(|| self.render_commandbar(&p, cx).into_any_element());
        let (top_commandbar, content_commandbar) = if windows_theme { (commandbar, None) } else { (None, commandbar) };
        let filter_strip = self.render_filter_bar(&p, window, cx);
        // Adaptive layout (as Files does): a narrow window gives the list its room first by
        // hiding the preview, then the sidebar. The settings themselves are not changed.
        const LIST_MIN: f32 = 380.;
        let side_w = if self.sidebar_rail { RAIL_W } else { self.sidebar_w };
        let show_sidebar = self.sidebar_open && self.compact.is_none() && self.viewport_w >= side_w + LIST_MIN;
        // (at the right this is the old rule, `viewport_w >= preview_w + LIST_MIN + sidebar`; at the bottom the height decides)
        let preview_bottom = self.preview_at_bottom(cx);
        let side_used = if show_sidebar { side_w } else { 0. };
        // The content card keeps its outer margin on both sides when there is no sidebar.
        let left_inset = if !windows_theme && !compact && !show_sidebar { 8. } else { 0. };
        let content_side_used = side_used + left_inset;
        // (the height and the split's shape matter only to the bottom position: the right one reads nothing else)
        let (viewport_h, preview_stacked) = if preview_bottom { (f32::from(window.viewport_size().height), self.preview_stacked(cx)) } else { (0., false) };
        let room_for_preview = self.preview_room(preview_bottom, preview_stacked, content_side_used, viewport_h);
        // Lenses (the selection pills of the sidebar and of the settings list) exist only while this window shows glass. The sidebar's
        // selected row claims its lens while it is built; a frame without a claim (no selected row, hidden sidebar, the rail) takes it
        // out. The settings lens belongs to the focused pane when that shows Settings: a split tab with Settings in both panes would
        // otherwise have two probes setting one slot to two places on every frame. The rail's peek is opaque, so its rows keep the
        // Fluent selection.
        // (Stephen's patch: in the Windows look the sidebar's selected row is the plain fill and its accent pill, not the engine's lens,
        // which lies behind the sidebar and was hidden by a sidebar that covers the glass)
        self.sidebar_lens = glass_on && !self.sidebar_rail && !cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        self.sidebar_lens_claimed.set(false);
        self.ensure_side_tree(window, cx);
        let sidebar = show_sidebar.then(|| self.render_sidebar(&p, cx));
        self.sidebar_lens = false;
        let plan = crate::glass::lens_plan(
            glass_on,
            show_sidebar && !self.sidebar_rail,
            self.sidebar_lens_claimed.get(),
            matches!(self.active_tab().read(cx).location(), Location::Settings),
            strip_frame,
        );
        if let Some(fade) = plan.clear_sidebar {
            crate::glass::clear_lens(self.glass_hwnd, crate::glass::SLOT_SIDEBAR, fade);
        }
        if let Some(fade) = plan.clear_tab {
            crate::glass::clear_lens(self.glass_hwnd, crate::glass::SLOT_TAB, fade);
        }
        if let Some(fade) = plan.clear_new_tab {
            crate::glass::clear_lens(self.glass_hwnd, crate::glass::SLOT_NEW_TAB, fade);
        }
        if glass_on && !plan.settings_owner {
            crate::glass::clear_lens(self.glass_hwnd, crate::glass::SLOT_SETTINGS, false);
        }
        self.assign_settings_lens(plan.settings_owner, cx);
        // The full sidebar over the content, while the pointer is on the rail or on it. It comes out of the rail on a SPRING and goes
        // back in quickly (the user, of the Open window: "buraya hızlı bir animasyon ekle ... spring animasyonu olması gerektiğini
        // unutma"): until then it was there, or not, from one frame to the next.
        let peek_wanted = show_sidebar && self.sidebar_rail && (self.rail_peek[0] || self.rail_peek[1]);
        if peek_wanted != self.rail_peek_open {
            self.rail_peek_open = peek_wanted;
            self.rail_peek_serial += 1;
            self.rail_peek_closing = !peek_wanted && crate::settings::animations();
            if self.rail_peek_closing {
                let serial = self.rail_peek_serial;
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(RAIL_IN_MS)).await;
                    let _ = this.update(cx, |ws, cx| {
                        // (not when it was opened again meanwhile)
                        if ws.rail_peek_serial == serial {
                            ws.rail_peek_closing = false;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
        let peek = (peek_wanted || self.rail_peek_closing).then(|| {
            self.sidebar_rail = false;
            self.set_tree_peek(true);
            let full = self.render_sidebar(&p, cx);
            self.set_tree_peek(false);
            self.sidebar_rail = true;
            let (full_w, opening, serial) = (self.sidebar_w, peek_wanted, self.rail_peek_serial);
            let panel = div()
                .id("rail-peek")
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(px(full_w))
                // (the sidebar inside keeps its full width while the panel's own width moves: nothing in it is laid out anew)
                .overflow_hidden()
                .bg(self.rail_peek_bg.unwrap_or(Hsla { a: 1., ..p.content_bg }))
                .border_r_1()
                .border_color(p.border)
                .rounded_r(theme::RADIUS)
                .shadow_lg()
                .on_hover(cx.listener(|this, h: &bool, _, cx| {
                    this.rail_peek[1] = *h;
                    cx.notify();
                }))
                .child(div().h_full().w(px(full_w)).flex_shrink_0().child(full))
                // the rail's own handle lies under this panel while it is out: the panel's edge sizes the sidebar too, so a rail made by
                // dragging can be dragged wide again (a user on Discord, 2026-11-20: "now seems impossible")
                .child(resize_handle("rail-peek-resize", ResizeSidebar, false));
            if !crate::settings::animations() {
                return panel.into_any_element();
            }
            // out: a spring with a little swing past its place; in: the same curve with none, in less time
            let (ms, bounce) = if opening { (RAIL_OUT_MS, RAIL_BOUNCE) } else { (RAIL_IN_MS, 0.0) };
            panel
                .with_animation(
                    ("rail-peek-move", serial as usize),
                    Animation::new(std::time::Duration::from_millis(ms)).with_easing(move |t| rf_win::dock::spring::curve_with(t, bounce)),
                    move |el, t| {
                        let shown = if opening { t } else { 1.0 - t };
                        // (the width alone moves: the panel is matte from its first frame, nothing shows through it on the way)
                        el.w(px(rail_peek_width(full_w, shown)))
                    },
                )
                .into_any_element()
        });
        // (the status bar is the content panel's: the window less the sidebar when it is shown, and the panel's margin)
        let strip_bar_w = (surface == crate::transfer_view::Surface::Strip).then(|| (f32::from(window.viewport_size().width) - content_side_used - 10.0).max(0.0));
        let cards = (surface == crate::transfer_view::Surface::Card)
            .then(|| crate::transfer_view::cards(&self.ops, &p, if show_statusbar { 44.0 } else { 12.0 }, cx))
            .flatten();
        let status = self.render_statusbar(&p, strip_bar_w, cx);
        let picker_footer = self.picker.clone().map(|pk| crate::picker::footer(self, &pk, &p, window, cx));
        let star_strip = (self.picker.is_none() && crate::installer::star_due(cx.global::<crate::settings::Settings>())).then(|| {
            let action = |id: &'static str, label: &'static str, star: bool| {
                div()
                    .id(id)
                    .px_2()
                    .py_0p5()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .when(star, |d| d.text_color(p.accent))
                    .hover(|s| s.bg(p.hover))
                    .child(label)
                    .on_click(move |_, _, cx| {
                        if star {
                            std::thread::spawn(|| {
                                let _ = rf_win::shell::open(std::path::Path::new(crate::installer::REPO));
                            });
                        }
                        crate::settings::update(cx, |s| s.star_asked = true);
                    })
            };
            h_flex()
                .flex_shrink_0()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .border_t_1()
                .border_color(p.divider)
                .text_xs()
                .text_color(p.text_secondary)
                .child(Icon::new(L::Star).size(px(12.)).text_color(p.accent))
                .child(div().flex_1().child(t!("rustyfiles işinize yarıyor mu? GitHub'da bir yıldız, başkalarının da bulmasına yardım eder.")))
                .child(action("star-yes", t!("Yıldız ver"), true))
                .child(action("star-no", t!("Bir daha gösterme"), false))
        });
        // now and then, a note from the author; its message changes each time it is answered
        let donate_strip = (self.picker.is_none() && crate::installer::donate_due(cx.global::<crate::settings::Settings>())).then(|| {
            let s = cx.global::<crate::settings::Settings>();
            let all = crate::donate::messages(s.starts);
            let message = all[s.donate_seen as usize % all.len()].clone();
            let action = |id: &'static str, label: &'static str, kind: u8| {
                div()
                    .id(id)
                    .px_2()
                    .py_0p5()
                    .flex_shrink_0()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .when(kind == 0, |d| d.text_color(p.accent))
                    .hover(|s| s.bg(p.hover))
                    .child(label)
                    .on_click(move |_, _, cx| {
                        if kind == 0 {
                            std::thread::spawn(|| {
                                let _ = rf_win::shell::open(std::path::Path::new(crate::installer::DONATE));
                            });
                        }
                        crate::settings::update(cx, |s| match kind {
                            0 => crate::installer::donate_answered(s, true),
                            1 => crate::installer::donate_answered(s, false),
                            _ => s.donate_never = true,
                        });
                    })
            };
            h_flex()
                .flex_shrink_0()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .border_t_1()
                .border_color(p.divider)
                .text_xs()
                .text_color(p.text_secondary)
                .child(Icon::new(L::Coffee).size(px(12.)).text_color(p.accent))
                .child(div().flex_1().min_w_0().child(message))
                .child(action("coffee-yes", t!("Kahve ısmarla"), 0))
                .child(action("coffee-later", t!("Sonra"), 1))
                .child(action("coffee-no", t!("Bir daha gösterme"), 2))
        });
        // Taskbar title follows the active folder.
        // (Stephen's patch: the app's name as the user reads it)
        let title = format!("{} — {}", self.active_tab().read(cx).title(cx), crate::i18n::BRAND);
        if title != self.last_title {
            window.set_window_title(&title);
            self.last_title = title;
        }
        // Keep the saved session current (so it survives a crash or forced shutdown).
        let (session, panes) = self.session_now(cx);
        let key = session_key(&session, &panes);
        if key != self.last_session && self.picker.is_none() {
            self.last_session = key;
            let active = self.active;
            cx.defer(move |cx| {
                cx.update_global::<crate::settings::Settings, _>(|s, _| {
                    s.session_tabs = session;
                    s.session_panes = panes;
                    s.session_active = active;
                });
                let snapshot = cx.global::<crate::settings::Settings>().clone();
                std::thread::spawn(move || snapshot.save());
            });
        }
        let tab_state = self.tabs[self.active].clone();
        let content: AnyElement = match &tab_state.right {
            None => div().size_full().child(tab_state.left.clone()).into_any_element(),
            Some(right) => {
                let side_by_side = cx.global::<crate::settings::Settings>().dual_pane_vertical;
                // (a share the file holds that is no number, or out of range, is the middle)
                let split = Some(cx.global::<crate::settings::Settings>().dual_pane_split).filter(|s| s.is_finite()).map_or(0.5, |s| s.clamp(SPLIT_MIN, SPLIT_MAX));
                let pane = |view: Entity<FolderView>, is_right: bool, active: bool, cx: &mut Context<Self>| {
                    div()
                        // the first pane has its share, the second what is left
                        .map(|d| match (is_right, side_by_side) {
                            (true, _) => d.flex_1(),
                            (false, true) => d.flex_none().w(relative(split)),
                            (false, false) => d.flex_none().h(relative(split)),
                        })
                        .min_w_0()
                        .min_h_0()
                        .when(side_by_side, |d| d.h_full())
                        .when(!side_by_side, |d| d.w_full())
                        .relative()
                        .capture_any_mouse_down(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            // (in the Open / Save dialog: a pick of the user's own from now on, see PickSession::touched)
                            if let Some(s) = this.picker() {
                                s.touched.set(true);
                            }
                            this.set_active_pane(is_right, cx)
                        }))
                        .child(view)
                        .when(active, |d| {
                            d.child(div().absolute().top_0().left_0().right_0().h(px(2.)).bg(p.accent))
                        })
                };
                let left = pane(tab_state.left.clone(), false, !tab_state.right_active, cx);
                let right = pane(right.clone(), true, tab_state.right_active, cx);
                // The divider is dragged (issue 284). Its handle is a strip 7 px across laid over the line, the last child so that it is
                // above both panes; the press is the handle's alone (it must not start a selection box in the pane under it).
                let handle = div()
                    .id("split-resize")
                    .absolute()
                    .map(|d| {
                        if side_by_side {
                            d.top_0().bottom_0().left(relative(split)).ml(px(-3.)).w(px(7.)).cursor_col_resize()
                        } else {
                            d.left_0().right_0().top(relative(split)).mt(px(-3.)).h(px(7.)).cursor_row_resize()
                        }
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_drag(ResizeSplit, |_, _, _, cx| cx.new(|_| ResizeGhost));
                let follow = cx.listener(move |_, e: &DragMoveEvent<ResizeSplit>, _, cx| {
                    let share = if side_by_side {
                        split_share(f32::from(e.event.position.x), f32::from(e.bounds.left()), f32::from(e.bounds.size.width))
                    } else {
                        split_share(f32::from(e.event.position.y), f32::from(e.bounds.top()), f32::from(e.bounds.size.height))
                    };
                    if (share - cx.global::<crate::settings::Settings>().dual_pane_split).abs() > 0.001 {
                        crate::settings::update_live(cx, |s| s.dual_pane_split = share);
                    }
                });
                if side_by_side {
                    h_flex().size_full().relative().on_drag_move(follow).child(left).child(div().flex_none().w(px(1.)).h_full().bg(p.divider)).child(right).child(handle).into_any_element()
                } else {
                    v_flex().size_full().relative().on_drag_move(follow).child(left).child(div().flex_none().h(px(1.)).w_full().bg(p.divider)).child(right).child(handle).into_any_element()
                }
            }
        };
        let shelf = self.shelf_open.then(|| {
            div()
                .w(px(260.))
                .flex_shrink_0()
                .h_full()
                .border_l_1()
                .border_color(p.divider)
                .child(self.shelf.clone())
        });
        let pane_shown = self.preview_open && self.compact.is_none() && room_for_preview && self.active_tab().read(cx).location().path().is_some();
        // the hosted preview handler is a separate window: hide it whenever something of ours
        // could be under it (pane closed, a dialog or the Status Center open, palette, bulk rename)
        let overlay_open = crate::prompt::current(window, cx).is_some() || crate::conflict_dialog::current(window, cx).is_some() || self.ops.read(cx).open || self.palette.is_some() || self.bulk.is_some() || crate::organizer::is_open(window, cx) || crate::prop_chooser::is_open(window, cx);
        // (Stephen's patch) the pane at the side slides out and in over Fluent's 200 ms, point to point; a toggle in the middle of
        // it turns it round from where it is
        let side_wanted = if pane_shown && !preview_bottom { 1.0 } else { 0.0 };
        let slide = self.pane_slide.get_or_insert_with(|| crate::motion::Tween::at(side_wanted, crate::motion::PANE));
        let pane_out = slide.aim(side_wanted);
        let pane_moving = slide.running();
        if pane_moving {
            window.request_animation_frame();
        }
        // (the hosted preview is a window of its own: it waits until the pane stands)
        let covered = !pane_shown || overlay_open || self.quick_look.is_some() || pane_moving;
        self.preview.update(cx, |pv, _| pv.set_occluded(covered));
        // the window the shell engine's questions belong to (issue 187: they opened behind it)
        if window.is_window_active() {
            rf_win::fileops::set_dialog_owner(crate::look::window::hwnd_of(window));
        }
        // an open QuickLook preview follows the focused item too (`quicklook::selection_is` sends only what changed)
        if cx.global::<crate::settings::Settings>().space_quicklook
            && window.is_window_active()
            && let Some((path, _)) = self.active_tab().read(cx).preview_target()
        {
            crate::quicklook::selection_is(&path);
        }
        // Hızlı Bakış penceresi uygulamadan açıldıysa odaktaki öğeyi izler (oklar burada çalışır)
        let look_open = crate::folder_view::QUICK_LOOK_OPEN.load(std::sync::atomic::Ordering::Relaxed);
        if look_open && window.is_window_active() {
            if let Some((path, e)) = self.active_tab().read(cx).preview_target() {
                let mut last = LOOK_FOLLOWED.lock().unwrap();
                if last.as_ref() != Some(&path) {
                    *last = Some(path.clone());
                    crate::archive_view::look_send(path, e.size, true);
                }
            }
        }
        // Quick Look follows the focused item (arrow keys keep working underneath)
        let ql_target = self.quick_look.as_ref().and_then(|_| self.active_tab().read(cx).preview_target());
        if self.quick_look.is_some() && ql_target.is_none() {
            self.close_quick_look(cx);
        }
        let quick_look_layer = self.quick_look.clone().map(|ql| {
            ql.update(cx, |pv, cx| {
                pv.set_occluded(overlay_open);
                pv.set_target(ql_target, cx);
            });
            div()
                .id("quick-look")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(hsla(0., 0., 0., 0.45))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_quick_look(cx)))
                .child(
                    div()
                        .id("quick-look-card")
                        .w(relative(0.8))
                        .h(relative(0.82))
                        .p_4()
                        .rounded(theme::RADIUS)
                        .bg(p.card_bg)
                        .border_1()
                        .border_color(p.border)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(ql)
                        .with_animation("ql-in", crate::motion::enter(crate::motion::FAST), |el, t| {
                            el.opacity(t)
                        }),
                )
        });
        let preview = if (pane_shown && !preview_bottom) || (pane_out > 0.0 && !preview_bottom) {
            if pane_shown {
                let target = self.active_tab().read(cx).preview_target();
                self.preview.update(cx, |pv, cx| pv.set_target(target, cx));
            }
            let pane = div()
                .w(px(self.preview_w))
                .flex_shrink_0()
                .h_full()
                .relative()
                .border_l_1()
                .border_color(p.divider)
                .child(self.preview.clone())
                .child(resize_handle("preview-resize", ResizePreview, true));
            // (the icon grid: its tiles change rows as the list's width changes, and doing that at every step of the slide is a
            // stutter of tiles jumping about. There the list takes its new width once, as it always did, and the pane slides in the
            // room that is its own. Details and lists follow the width smoothly.)
            let grid = self.active_tab().read(cx).view_mode == ViewMode::Grid;
            if pane_out >= 1.0 {
                Some(pane.into_any_element())
            } else if grid {
                Some(
                    div()
                        .w(px(self.preview_w))
                        .flex_shrink_0()
                        .h_full()
                        .relative()
                        .overflow_hidden()
                        .child(pane.absolute().top_0().left(px(self.preview_w * (1.0 - pane_out))).opacity(pane_out))
                        .into_any_element(),
                )
            } else {
                // on its way: a box that widens, the pane at its full width inside it (its contents are not laid out anew at every
                // width), fading with it
                Some(div().w(px(self.preview_w * pane_out)).flex_shrink_0().h_full().overflow_hidden().child(pane.opacity(pane_out)).into_any_element())
            }
        } else {
            None
        };
        let bottom_pane = self.preview_bottom_pane(preview_dock::BottomFrame { bottom: preview_bottom, shown: pane_shown, stacked: preview_stacked, side_w: content_side_used, viewport_h }, &p, cx);
        // the file list's slot, and the row that holds it with the shelf and the preview pane (at the right, or under them)
        let list_slot = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            // Drop a tab here: it moves into a new window.
            .drag_over::<TabDrag>(move |s, _, _, _| s.bg(p.selection))
            .on_drop(cx.listener(|this, d: &TabDrag, window, cx| {
                TAB_DRAGGING.store(0, std::sync::atomic::Ordering::Relaxed);
                if TAB_TORN.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                this.detach_tab(d.ix, window, cx)
            }))
            .child(content);
        let main_row: AnyElement = if preview_bottom {
            self.preview_bottom_row(list_slot, shelf, bottom_pane, cx)
        } else {
            h_flex().flex_1().min_h_0().child(list_slot).children(shelf).children(preview).into_any_element()
        };

        v_flex()
            .id("workspace")
            // (and on any click in the window: issue 80)
            .capture_any_mouse_down(|_, _, _| rf_win::dnd::sweep_drag_images())
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            // the pointer coming over the window gives its glass back the full rate (and thaws it): one event on entering, none while
            // it moves
            .on_hover(cx.listener(|this, over: &bool, _, _| {
                if *over && this.glass_hwnd != 0 {
                    rf_win::glass::pointer_over(this.glass_hwnd);
                }
            }))
            .on_action(cx.listener(|this, _: &GoBack, _, cx| this.with_tab(cx, |v, cx| v.back(cx))))
            // Windows' own dialogs (credentials, reconnect at sign-in); the drive list notices the new / removed drive by itself.
            // On a thread of their own, as every other Windows dialog here (`settings_view::pick_into`): run here, inside the
            // action, the dialog's modal loop handed our windows their messages while the app was borrowed, and the app closed
            // (issue 46: "Clicking on map network drive crashes and closes the explorer window").
            .on_action(cx.listener(|_, _: &RestartApp, _, cx| crate::restart(cx)))
            .on_action(cx.listener(|this, _: &SaveSession, window, cx| this.save_named_session(window, cx)))
            .on_action(cx.listener(|_, _: &MapNetworkDrive, window, _| {
                let owner = Self::hwnd(window).unwrap_or(0);
                std::thread::spawn(move || rf_win::network::map_drive_dialog(owner));
            }))
            .on_action(cx.listener(|_, _: &DisconnectNetworkDrive, window, _| {
                let owner = Self::hwnd(window).unwrap_or(0);
                std::thread::spawn(move || rf_win::network::disconnect_drive_dialog(owner));
            }))
            .on_action(cx.listener(|this, _: &GoForward, _, cx| this.with_tab(cx, |v, cx| v.forward(cx))))
            .on_action(cx.listener(|this, _: &GoUp, _, cx| this.with_tab(cx, |v, cx| v.up(cx))))
            .on_action(cx.listener(|this, _: &GoHome, window, cx| this.navigate(Location::Home, window, cx)))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.with_tab(cx, |v, cx| v.refresh(cx))))
            .on_action(cx.listener(|this, _: &ToggleHidden, _, cx| this.with_tab(cx, |v, cx| v.toggle_hidden(cx))))
            .on_action(cx.listener(|this, _: &NewTab, window, cx| this.open_new_tab(window, cx)))
            .on_action(cx.listener(|this, _: &NewWindow, window, cx| {
                // New window at the current folder, offset from this one.
                let loc = this.active_tab().read(cx).location().clone();
                let mut b = window.bounds();
                b.origin.x += px(36.);
                b.origin.y += px(36.);
                cx.defer(move |cx| crate::open_main_window(Some(loc), None, Some(WindowBounds::Windowed(b)), cx));
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                let i = this.active;
                this.close_tab(i, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                let n = this.tabs.len();
                this.activate((this.active + 1) % n, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| {
                let n = this.tabs.len();
                this.activate((this.active + n - 1) % n, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ReopenClosedTab, window, cx| {
                if let Some(loc) = this.closed.pop() {
                    this.open_tab(loc, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusAddress, window, cx| this.begin_address_edit(window, cx)))
            .on_action(cx.listener(|this, _: &FocusNextPane, window, cx| this.cycle_focus(true, window, cx)))
            .on_action(cx.listener(|this, _: &FocusPrevPane, window, cx| this.cycle_focus(false, window, cx)))
            // (Stephen's patch) a tab let go outside the window is pulled off into its own; let go anywhere inside, the drag is over
            .on_mouse_up(MouseButton::Left, |_, _, _| TAB_DRAGGING.store(0, std::sync::atomic::Ordering::Relaxed))

            .on_action(cx.listener(|this, _: &TogglePreview, _, cx| {
                this.toggle_preview(cx);
            }))
            .on_action(cx.listener(|this, _: &DuplicateTab, window, cx| {
                let loc = this.active_tab().read(cx).location().clone();
                this.open_tab(loc, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseOtherTabs, window, cx| this.close_other_tabs(window, cx)))
            .on_action(cx.listener(|this, _: &CloseAllTabs, window, cx| this.close_all_tabs(window, cx)))
            .on_action(cx.listener(|this, _: &SplitPaneSideBySide, window, cx| this.split_pane(true, window, cx)))
            .on_action(cx.listener(|this, _: &SplitPaneStacked, window, cx| this.split_pane(false, window, cx)))
            .on_action(cx.listener(|this, _: &CloseActivePane, window, cx| this.close_active_pane(window, cx)))
            .on_action(cx.listener(|this, _: &OpenTerminalAdmin, _, cx| {
                if let Some(dir) = this.active_tab().read(cx).location().path().map(Path::to_path_buf) {
                    std::thread::spawn(move || {
                        if let Err(e) = rf_win::shell::open_terminal_admin(&dir) {
                            log::warn!("terminal (admin): {e:#}");
                        }
                    });
                }
            }))
            .on_action(cx.listener(|_, _: &ToggleTheme, window, cx| {
                use crate::settings::ThemePref;
                let dark = crate::theme::Palette::for_window(window).dark;
                crate::settings::update(cx, |s| s.theme = if dark { ThemePref::Light } else { ThemePref::Dark });
            }))
            .on_action(cx.listener(|this, _: &OrganizeFolder, window, cx| {
                match this.active_tab().read(cx).location().path().map(Path::to_path_buf) {
                    Some(dir) => crate::organizer::organize_folder(dir, window, cx),
                    None => crate::organizer::not_a_folder(window, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &OpenIconThemesFolder, window, cx| {
                if let Some(d) = crate::settings::app_dir() {
                    let d = d.join("icon-themes");
                    let _ = std::fs::create_dir_all(&d);
                    this.open_tab(Location::Path(d), window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &EditFiles, _, cx| {
                let paths = this.active_tab().read(cx).selection_paths();
                if !paths.is_empty() {
                    edit_in_text_editor(paths, cx.global::<crate::settings::Settings>().text_editor_path.clone());
                }
            }))
            .on_action(cx.listener(|this, _: &OpenInIde, _, cx| {
                if let Some(dir) = this.active_tab().read(cx).location().path().map(Path::to_path_buf) {
                    let ide = cx.global::<crate::settings::Settings>().ide_path.clone();
                    open_in_ide(dir, ide);
                }
            }))
            .on_action(cx.listener(|_, _: &ToggleToolbar, _, cx| {
                let v = !cx.global::<crate::settings::Settings>().show_toolbar;
                crate::settings::update(cx, |s| s.show_toolbar = v);
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                let v = !this.sidebar_open;
                crate::settings::update(cx, |s| s.sidebar_open = v);
            }))
            .on_action(cx.listener(|this, _: &ToggleDualPane, window, cx| this.toggle_dual_pane(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleShelf, _, cx| this.toggle_shelf(cx)))
            .on_action(cx.listener(|_, _: &ToggleFullscreen, window, _| window.toggle_fullscreen()))
            .on_action(cx.listener(|this, _: &ToggleAlwaysOnTop, window, _| this.toggle_always_on_top(window)))
            .on_action(cx.listener(|this, _: &ToggleCompactOverlay, window, cx| this.toggle_compact(window, cx)))
            .on_action(cx.listener(|this, _: &GoToFolderAlias, window, cx| {
                // Files: the address box opens with "@" and lists the aliases
                this.begin_address_edit(window, cx);
                this.address.update(cx, |s, cx| s.set_value("@", window, cx));
                this.update_suggestions("@".into(), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleCommandPalette, window, cx| this.toggle_command_palette(window, cx)))
            .on_action(cx.listener(|this, _: &SearchFolderHistory, window, cx| {
                this.toggle_palette(crate::command_palette::PaletteMode::Folders, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SearchTabs, window, cx| this.toggle_palette(crate::command_palette::PaletteMode::Tabs, window, cx)))
            .on_action(cx.listener(|this, _: &GoSettings, window, cx| this.open_tab(Location::Settings, window, cx)))
            .on_action(cx.listener(|this, _: &GoRecycleBin, window, cx| this.navigate(Location::RecycleBin, window, cx)))
            .on_action(cx.listener(|this, _: &SwitchPane, window, cx| {
                let r = !this.tabs[this.active].right_active;
                this.set_active_pane(r, cx);
                this.focus_active(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewDetails, _, cx| this.with_tab(cx, |v, cx| v.set_view_mode(ViewMode::Details, cx))))
            .on_action(cx.listener(|this, _: &ViewGrid, _, cx| this.with_tab(cx, |v, cx| v.set_view_mode(ViewMode::Grid, cx))))
            .on_action(cx.listener(|this, _: &ViewColumns, _, cx| this.with_tab(cx, |v, cx| v.set_view_mode(ViewMode::Columns, cx))))
            .on_action(cx.listener(|this, _: &ViewCards, _, cx| {
                this.with_tab(cx, |v, cx| v.set_layout(ViewMode::Grid, crate::folder_view::GridStyle::Cards, cx))
            }))
            .on_action(cx.listener(|this, _: &ViewList, _, cx| {
                this.with_tab(cx, |v, cx| v.set_layout(ViewMode::Grid, crate::folder_view::GridStyle::List, cx))
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.enter_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenTerminal, _, cx| {
                if let Some(dir) = this.active_tab().read(cx).location().path().map(Path::to_path_buf) {
                    std::thread::spawn(move || {
                        let _ = rf_win::shell::open_terminal(&dir);
                    });
                }
            }))
            .relative()
            .children(backdrop_layers)
            .child(titlebar)
            .child(toolbar)
            .children(top_commandbar)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .on_drag_move(cx.listener(|this, e: &DragMoveEvent<ResizePreview>, _, cx| {
                        let s = cx.global::<crate::settings::Settings>();
                        // (the content card's right margin and border: none in the Explorer look, none at the right when compact)
                        let margin = if s.windows_file_explorer_theme || s.compact_window { 0. } else { 9. };
                        let w = f32::from(e.bounds.right() - e.event.position.x) - margin;
                        this.set_pane_width(false, w, cx);
                    }))
                    .on_drag_move(cx.listener(|this, e: &DragMoveEvent<ResizeSidebar>, _, cx| {
                        let w = f32::from(e.event.position.x - e.bounds.left());
                        this.set_pane_width(true, w, cx);
                    }))
                    .children(sidebar.map(|s| {
                        div()
                            .id("sidebar-slot")
                            .h_full()
                            .relative()
                            .flex_shrink_0()
                            .when(windows_theme, |d| d.border_r_1().border_color(p.divider))
                            .child(s)
                            .child(resize_handle("sidebar-resize", ResizeSidebar, false))
                            // on the rail, hovering opens the full sidebar over the content
                            .on_hover(cx.listener(|this, h: &bool, window, cx| {
                                if this.sidebar_rail && this.rail_peek[0] != *h {
                                    if *h && !this.rail_peek[1] {
                                        // before the sidebar covers it: a column near the rail's
                                        // left edge, clear of the icons
                                        let s = window.scale_factor();
                                        let height = f32::from(window.viewport_size().height);
                                        let at = |v: f32| (v * s) as i32;
                                        // (over glass the screen shows the desktop behind the window, not the window's tint)
                                        this.rail_peek_bg = rf_win::window::screen_color(crate::look::window::hwnd_of(window), at(3.), at(110.), at(height - 60.))
                                            .filter(|_| this.glass_hwnd == 0)
                                            .map(|[r, g, b]| Hsla::from(gpui_kit::rgb(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b))));
                                    }
                                    this.rail_peek[0] = *h;
                                    cx.notify();
                                }
                            }))
                            // drawn after the list and the preview, so it lies over them
                            .children(peek.map(|d| deferred(d).with_priority(1)))
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .bg(p.content_bg)
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            // (compact: no margin and no round corners at the right and the bottom, only the edges that face the
                            // sidebar and the bars)
                            .when(!windows_theme && !compact, |d| d.mr_2().rounded(theme::RADIUS).border_1().border_color(p.border))
                            .when(left_inset > 0., |d| d.ml_2())
                            .when(!windows_theme && compact, |d| d.rounded_tl(theme::RADIUS).border_l_1().border_t_1().border_color(p.border))
                            .children(content_commandbar)
                            .children(filter_strip)
                            // (in the Open / Save dialog, a click in the list is the user's own pick: PickSession::touched)
                            .child(div().flex_1().min_h_0().flex().flex_col().when(self.picker.is_some(), |d| {
                                d.capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, _, _| {
                                    if let Some(s) = this.picker() {
                                        s.touched.set(true);
                                    }
                                }))
                            }).child(main_row))
                            // the floating card of a running operation (Settings → Aktarım ilerlemesi → Yüzen kart)
                            .children(cards)
                            .children(star_strip)
                            .children(donate_strip)
                            .when(show_statusbar, |d| d.child(status))
                            // Windows' own Open / Save keys in rustyfiles' dialog (issue 389): Alt+S saves, Alt+O opens (a folder dialog
                            // takes either), Alt+N goes to the name box; from the list or from the box
                            .when(self.picker.is_some(), |d| {
                                // the list's arrow keys pick as a click does (PickSession::touched); Escape, when nothing in the
                                // window took it, closes the dialog as Windows' own does (issue 389)
                                d.capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                                    let Some(s) = this.picker() else { return };
                                    let k = &ev.keystroke;
                                    let nav = matches!(k.key.as_str(), "up" | "down" | "left" | "right" | "home" | "end" | "pageup" | "pagedown");
                                    if nav && !s.name.read(cx).focus_handle(cx).is_focused(window) {
                                        s.touched.set(true);
                                    }
                                    // (Escape in the name box; in the list it is the list's, which tells us: FolderEvent::Escape)
                                    if k.key == "escape" && !k.modifiers.modified() && s.name.read(cx).focus_handle(cx).is_focused(window) {
                                        cx.stop_propagation();
                                        crate::picker::cancel(this, window);
                                    }
                                }))
                                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                                    let k = &ev.keystroke;
                                    if !k.modifiers.alt || k.modifiers.control || k.modifiers.shift {
                                        return;
                                    }
                                    let Some(s) = this.picker() else { return };
                                    use rustyfiles_dialog::proto::Mode;
                                    match (k.key.as_str(), s.req.mode) {
                                        ("s", Mode::Save | Mode::Folder) | ("o", Mode::Open | Mode::Folder) => {
                                            cx.stop_propagation();
                                            crate::picker::accept(this, window, cx);
                                        }
                                        ("n", _) => {
                                            cx.stop_propagation();
                                            s.name.update(cx, |st, cx| st.focus(window, cx));
                                        }
                                        _ => {}
                                    }
                                }))
                            }),
                    ),
            )
            // (Stephen's patch: an Open / Save dialog's name, type and buttons span the whole width, under the sidebar too, as Windows' do)
            .children(picker_footer)
            .when(!windows_theme && !compact, |d| d.child(div().h(px(8.))))
            // Last children = painted on top.
            .children(crate::status_center::render_flyout(
                &self.ops,
                &p,
                theme::titlebar_h() + px(if windows_theme { 60. } else { theme::address_row_h(false) - 4. }),
                cx,
            ))
            .children(crate::status_center::update_toast(&p, self.picker.is_some()))
            .children(quick_look_layer)
            .children(self.palette.clone())
            .children(crate::fluent_menu::current(window, cx))
            // (a dialog that was closed fades out here, in the same place: `prompt::leaving`)
            .children(crate::prompt::current(window, cx).or_else(|| crate::prompt::leaving(window, cx)))
            .children(crate::prop_chooser::overlay(window, cx))
            .children(crate::conflict_dialog::current(window, cx).or_else(|| crate::conflict_dialog::leaving(window, cx)))
            .children(crate::organizer::overlay(window, cx))
            .children(self.bulk.clone().map(|br| {
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(hsla(0., 0., 0., 0.3))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(br)
            }))
            // (last: over everything)
            .children(self.dialog_border(&p))
    }
}

#[cfg(test)]
mod tests {
    use super::{breadcrumbs, parse_location, tab_hints};
    use crate::workspace::tab_terminal_dir;
    use rf_core::Location;
    use std::path::{Path, PathBuf};

    #[test]
    fn crumbs() {
        // the names are read on a worker in the app (FolderView::warm_labels); here the same call, first
        rf_win::localized::warm(crate::nav_touch::label_paths(Path::new(r"C:\Users\demo")));
        let c = breadcrumbs(Path::new(r"C:\Users\demo"));
        let labels: Vec<_> = c.iter().map(|(l, _)| l.as_str()).collect();
        // C:\Users shows Explorer's localized name ("Kullanıcılar" on Turkish Windows)
        let users = rf_win::localized::label_if_known(Path::new(r"C:\Users")).map_or("Users".to_string(), |l| l.to_string());
        assert_eq!(labels, vec!["C:", users.as_str(), "demo"]);
        assert_ne!(users, "");
        assert_eq!(c[0].1, Location::Path(PathBuf::from(r"C:\")));
        assert_eq!(parse_location("d:"), Some(Location::Path(PathBuf::from(r"d:\"))));
    }

    #[test]
    fn the_terminal_button_is_only_for_real_folders() {
        assert!(tab_terminal_dir(&Location::Home).is_none());
        assert!(tab_terminal_dir(&Location::Settings).is_none());
        let p = |s: &str| Some(PathBuf::from(s));
        let hints = tab_hints(&[
            p(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs"),
            p(r"C:\Users\u\AppData\Roaming\Microsoft\Windows\Start Menu\Programs"),
            p(r"C:\Users\u\Music"),
            None,
            p(r"D:\a\x\Data"),
            p(r"E:\b\x\Data"),
        ]);
        // the nearest level that differs: "Start Menu", "Windows", "Microsoft" are the same in both; then ProgramData / Roaming
        assert_eq!(hints[0].as_deref(), Some("ProgramData"));
        assert_eq!(hints[1].as_deref(), Some("Roaming"));
        assert_eq!(hints[2], None, "a name no other tab has");
        assert_eq!(hints[3], None);
        assert_eq!((hints[4].as_deref(), hints[5].as_deref()), (Some("a"), Some("b")));
        let dir = std::env::temp_dir();
        assert_eq!(tab_terminal_dir(&Location::Path(dir.clone())), Some(dir));
        assert!(tab_terminal_dir(&Location::Path(PathBuf::from(r"C:\Downloads\photos.zip\2024"))).is_none());
        assert!(tab_terminal_dir(&Location::Path(PathBuf::from("ftp://example.com/pub"))).is_none());
    }
}

#[cfg(test)]
mod launch_tests {
    use super::{SELECT_PREFIX, parse_launch};
    use rf_core::Location;
    use std::path::PathBuf;

    #[test]
    fn select_messages() {
        let (loc, sel) = parse_launch(&format!(r"{SELECT_PREFIX}C:\Klasör\rapor ü.txt"));
        assert_eq!(loc, Location::Path(PathBuf::from(r"C:\Klasör")));
        assert_eq!(sel.as_deref(), Some("rapor ü.txt"));
        assert_eq!(parse_launch(r"C:\Windows"), (Location::Path(PathBuf::from(r"C:\Windows")), None));
        assert_eq!(parse_launch("  "), (Location::Home, None));
    }

    #[test]
    fn empty_launch_restores_session_only_when_no_browser_window_is_open() {
        use super::launch_window_start;
        assert_eq!(launch_window_start("", false, Location::Home), None);
        assert_eq!(launch_window_start("  ", false, Location::Home), None);
        assert_eq!(launch_window_start("", true, Location::Home), Some(Location::Home));
        let docs = Location::Path(PathBuf::from(r"C:\Docs"));
        assert_eq!(launch_window_start(r"C:\Docs", false, docs.clone()), Some(docs.clone()));
        assert_eq!(launch_window_start(r"C:\Docs", true, docs.clone()), Some(docs));
    }

    /// Issue 20: a window split in two panes at different folders came back with one pane. The second pane of a tab is kept with its
    /// own place and with whether it had the focus, and comes back for the tab it belonged to.
    #[test]
    fn the_second_pane_of_a_split_tab_comes_back_at_its_own_folder() {
        use super::{panes_to_restore, session_key, session_record};
        use crate::settings::SessionPane;
        let p = |s: &str| Location::Path(PathBuf::from(s));
        let tabs = vec![(p(r"C:\Work"), Some((p(r"D:\Backup"), true))), (p(r"C:\Users"), None), (Location::Home, Some((Location::RecycleBin, false)))];
        let (left, panes) = session_record(&tabs);
        assert_eq!(left, [r"C:\Work", r"C:\Users", ""]);
        assert_eq!(
            panes,
            [SessionPane { tab: 0, location: r"D:\Backup".into(), active: true }, SessionPane { tab: 2, location: "shell:RecycleBinFolder".into(), active: false }]
        );
        assert_eq!(panes_to_restore(&panes, 3), [(0, p(r"D:\Backup"), true), (2, Location::RecycleBin, false)]);
        // fewer tabs came back than the record knows (a tab's folder is gone, the list was edited): no pane for a tab that is not there
        assert_eq!(panes_to_restore(&panes, 2), [(0, p(r"D:\Backup"), true)]);
        // two entries for one tab: the first counts
        let twice = [SessionPane { tab: 1, location: r"C:\a".into(), active: false }, SessionPane { tab: 1, location: r"C:\b".into(), active: true }];
        assert_eq!(panes_to_restore(&twice, 2), [(1, p(r"C:\a"), false)]);
        assert!(panes_to_restore(&[], 4).is_empty(), "a session from before this, or one with no split tab");
        // the record is written again when a pane goes somewhere else or is opened or closed, not when only the focus moves
        let moved = session_record(&[(p(r"C:\Work"), Some((p(r"E:\"), true)))]);
        let focus = session_record(&[(p(r"C:\Work"), Some((p(r"D:\Backup"), false)))]);
        let one = session_record(&[(p(r"C:\Work"), Some((p(r"D:\Backup"), true)))]);
        let closed = session_record(&[(p(r"C:\Work"), None)]);
        assert_ne!(session_key(&one.0, &one.1), session_key(&moved.0, &moved.1));
        assert_ne!(session_key(&one.0, &one.1), session_key(&closed.0, &closed.1));
        assert_eq!(session_key(&one.0, &one.1), session_key(&focus.0, &focus.1));
    }

    #[test]
    fn session_tabs_come_back_as_they_were() {
        let phone = Location::Shell {
            parsing: r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\?\usb#vid_04e8&pid_6860#r58n#{6ac27878-a6fa-4155-ba85-f98f491d4f33}".into(),
            name: "Galaxy S24".into(),
        };
        for loc in [Location::Path(PathBuf::from(r"C:\Kullanıcılar\Özer")), Location::RecycleBin, Location::Downloads, phone] {
            assert_eq!(parse_launch(&super::session_text(&loc)).0, loc);
        }
        // places a session can't keep come back as Home
        assert_eq!(super::session_text(&Location::Settings), "");
    }
}

#[cfg(test)]
mod rail_peek_tests {
    use super::{RAIL_W, rail_peek_width};

    /// The sidebar that comes out of the rail: from the rail's own width to the full one, a little past it while the spring swings,
    /// and never narrower than the rail.
    #[test]
    fn the_sidebar_comes_out_of_the_rail_and_is_never_narrower_than_it() {
        assert_eq!(rail_peek_width(240.0, 0.0), RAIL_W);
        assert_eq!(rail_peek_width(240.0, 1.0), 240.0);
        assert!(rail_peek_width(240.0, 1.05) > 240.0, "the swing past its place");
        assert_eq!(rail_peek_width(240.0, -0.2), RAIL_W);
        assert!(rail_peek_width(240.0, 0.5) > RAIL_W && rail_peek_width(240.0, 0.5) < 240.0);
    }
}

/// The stops of Tab in a window, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pane {
    Address,
    Tree,
    List,
}

/// The pane after `here` (`forward`) or before it, round; the tree is skipped when it is not on screen.
fn next_pane(here: Pane, forward: bool, tree: bool) -> Pane {
    let order: Vec<Pane> = [Pane::Address, Pane::Tree, Pane::List].into_iter().filter(|p| *p != Pane::Tree || tree).collect();
    let i = order.iter().position(|p| *p == here).unwrap_or(order.len() - 1);
    let n = order.len();
    order[if forward { (i + 1) % n } else { (i + n - 1) % n }]
}

#[cfg(test)]
mod pane_tests {
    use super::{Pane, next_pane};

    #[test]
    fn tab_goes_round_the_address_bar_the_tree_and_the_list() {
        assert_eq!(next_pane(Pane::List, true, true), Pane::Address);
        assert_eq!(next_pane(Pane::Address, true, true), Pane::Tree);
        assert_eq!(next_pane(Pane::Tree, true, true), Pane::List);
        assert_eq!(next_pane(Pane::List, false, true), Pane::Tree);
        assert_eq!(next_pane(Pane::Address, false, true), Pane::List);
        assert_eq!(next_pane(Pane::Address, true, false), Pane::List, "no tree on screen: it is skipped");
        assert_eq!(next_pane(Pane::List, false, false), Pane::Address);
    }
}

/// A drive's used and total space as the sidebar says it under the drive's bar: "238 GB / 500 GB".
fn drive_space_text(total: u64, free: u64) -> String {
    format!("{} / {}", rf_core::format::size(total.saturating_sub(free)), rf_core::format::size(total))
}

thread_local! {
    /// The sidebar heading that was clicked last and when (Stephen's patch): its chevron turns (`crate::motion`).
    static SECTION_TURN: std::cell::Cell<Option<(&'static str, std::time::Instant)>> = const { std::cell::Cell::new(None) };
}

/// Stephen's patch: a sidebar row of a section that is folding shut or open (`vis`: how much of it shows, 0..=1), clipped to that
/// part of its height (at most 40 px, more than any row) and faded; any other row as it is.
fn fold_row(vis: Option<f32>, row: impl IntoElement) -> AnyElement {
    match vis {
        Some(v) => div().w_full().flex_shrink_0().max_h(px(40. * v)).overflow_hidden().opacity(v).child(row).into_any_element(),
        None => row.into_any_element(),
    }
}

/// Stephen's patch: "Hide from sidebar" for a device of the Devices section.
fn hide_device_item(key: String, name: String) -> crate::fluent_menu::Item {
    crate::fluent_menu::Item::action(crate::i18n::t("Hide from sidebar"), crate::fluent_menu::MenuIcon::Lucide(L::EyeOff), move |_, cx| {
        let (key, name) = (key.clone(), name.clone());
        crate::settings::update(cx, move |s| crate::places::set_device_hidden(&mut s.hidden_devices, &key, &name, true))
    })
}

/// The cloud and WSL places that are not hidden one by one (`Settings::hidden_places`, paths compared without regard to case).
/// The theme names of a cloud drive's row (also how [`Workspace::sidebar_item`] knows it has a picture of its own).
static CLOUD_NAMES: &[&str] = &["folder-cloud", "folder-remote"];
/// The theme names of a row that shows the shell's own picture of its place (a library or folder added in Settings > Sidebar).
static OWN_PICTURE: &[&str] = &["folder"];

pub(crate) fn visible_places(places: Vec<crate::places::Pinned>, hidden: &[String]) -> Vec<crate::places::Pinned> {
    places.into_iter().filter(|c| !hidden.iter().any(|h| c.path.as_os_str().eq_ignore_ascii_case(std::ffi::OsStr::new(h)))).collect()
}

#[cfg(test)]
mod named_session_tests {
    use super::remember_named;
    use crate::settings::NamedSession;

    #[test]
    fn a_session_saved_again_under_its_name_replaces_the_old_one_in_place() {
        let s = |name: &str, tab: &str| NamedSession { name: name.into(), tabs: vec![tab.into()], ..Default::default() };
        let mut list = Vec::new();
        remember_named(&mut list, s("Work", "C:\\A"));
        remember_named(&mut list, s("Photos", "D:\\P"));
        remember_named(&mut list, s("work", "C:\\B"));
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].name.as_str(), list[0].tabs[0].as_str()), ("work", "C:\\B"), "same place, the new tabs");
        assert_eq!(list[1].name, "Photos");
    }
}

#[cfg(test)]
mod hidden_places_tests {
    use super::visible_places;
    use crate::places::Pinned;
    use gpui_kit::assets::IconName as L;

    #[test]
    fn a_place_hidden_on_its_own_leaves_the_others() {
        let place = |p: &str| Pinned { title: p.into(), path: p.into(), icon: L::Cloud };
        let all = vec![place(r"C:\Users\u\OneDrive"), place(r"C:\Users\u\Proton Drive"), place(r"\wsl.localhost\Ubuntu")];
        let shown = visible_places(all.clone(), &[r"c:\users\u\onedrive".into()]);
        let paths: Vec<_> = shown.iter().map(|p| p.path.to_string_lossy().into_owned()).collect();
        assert_eq!(paths, [r"C:\Users\u\Proton Drive", r"\wsl.localhost\Ubuntu"], "the case of a path does not matter");
        assert_eq!(visible_places(all, &[]).len(), 3);
    }
}
