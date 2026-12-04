//! The app's own context menu, drawn like Files / Windows 11 (Fluent): an optional row of
//! quick icon buttons on top (cut, copy, paste…), then icon + label + shortcut rows with
//! cascading submenus. The shell's own items arrive later into a lazy submenu ("Show more
//! options"), so the menu itself appears instantly.
//!
//! One menu is open at a time (a global); each window's workspace paints it when it is
//! for that window.
//!
//! Opened from a window that shows glass, the menu is the liquid look (`liquid`): every level is a popup on real glass
//! (`glass_watch::PopupGlass`, a plain fill until it runs), rows are 34 high, a ticked row has its tick at the leading edge and the
//! highlight is one capsule that glides from row to row.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as L;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::glass_watch::{self, PopupGlass};
use crate::liquid::{self, Glide, Metrics};
use crate::theme::{self, Palette};

pub type Run = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub enum MenuIcon {
    None,
    Lucide(L),
    Tinted(L, Hsla),
    Image(Arc<RenderImage>),
    /// A colored dot (tags).
    Dot(Hsla),
}

#[derive(Clone)]
pub enum Sub {
    Items(Rc<Vec<Item>>),
    /// Filled in later through [`MenuView::set_pending`] under `key` (shell items); until
    /// then `fallback` is shown, or a "Loading…" row.
    Pending { key: &'static str, fallback: Option<Rc<Vec<Item>>> },
}

#[derive(Clone)]
pub enum Item {
    Action {
        label: SharedString,
        icon: MenuIcon,
        hint: Option<SharedString>,
        enabled: bool,
        checked: bool,
        run: Run,
    },
    Sub {
        label: SharedString,
        icon: MenuIcon,
        items: Sub,
        /// What a click on the row itself does (the submenu still opens on hover and with the right arrow). "Sıkıştır" compresses
        /// in the default format with a click (Discord: "be able to just click compress from the get-go").
        click: Option<Run>,
    },
    Separator,
}

impl Item {
    pub fn action(label: impl Into<SharedString>, icon: MenuIcon, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Item::Action { label: label.into(), icon, hint: None, enabled: true, checked: false, run: Rc::new(run) }
    }
    pub fn sub(label: impl Into<SharedString>, icon: MenuIcon, items: Vec<Item>) -> Self {
        Item::Sub { label: label.into(), icon, items: Sub::Items(Rc::new(items)), click: None }
    }
    /// A submenu whose row does `run` when it is clicked.
    pub fn sub_click(label: impl Into<SharedString>, icon: MenuIcon, items: Vec<Item>, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Item::Sub { label: label.into(), icon, items: Sub::Items(Rc::new(items)), click: Some(Rc::new(run)) }
    }
    pub fn hint(mut self, h: impl Into<SharedString>) -> Self {
        if let Item::Action { hint, .. } = &mut self {
            *hint = Some(h.into());
        }
        self
    }
    pub fn enabled(mut self, on: bool) -> Self {
        if let Item::Action { enabled, .. } = &mut self {
            *enabled = on;
        }
        self
    }
    pub fn checked(mut self, on: bool) -> Self {
        if let Item::Action { checked, .. } = &mut self {
            *checked = on;
        }
        self
    }
    fn height(&self, m: &Metrics) -> f32 {
        match self {
            Item::Separator => m.sep_h,
            _ => m.row_h,
        }
    }
    fn selectable(&self) -> bool {
        match self {
            Item::Separator => false,
            Item::Action { enabled, .. } => *enabled,
            Item::Sub { .. } => true,
        }
    }
}

pub struct Quick {
    pub icon: L,
    pub tip: SharedString,
    pub enabled: bool,
    pub run: Run,
}

impl Quick {
    pub fn new(icon: L, tip: impl Into<SharedString>, enabled: bool, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self { icon, tip: tip.into(), enabled, run: Rc::new(run) }
    }
}

#[derive(Default)]
pub struct Menu {
    pub quick: Vec<Quick>,
    pub items: Vec<Item>,
}

/// State of the lazy submenu.
pub enum Pending {
    Ready(Rc<Vec<Item>>),
    Failed,
}

const W: f32 = 300.;
const QUICK_H: f32 = 45.;
/// The quick row with a name under each button (the Windows look's toolbar of four or more: Stephen's patch, after Windows 11).
const QUICK_H_LABELED: f32 = 62.;
const EDGE: f32 = 8.;
const HOVER_DELAY: Duration = Duration::from_millis(220);

pub struct MenuView {
    quick: Vec<Quick>,
    /// Stephen's patch: the menu stands above the point it was opened at: its quick buttons are at its bottom, next to the
    /// pointer, as in Windows 11 (set with each layout, `layout_ex`).
    quick_low: std::cell::Cell<bool>,
    root: Rc<Vec<Item>>,
    /// Bumped by `set_root` (the root popup must be rebuilt).
    root_gen: u64,
    pos: Point<Pixels>,
    /// `open[d]` = index of the open submenu row in level `d`.
    open: Vec<usize>,
    /// Keyboard highlight: (level, index).
    hl: Option<(usize, usize)>,
    pending: std::collections::HashMap<&'static str, Pending>,
    /// Rows held back until their lazy items arrive (`hold_back`): added at the end, after a line, only when something came.
    held: std::collections::HashMap<&'static str, Item>,
    hover_gen: u64,
    focus: FocusHandle,
    /// Set when the levels live in their own Acrylic popup windows.
    popup: Option<PopupState>,
    /// The menu was opened from a window that shows glass (or from a popup that does): the liquid look, whose rows have other
    /// measures, so the layout reads it too.
    liquid: bool,
    /// File-list context menus use Explorer-style icons when that theme is enabled.
    explorer_context: bool,
    /// Windows' own glyphs for the menu's pictures: in the Explorer look, or asked for on their own (issue 407).
    windows_icons: bool,
    background: WindowBackgroundAppearance,
    /// Some popups borrow the Explorer surface while keeping the app's original icons.
    original_icons: bool,
    /// The highlight capsule of each level (keyed by the path of open submenus that leads to it), drawn at every paint of that level.
    glides: RefCell<BTreeMap<Vec<usize>, Glide>>,
    /// The scroll of each level's list (a level taller than the screen scrolls): a submenu opens beside its row where the row is now.
    scrolls: RefCell<Vec<ScrollHandle>>,
    /// Stephen's patch: the shell's extensions ("more") as they came, and the menu's top level without the pinned ones (`apply_pins`).
    more_all: Option<Rc<Vec<Item>>>,
    root_base: Option<Rc<Vec<Item>>>,
    /// When the menu opened, and when each submenu did (by the path of open rows that leads to it): the clock of their entrance
    /// (`crate::motion`). On the menu, not on its windows: a level whose window is made again goes on, it does not come in twice.
    born: Instant,
    sub_since: RefCell<BTreeMap<Vec<usize>, Instant>>,
    /// The kind of menu (for the pinned rows' cache) and the placeholder rows it opened with.
    pin_kind: Option<String>,
    placeholders: Vec<SharedString>,
    /// Stephen's patch: rows that came into a level, or went from it, while the menu was open (by level): the level makes room for
    /// them over `crate::motion::FAST` and they fade in (`Reveal`).
    reveals: BTreeMap<usize, Reveal>,
    /// Stephen's patch: a row of the last menu of this kind (`holder`) that was clicked before its own command came: the command
    /// runs when it comes.
    early: Option<SharedString>,
}

/// Rows that came into a level, or went from it, while the menu was open: one block of rows. The level is as high as it was at
/// first and reaches its new height over `crate::motion::FAST`; its window follows (`LevelView`), and the rows that are new fade in.
#[derive(Clone)]
struct Reveal {
    /// The open rows that lead to the level (another submenu at the same depth is not this one).
    path: Vec<usize>,
    /// The level's rows before the change (a second change in the same moment is one change with the first).
    before: Rc<Vec<Item>>,
    /// The block now: where it begins and how many rows it has.
    at: usize,
    came: usize,
    /// The height of the rows that were in its place.
    gone_h: f32,
    /// Which rows of the block were not there before (they fade in; a row that only moved is shown as it is).
    fresh: Vec<bool>,
    since: Instant,
}

/// The same row for the eye: a line, or a row with the same name (its command and its picture may have come since).
fn same_row(a: &Item, b: &Item) -> bool {
    match (a, b) {
        (Item::Separator, Item::Separator) => true,
        (Item::Action { label: x, .. } | Item::Sub { label: x, .. }, Item::Action { label: y, .. } | Item::Sub { label: y, .. }) => x == y,
        _ => false,
    }
}

/// What changed between two lists of rows, as one block: (where it begins now, its rows now, the height of the rows that were
/// there, which of its rows are new). `None` when the lists show the same rows.
fn block_change(was: &[Item], now: &[Item], m: &Metrics) -> Option<(usize, usize, f32, Vec<bool>)> {
    let pre = was.iter().zip(now).take_while(|(a, b)| same_row(a, b)).count();
    let room = was.len().min(now.len()) - pre;
    let suf = was.iter().rev().zip(now.iter().rev()).take_while(|(a, b)| same_row(a, b)).count().min(room);
    let gone = &was[pre..was.len() - suf];
    let came = &now[pre..now.len() - suf];
    if gone.is_empty() && came.is_empty() {
        return None;
    }
    let fresh = came.iter().map(|c| !gone.iter().any(|g| same_row(g, c))).collect();
    Some((pre, came.len(), gone.iter().map(|i| i.height(m)).sum(), fresh))
}

/// Popup mode: each level is a borderless Acrylic window (the material of Windows 11 menus),
/// positioned in screen space so menus are not clipped by the app window.
struct PopupState {
    /// Where the menu was opened, in screen (logical) coordinates.
    anchor: Point<Pixels>,
    /// The display the menu must stay on.
    area: Bounds<Pixels>,
    /// That display, named to every level window (`theme::popup_display`, issue 47).
    display: Option<DisplayId>,
    /// Open level windows with the layout key they were built for (shared with `Host`, so
    /// closing never has to read the view, which may be the one being updated).
    wins: Wins,
}

/// Identifies what a level window shows; a different key means the window is rebuilt.
#[derive(Clone, PartialEq)]
struct LevelKey {
    root_gen: u64,
    path: Vec<usize>,
    bounds: Bounds<Pixels>,
}

impl LevelKey {
    /// Stephen's patch: the window that is there serves. It shows the same level in the same column of the screen; where it begins
    /// and how high it is follow the menu in the window itself (`LevelView::render`), so rows that come or go never make it again
    /// (a new window in the place of the old one was the flicker of an open menu).
    fn same_window(&self, o: &LevelKey) -> bool {
        self.path == o.path && self.bounds.origin.x == o.bounds.origin.x && self.bounds.size.width == o.bounds.size.width
    }
}

type Wins = Rc<std::cell::RefCell<Vec<(AnyWindowHandle, LevelKey)>>>;

/// How often an open pop-up menu is looked at from outside (`watch_orphan`).
const ORPHAN_LOOK: Duration = Duration::from_millis(120);

#[derive(Clone)]
struct HostState {
    main: AnyWindowHandle,
    view: Entity<MenuView>,
    /// Focus to give back on close — kept here, not in the view, so closing from inside the
    /// menu's own handlers never has to read the view being updated.
    restore: Option<FocusHandle>,
    popup: bool,
    wins: Wins,
}

struct Host(Option<HostState>);
impl Global for Host {}

fn host(cx: &App) -> Option<HostState> {
    cx.try_global::<Host>().and_then(|h| h.0.clone())
}

thread_local! {
    /// Stephen's patch: the button the open menu was opened from, and the button whose menu was closed last by a click outside it
    /// (and when): that click is the one that pressed the button again, and the button closes the menu instead of opening it again.
    static OPENER: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
    static CLOSED_BY: std::cell::Cell<Option<(&'static str, Instant)>> = const { std::cell::Cell::new(None) };
}

/// For a button that opens a menu (`key` names it): whether this press only closes the menu (it is open, or the press itself just
/// closed it). The caller opens its menu only when this is false, then calls [`opened_from`].
pub fn toggle_closes(key: &'static str, window: &mut Window, cx: &mut App) -> bool {
    if host(cx).is_some() && OPENER.with(|o| o.get()) == Some(key) {
        close(window, cx);
        return true;
    }
    let just = CLOSED_BY.with(|c| c.take()).is_some_and(|(k, at)| k == key && at.elapsed() < Duration::from_millis(350));
    just
}

/// The menu just opened belongs to the button `key` (see [`toggle_closes`]).
pub fn opened_from(key: &'static str) {
    OPENER.with(|o| o.set(Some(key)));
}

/// Opens `menu` at `pos` (window coordinates), replacing any open menu.
pub fn show(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    show_ex(menu, pos, None, false, false, None, window, cx)
}

/// Opens a file-list context menu with Explorer-style icons when its theme is enabled.
pub fn show_context(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    let explorer_context = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
    show_ex(menu, pos, None, explorer_context, false, None, window, cx)
}

/// [`show_context`] with the lazy submenu `hold` held back from the start (see [`MenuView::hold_back`]): taken out before the menu's
/// window is made, so the window does not open with the row's height and then shrink (issue 368).
pub fn show_context_holding(menu: Menu, pos: Point<Pixels>, hold: &'static str, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    let explorer_context = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
    show_ex(menu, pos, None, explorer_context, false, Some(hold), window, cx)
}

/// Opens a file-list context menu with the original app icons.
pub fn show_context_original_icons(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    let explorer_context = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
    show_ex(menu, pos, None, explorer_context, true, None, window, cx)
}

/// Desktop menus match the Dock's glass in Automatic mode, even when their own window has no glass.
pub fn show_on_glass(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    show_ex(menu, pos, Some(crate::settings::materials_available()), false, false, None, window, cx)
}

fn show_ex(
    menu: Menu,
    pos: Point<Pixels>,
    auto_liquid: Option<bool>,
    explorer_context: bool,
    original_icons: bool,
    hold: Option<&'static str>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<MenuView> {
    if host(cx).is_some() {
        close(window, cx);
    }
    OPENER.with(|o| o.set(None));
    let material = cx.global::<crate::settings::Settings>().menu_material;
    let auto_liquid = auto_liquid.unwrap_or_else(|| crate::glass::liquid(crate::look::window::hwnd_of(window)));
    let (liquid, background) = material.resolve(auto_liquid, explorer_context, crate::settings::materials_available());
    // (Stephen's patch: with the main windows on the custom Acrylic, the menu is on Acrylic too, with the same washes)
    let (liquid, background) = if theme::popups_follow_acrylic() && !liquid { (false, theme::popup_material(false)) } else { (liquid, background) };
    let restore = window.focused(cx);
    let main = window.window_handle();
    let view = cx.new(|cx| MenuView {
        quick: menu.quick,
        quick_low: Default::default(),
        root: Rc::new(menu.items),
        root_gen: 0,
        pos,
        open: Vec::new(),
        hl: None,
        pending: Default::default(),
        held: Default::default(),
        hover_gen: 0,
        focus: cx.focus_handle(),
        popup: None,
        liquid,
        explorer_context,
        windows_icons: (explorer_context || cx.global::<crate::settings::Settings>().menu_windows_icons) && !crate::settings::own_glyphs(),
        background,
        original_icons,
        glides: RefCell::new(BTreeMap::new()),
        scrolls: RefCell::new(Vec::new()),
        more_all: None,
        root_base: None,
        born: Instant::now(),
        sub_since: RefCell::new(BTreeMap::new()),
        pin_kind: None,
        placeholders: Vec::new(),
        reveals: BTreeMap::new(),
        early: None,
    });
    if let Some(key) = hold {
        view.update(cx, |m, _| m.hold_back(key));
    }

    // Acrylic popups (Windows 11); RF_INWINDOW_MENU=1 or a failure falls back to drawing the
    // menu inside the window.
    if std::env::var_os("RF_INWINDOW_MENU").is_none() {
        let anchor = window.bounds().origin + pos;
        let area = window.display(cx).map(|d| d.bounds()).unwrap_or_else(|| window.bounds());
        let display = crate::theme::popup_display(window, cx);
        let wins: Wins = Default::default();
        view.update(cx, |m, _| m.popup = Some(PopupState { anchor, area, display, wins: wins.clone() }));
        cx.set_global(Host(Some(HostState { main, view: view.clone(), restore: restore.clone(), popup: true, wins })));
        gpui_windows::KEEP_ACTIVE_LOOK.store(true, std::sync::atomic::Ordering::Relaxed);
        if sync_popups(&view, cx) {
            // follow level changes (submenus opening, shell items arriving)
            cx.observe(&view, |view, cx| {
                if host(cx).is_some_and(|h| h.view == view) {
                    sync_popups(&view, cx);
                }
            })
            .detach();
            watch_orphan(view.clone(), cx);
            return view;
        }
        log::warn!("menu: popup window failed, drawing in-window");
        gpui_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
        view.update(cx, |m, _| m.popup = None);
    }
    window.focus(&view.read(cx).focus.clone(), cx);
    cx.set_global(Host(Some(HostState { main, view: view.clone(), restore, popup: false, wins: Default::default() })));
    window.refresh();
    view
}

/// Whether any menu is open (toolbar buttons hide their tooltips meanwhile).
pub fn is_open(cx: &App) -> bool {
    host(cx).is_some()
}

/// The open in-window menu, if it belongs to `window` (the workspace paints it as its top layer).
pub fn current(window: &Window, cx: &App) -> Option<Entity<MenuView>> {
    let h = host(cx)?;
    (!h.popup && h.main == window.window_handle()).then_some(h.view)
}

/// The screen rectangle of a window of ours (device px); `None` when it is gone.
fn screen_rect(w: AnyWindowHandle, cx: &mut App) -> Option<rf_win::dock::layout::Rect> {
    let hwnd = w.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).ok()?;
    let mut r = windows::Win32::Foundation::RECT::default();
    // SAFETY: a plain read of a window's rectangle.
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(windows::Win32::Foundation::HWND(hwnd as *mut _), &mut r).ok()? };
    Some(rf_win::dock::layout::Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom })
}

/// Whether the window in front belongs to this process.
fn front_is_ours() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: plain reads.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            // (nothing is in front for the moment between two windows: not another program's)
            return true;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        pid == windows::Win32::System::Threading::GetCurrentProcessId()
    }
}

/// Watches an open pop-up menu from outside and puts it away when the usual way cannot (`geo::menu_orphaned`: a menu whose window
/// never got the foreground is never told that it lost it). A look every [`ORPHAN_LOOK`] while this menu is the open one; nothing
/// runs once it is closed.
fn watch_orphan(view: Entity<MenuView>, cx: &mut App) {
    use rf_win::dock::panel as geo;
    let opened = Instant::now();
    cx.spawn(async move |cx| {
        let mut was_down = geo::any_button_down();
        loop {
            cx.background_executor().timer(ORPHAN_LOOK).await;
            let go_on = cx.update(|cx| {
                let Some(h) = host(cx).filter(|h| h.view == view && h.popup) else { return false };
                let down = geo::any_button_down();
                let pressed = down && !std::mem::replace(&mut was_down, down);
                was_down = down;
                let wins: Vec<AnyWindowHandle> = h.wins.borrow().iter().map(|w| w.0).collect();
                // (a press counts as outside only when every window of the menu could be asked and none holds the pointer)
                let outside = pressed
                    && geo::cursor().is_some_and(|c| {
                        let rects: Vec<_> = wins.iter().filter_map(|w| screen_rect(*w, cx)).collect();
                        rects.len() == wins.len() && !rects.iter().any(|r| r.contains(c.0, c.1))
                    });
                if geo::menu_orphaned(outside, front_is_ours(), opened.elapsed().as_millis() as u64) {
                    log::info!("menu: put away by its watch (it was not the window in front)");
                    let _ = h.main.update(cx, |_, window, cx| close(window, cx));
                    return false;
                }
                true
            });
            if !go_on {
                break;
            }
        }
    })
    .detach();
}

/// Closes the open menu (if any) and gives focus back. `window` is the window whose handler
/// asks (the app window, or one of the menu's own popups).
pub fn close(window: &mut Window, cx: &mut App) {
    let Some(h) = host(cx) else { return };
    cx.set_global(Host(None));
    if !h.popup {
        if let Some(f) = h.restore {
            window.focus(&f, cx);
        }
        window.refresh();
        return;
    }
    gpui_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
    cx.refresh_windows();
    let wins: Vec<AnyWindowHandle> = h.wins.borrow().iter().map(|w| w.0).collect();
    // after the current update: a window can't be removed while it is the one being updated
    cx.defer(move |cx| {
        for w in wins {
            let _ = w.update(cx, |_, window, _| window.remove_window());
        }
        // A menu opened meanwhile (a right click on another file while this one was open, which closes this one first): the app's
        // window is not activated again, that took the new menu's windows out of the front and so closed the new menu at once
        // (issue 203: "Right-clicking on another file ... only dismisses the previous context menu").
        if host(cx).is_some() {
            return;
        }
        let _ = h.main.update(cx, |_, window, cx| {
            window.activate_window();
            if let Some(f) = &h.restore {
                window.focus(f, cx);
            }
            window.refresh();
        });
    });
}

/// Runs a menu command in the app window (never in a popup), after the menu is gone.
fn run_in_main(run: Run, window: &mut Window, cx: &mut App) {
    let main = host(cx).filter(|h| h.popup).map(|h| h.main);
    close(window, cx);
    match main {
        Some(main) => cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, cx| run(window, cx));
        }),
        None => run(window, cx),
    }
}

/// Opens / rebuilds / closes level windows to match the menu state. False if the root popup
/// could not be created.
fn sync_popups(view: &Entity<MenuView>, cx: &mut App) -> bool {
    let (wanted, have, dark, liquid, display, background) = {
        let m = view.read(cx);
        let Some(pp) = &m.popup else { return false };
        let display = pp.display;
        let rects = m.layout(pp.area, pp.anchor);
        let wanted: Vec<LevelKey> = rects
            .iter()
            .enumerate()
            .map(|(lv, r)| LevelKey { root_gen: m.root_gen, path: m.open[..lv].to_vec(), bounds: *r })
            .collect();
        let have: Vec<(AnyWindowHandle, LevelKey)> = pp.wins.borrow().clone();
        (
            wanted,
            have,
            matches!(cx.window_appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark),
            m.liquid,
            display,
            m.background,
        )
    };
    let dark = match crate::settings::theme_override() {
        crate::settings::ThemePref::Light => false,
        crate::settings::ThemePref::Dark | crate::settings::ThemePref::Black => true,
        crate::settings::ThemePref::System => dark,
    };
    let keep = have.iter().zip(&wanted).take_while(|(h, w)| h.1.same_window(w)).count();
    let mut wins: Vec<(AnyWindowHandle, LevelKey)> = have[..keep].to_vec();
    // open the new ones first (so focus moves to a menu window, never to nothing), then drop
    // the stale ones
    for (lv, key) in wanted.iter().enumerate().skip(keep) {
        match open_level(view.clone(), lv, key.bounds, lv == 0, dark, liquid, display, background, cx) {
            Some(h) => wins.push((h, key.clone())),
            None if lv == 0 => return false,
            None => break,
        }
    }
    let stale: Vec<AnyWindowHandle> = have[keep..].iter().map(|h| h.0).collect();
    if let Some(pp) = &view.read(cx).popup {
        *pp.wins.borrow_mut() = wins;
    }
    if !stale.is_empty() {
        cx.defer(move |cx| {
            for w in stale {
                let _ = w.update(cx, |_, window, _| window.remove_window());
            }
        });
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn open_level(
    view: Entity<MenuView>,
    level: usize,
    bounds: Bounds<Pixels>,
    focus: bool,
    dark: bool,
    liquid: bool,
    display: Option<DisplayId>,
    background: WindowBackgroundAppearance,
    cx: &mut App,
) -> Option<AnyWindowHandle> {
    let opaque = matches!(background, WindowBackgroundAppearance::Opaque);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: display,
        titlebar: None,
        focus,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        // The panel is opaque. Its rounded corners must clear to transparent instead of white.
        window_background: if opaque { WindowBackgroundAppearance::Transparent } else { theme::window_material(background) },
        ..Default::default()
    };
    let r = cx.open_window(opts, move |w, cx| {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(h) = w.window_handle() {
            if let RawWindowHandle::Win32(h) = h.as_raw() {
                rf_win::window::set_dark_mode(h.hwnd.get(), dark);
                crate::glass::keep_out_of_capture(h.hwnd.get());
            }
        }
        // (Stephen's patch: on the custom Acrylic, the main windows' corners)
        if !opaque && !liquid && theme::popups_follow_acrylic() {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(RawWindowHandle::Win32(h)) = HasWindowHandle::window_handle(w).map(|h| h.as_raw()) {
                theme::round_popup_corners(h.hwnd.get(), cx);
            }
        }
        cx.new(|cx| LevelView::new(view, level, liquid.then_some(dark), opaque, bounds, w, cx))
    });
    match r {
        Ok(h) => Some(h.into()),
        Err(e) => {
            log::warn!("menu popup: {e:#}");
            None
        }
    }
}

/// One level of a popup menu, filling its own Acrylic window.
struct LevelView {
    menu: Entity<MenuView>,
    level: usize,
    opaque: bool,
    focus: FocusHandle,
    /// The glass behind this level's window, in the liquid look.
    glass: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
    /// Stephen's patch: where the window was opened (its top, logical), the top and height it was last given, and its top on the
    /// screen (physical) when it was opened: it is moved from there as its level's rows come and go.
    opened_y: f32,
    applied: (f32, f32),
    base_top: Rc<std::cell::Cell<Option<i32>>>,
}

impl LevelView {
    /// `liquid`: `Some(dark)` to sit on glass, `None` for the Acrylic window.
    fn new(
        menu: Entity<MenuView>,
        level: usize,
        liquid: Option<bool>,
        opaque: bool,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subs = vec![
            cx.observe(&menu, |_, _, cx| cx.notify()),
            // clicking anywhere outside the menu's windows closes it
            cx.observe_window_activation(window, |this: &mut Self, window, cx| {
                if window.is_window_active() {
                    return;
                }
                let menu = this.menu.clone();
                cx.defer(move |cx| {
                    let Some(h) = host(cx).filter(|h| h.view == menu) else { return };
                    let ours: Vec<AnyWindowHandle> = h.wins.borrow().iter().map(|w| w.0).collect();
                    let active = cx.active_window();
                    if active.is_none_or(|a| !ours.contains(&a)) {
                        if let Some(k) = OPENER.with(|o| o.take()) {
                            CLOSED_BY.with(|c| c.set(Some((k, Instant::now()))));
                        }
                        let _ = h.main.update(cx, |_, window, cx| close(window, cx));
                    }
                });
            }),
        ];
        let focus = cx.focus_handle();
        if level == 0 {
            window.focus(&focus, cx);
        }
        let glass = liquid.map(|dark| PopupGlass::start(crate::look::window::hwnd_of(window), dark));
        let watch = glass.is_some().then(|| glass_watch::watch(cx, |this: &mut Self| this.glass.as_mut()));
        let (y, h) = (f32::from(bounds.origin.y), f32::from(bounds.size.height));
        Self { menu, level, opaque, focus, glass, _watch: watch, _subs: subs, opened_y: y, applied: (y, h), base_top: Default::default() }
    }
}

impl Render for LevelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let level = self.level;
        // (Stephen's patch) the window follows its level as rows come and go: the same window, a little higher or lower at every
        // frame of the reveal. The level's content is laid out for the height it will have, so nothing scrolls on the way.
        let place = self.menu.read(cx).level_place(level);
        let vh = place.map_or(f32::from(window.viewport_size().height), |(_, full)| full);
        if let Some((want, _)) = place {
            let (y, h) = (f32::from(want.origin.y), f32::from(want.size.height));
            if (y - self.applied.0).abs() > 0.25 || (h - self.applied.1).abs() > 0.25 {
                self.applied = (y, h);
                let (y0, base) = (self.opened_y, self.base_top.clone());
                let hwnd = crate::look::window::hwnd_of(window);
                let s = window.scale_factor();
                // In a task of its own, outside every update: Windows sends the new size to the window at once, and the toolkit
                // can only take it when the app is not held (`gpui_windows::reentry`). Moved from inside a frame, the window grew
                // and the toolkit never heard: the menu's fill stayed at the old height, with the bare window under it.
                cx.spawn(async move |_, _| {
                    if let Some((r, _)) = rf_win::window::rect(hwnd) {
                        // (from where it was opened, not from where it is: no rounding adds up over the frames)
                        let top0 = base.get().unwrap_or(r[1]);
                        base.set(Some(top0));
                        let top = top0 + ((y - y0) * s).round() as i32;
                        // (Stephen's patch: the window is that much taller than the menu it shows: without it the menu's bottom
                        // padding was cut when rows arrived)
                        let tall = ((h * s).round() as i32).max(1) + rf_win::window::frame_height(hwnd);
                        rf_win::window::place_quietly(hwnd, [r[0], top, r[2], top + tall]);
                    }
                })
                .detach();
            }
        }
        if self.menu.read(cx).reveal_busy() {
            window.request_animation_frame();
        }
        let panel = self.menu.update(cx, |m, cx| {
            let levels = m.levels();
            levels.get(level).cloned().map(|items| m.render_level(level, &items, &p, Some(vh), cx))
        });
        // the highlight capsule is still gliding: draw again next frame (and only then)
        if self.menu.read(cx).glide_busy(level) {
            window.request_animation_frame();
        }
        // (Stephen's patch) the level comes in: a fade and a few pixels of travel, down for the menu, sideways for a submenu
        let t = self.menu.read(cx).entrance(level);
        if t < 1.0 {
            window.request_animation_frame();
        }
        // (up, for a menu that stands above the point it was opened at)
        let way = if level == 0 && self.menu.read(cx).quick_low.get() { 1. } else { -1. };
        let off = px(way * crate::motion::DROP * (1.0 - t));
        let panel = panel.map(|panel| {
            let d = div().size_full().relative().opacity(t).child(panel);
            if level == 0 { d.top(off) } else { d.left(off) }
        });
        // Solid menus take their colors from the theme.
        let surface = if self.opaque {
            div().size_full().rounded(theme::RADIUS).bg(p.card_bg).border_1().border_color(p.border).shadow_lg()
        } else {
            let fill = self.glass.as_ref().map(|g| glass_watch::panel_fill(p.dark, g.fallback())).or_else(|| theme::popup_fill(&p));
            let d = div().size_full().when_some(fill, |d, f| d.bg(f));
            if self.glass.is_none() && theme::popups_follow_acrylic() { theme::with_acrylic_layers(&p, d) } else { d }
        };
        surface
            .track_focus(&self.focus)
            .text_color(p.text)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.menu.update(cx, |m, cx| m.on_key(ev, window, cx));
            }))
            .children(panel)
    }
}

// ---------- shell icons: one RenderImage per distinct bitmap, reused across menus ----------

#[derive(Default)]
struct IconCache(std::collections::HashMap<u64, Arc<RenderImage>>);
impl Global for IconCache {}

pub fn shell_icon(icon: &rf_win::ctxmenu::ShellIcon, cx: &mut App) -> Option<Arc<RenderImage>> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (icon.width, icon.height).hash(&mut h);
    icon.bgra.hash(&mut h);
    let key = h.finish();
    if !cx.has_global::<IconCache>() {
        cx.set_global(IconCache::default());
    }
    if let Some(img) = cx.global::<IconCache>().0.get(&key) {
        return Some(img.clone());
    }
    let buf = image::RgbaImage::from_raw(icon.width, icon.height, icon.bgra.clone())?;
    let img = Arc::new(RenderImage::new(vec![image::Frame::new(buf)]));
    let cache = &mut cx.global_mut::<IconCache>().0;
    if cache.len() >= 256 {
        // rare (hundreds of distinct extension icons): start over, free the atlas tiles
        let old: Vec<Arc<RenderImage>> = cache.drain().map(|(_, v)| v).collect();
        cx.defer(move |cx| {
            for img in old {
                cx.drop_image(img, None);
            }
        });
    }
    cx.global_mut::<IconCache>().0.insert(key, img.clone());
    Some(img)
}

/// What the highlight capsule of one level does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Capsule {
    /// Sits behind this row.
    Row(usize),
    /// The pointer is on a row that cannot be chosen: no capsule is drawn, but its place is kept.
    Hidden,
    /// No row has it (and it forgets its place).
    Gone,
}

/// The row the highlight capsule sits behind in level `lv`: the keyboard's or the pointer's row (`hl` is (level, row)), else the row
/// whose submenu is open (`open[lv]`).
fn capsule_target(hl: Option<(usize, usize)>, open: &[usize], lv: usize, items: &[Item]) -> Capsule {
    let on_level = hl.filter(|&(l, ix)| l == lv && ix < items.len());
    if let Some((_, ix)) = on_level.filter(|&(_, ix)| items[ix].selectable()) {
        return Capsule::Row(ix);
    }
    if let Some(ix) = open.get(lv).copied().filter(|&ix| ix < items.len()) {
        return Capsule::Row(ix);
    }
    if on_level.is_some() { Capsule::Hidden } else { Capsule::Gone }
}

/// Whether a menu of height `h` with its top at `y`, opened at `pointer`, has the pointer in its lower half: its quick buttons
/// then stand at its bottom.
fn quick_goes_low(pointer: f32, y: f32, h: f32) -> bool {
    pointer - y > h / 2.
}

/// A list without separators at its ends or two in a row (what is left when a row between them goes).
pub(crate) fn without_stray_separators(items: Vec<Item>) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::with_capacity(items.len());
    for it in items {
        if matches!(it, Item::Separator) && out.last().is_none_or(|l| matches!(l, Item::Separator)) {
            continue;
        }
        out.push(it);
    }
    while matches!(out.last(), Some(Item::Separator)) {
        out.pop();
    }
    out
}

fn level_height(items: &[Item], quick: bool, m: &Metrics) -> f32 {
    m.pad_y * 2. + if quick { QUICK_H } else { 0. } + items.iter().map(|i| i.height(m)).sum::<f32>()
}

impl MenuView {
    /// Replaces the top-level items (a drop-down whose content arrives late).
    pub fn set_root(&mut self, items: Vec<Item>, cx: &mut Context<Self>) {
        let before = self.levels();
        self.root = Rc::new(items);
        self.root_gen += 1;
        self.open.clear();
        self.hl = None;
        self.glides.borrow_mut().clear();
        self.note_change(before);
        cx.notify();
    }

    /// Stephen's patch: the levels' rows changed (they were `before`): each level that shows other rows now makes room for them over
    /// a moment instead of at once (`Reveal`). A change that follows another in the same moment is one change with it.
    fn note_change(&mut self, before: Vec<Rc<Vec<Item>>>) {
        if !crate::motion::enabled() {
            return;
        }
        let m = liquid::metrics(self.liquid);
        let after = self.levels();
        for (lv, now) in after.iter().enumerate() {
            let Some(was) = before.get(lv) else { break };
            let path = self.open.get(..lv).unwrap_or(&self.open).to_vec();
            let (was, since) = match self.reveals.get(&lv) {
                Some(r) if r.path == path && r.since.elapsed() < Duration::from_millis(40) => (r.before.clone(), r.since),
                _ => (was.clone(), Instant::now()),
            };
            if Rc::ptr_eq(&was, now) {
                continue;
            }
            match block_change(&was, now, &m) {
                Some((at, came, gone_h, fresh)) => {
                    self.reveals.insert(lv, Reveal { path, before: was, at, came, gone_h, fresh, since });
                }
                None => {
                    self.reveals.remove(&lv);
                }
            }
        }
    }

    /// The reveal of level `lv` that is under way, and how far it is (eased, below 1).
    fn reveal_of(&self, lv: usize, items: &[Item]) -> Option<(&Reveal, f32)> {
        let r = self.reveals.get(&lv)?;
        if self.open.get(..lv) != Some(r.path.as_slice()) || r.at + r.came > items.len() {
            return None;
        }
        let t = crate::motion::progress(r.since, crate::motion::FAST, crate::motion::ease_enter);
        (t < 1.0).then_some((r, t))
    }

    /// How much of level `lv`'s height is not shown yet (below 0: rows went, and their place is still closing).
    fn hidden_h(&self, lv: usize, items: &[Item], m: &Metrics) -> f32 {
        self.reveal_of(lv, items).map_or(0., |(r, t)| {
            let came_h: f32 = items[r.at..r.at + r.came].iter().map(|i| i.height(m)).sum();
            (came_h - r.gone_h) * (1.0 - t)
        })
    }

    /// Whether some level is still making room (frames are asked for meanwhile, and only then).
    fn reveal_busy(&self) -> bool {
        crate::motion::enabled() && self.reveals.values().any(|r| r.since.elapsed() < crate::motion::FAST)
    }

    /// Where level `lv`'s popup window stands now, and the height its content is laid out for.
    fn level_place(&self, lv: usize) -> Option<(Bounds<Pixels>, f32)> {
        let pp = self.popup.as_ref()?;
        self.layout_ex(pp.area, pp.anchor).get(lv).copied()
    }

    /// Takes the rows of the last menu of this kind out again: nothing came for them.
    fn drop_holders(&mut self) {
        if !self.root.iter().any(is_holder) {
            return;
        }
        let root: Vec<Item> = self.root.iter().filter(|i| !is_holder(i)).cloned().collect();
        self.root = Rc::new(without_stray_separators(root));
        self.open.clear();
        self.hl = None;
        self.glides.borrow_mut().clear();
    }

    /// A row that was clicked before its command came (`early`): the command runs now that it is here.
    fn run_early(&mut self, cx: &mut Context<Self>) {
        let Some(label) = self.early.take() else { return };
        let Some(all) = self.more_all.clone() else { return };
        let run = all.iter().find_map(|i| match i {
            Item::Action { label: l, enabled: true, run, .. } if *l == label => Some(run.clone()),
            Item::Sub { label: l, click: Some(run), .. } if *l == label => Some(run.clone()),
            _ => None,
        });
        let me = cx.entity_id();
        let Some(h) = host(cx).filter(|h| h.view.entity_id() == me) else { return };
        if let Some(run) = run {
            cx.defer(move |cx| {
                let _ = h.main.update(cx, |_, window, cx| run_in_main(run, window, cx));
            });
        }
    }

    /// Replaces the lazy submenu `key` in the top level by its (loaded) items.
    pub fn inline_pending(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let Some(Pending::Ready(items)) = self.pending.get(key) else { return };
        let items = items.clone();
        let before = self.levels();
        let mut root: Vec<Item> = Vec::with_capacity(self.root.len() + items.len());
        for it in self.root.iter() {
            match it {
                Item::Sub { items: Sub::Pending { key: k, .. }, .. } if *k == key => root.extend(items.iter().cloned()),
                other => root.push(other.clone()),
            }
        }
        // no separator at the end
        while matches!(root.last(), Some(Item::Separator)) {
            root.pop();
        }
        self.root = Rc::new(root);
        self.root_gen += 1;
        self.open.clear();
        self.glides.borrow_mut().clear();
        self.note_change(before);
        cx.notify();
    }

    /// Takes the lazy submenu `key` out of the menu for now: it is added at the end (after a line) when its items arrive and are not
    /// empty, and never shown when they are (issue 368: "Show more options" showed for a moment and then went).
    pub fn hold_back(&mut self, key: &'static str) {
        let pos = self.root.iter().position(|it| matches!(it, Item::Sub { items: Sub::Pending { key: k, .. }, .. } if *k == key));
        if let Some(ix) = pos {
            let mut root: Vec<Item> = self.root.iter().cloned().collect();
            let item = root.remove(ix);
            self.root = Rc::new(without_stray_separators(root));
            self.held.insert(key, item);
        }
    }

    pub fn set_pending(&mut self, key: &'static str, p: Pending, cx: &mut Context<Self>) {
        // (Stephen's patch: what the levels showed before, for the room the new rows are given: `note_change`)
        let before = self.levels();
        let more = key == "more";
        let came = matches!(&p, Pending::Ready(v) if !v.is_empty());
        let none = matches!(&p, Pending::Ready(v) if v.is_empty());
        self.set_pending_now(key, p, cx);
        if more && !came {
            // nothing came for the rows of the last menu of this kind: they go (and are not shown the next time, when there is
            // nothing for this kind of item any more)
            self.drop_holders();
            self.early = None;
            if none && let Some(kind) = self.pin_kind.clone() {
                PIN_CACHE.with(|c| c.borrow_mut().remove(&kind));
                SUB_CACHE.with(|c| c.borrow_mut().remove(&kind));
            }
        }
        self.note_change(before);
        if more {
            self.run_early(cx);
        }
    }

    fn set_pending_now(&mut self, key: &'static str, p: Pending, cx: &mut Context<Self>) {
        // (Stephen's patch: extensions the user pinned stand in the menu itself, the rest under "More extensions")
        if key == "more"
            && let Pending::Ready(items) = &p
            && !items.is_empty()
            && self.root.iter().any(|it| matches!(it, Item::Sub { items: Sub::Pending { key: "more", .. }, .. }))
        {
            self.more_all = Some(items.clone());
            self.apply_pins(cx);
            return;
        }
        let empty = matches!(&p, Pending::Ready(v) if v.is_empty());
        // a held-back row whose items came: it joins the menu at the end
        if !empty && matches!(p, Pending::Ready(_)) && let Some(item) = self.held.remove(key) {
            let mut root: Vec<Item> = self.root.iter().cloned().collect();
            root.push(Item::Separator);
            root.push(item);
            self.root = Rc::new(without_stray_separators(root));
            self.root_gen += 1;
            self.glides.borrow_mut().clear();
        }
        self.pending.insert(key, p);
        // Nothing came for a submenu that has nothing else to show: its row goes, rather than opening on "No other options"
        // (issue 368: "Show more options" with nothing under it)
        if empty {
            let pos = self.root.iter().position(|it| matches!(it, Item::Sub { items: Sub::Pending { key: k, fallback: None }, click: None, .. } if *k == key));
            if let Some(ix) = pos {
                let mut root: Vec<Item> = self.root.iter().cloned().collect();
                root.remove(ix);
                self.root = Rc::new(without_stray_separators(root));
                self.root_gen += 1;
                self.open.clear();
                self.hl = None;
                self.glides.borrow_mut().clear();
            }
        }
        cx.notify();
    }

    /// How far level `lv` is into its entrance (0..=1, eased; 1: it stands). Fluent's flyout: 167 ms, fast out and slow in.
    fn entrance(&self, lv: usize) -> f32 {
        let since = if lv == 0 {
            self.born
        } else {
            let path = self.open.get(..lv).unwrap_or(&self.open).to_vec();
            let mut subs = self.sub_since.borrow_mut();
            // (a submenu that closed is forgotten: opened again, it comes in again)
            subs.retain(|k, _| self.open.starts_with(k));
            *subs.entry(path).or_insert_with(Instant::now)
        };
        crate::motion::progress(since, crate::motion::FAST, crate::motion::ease_enter)
    }

    /// The kind of this menu and the placeholder rows it was opened with (see `pinned_placeholders`).
    pub fn set_pin_kind(&mut self, kind: String, placeholders: Vec<SharedString>) {
        self.pin_kind = Some(kind);
        self.placeholders = placeholders;
    }

    fn labeled_quick(&self) -> bool {
        // (the empty space's row of two, Paste and Properties, looks like the item menu's row too: big buttons with their names)
        self.explorer_context && self.quick.len() >= 2
    }

    fn quick_h(&self) -> f32 {
        if self.labeled_quick() { QUICK_H_LABELED } else { QUICK_H }
    }

    /// The row's label when it is one of the shell's extensions (it can be pinned to the menu, or is).
    fn ext_label(&self, item: &Item) -> Option<SharedString> {
        let label = match item {
            Item::Action { label, .. } | Item::Sub { label, .. } => label,
            Item::Separator => return None,
        };
        let all = self.more_all.as_ref()?;
        all.iter().any(|i| matches!(i, Item::Action { label: l, .. } | Item::Sub { label: l, .. } if l == label)).then(|| label.clone())
    }

    /// Splits the extensions: the pinned ones go into the top level right above "More extensions" (after a line), the rest stay under
    /// it. Called when they come and after every pin or unpin.
    fn apply_pins(&mut self, cx: &mut Context<Self>) {
        let Some(all) = self.more_all.clone() else { return };
        // (the names seen go into the settings' list of extensions, once each)
        let seen: Vec<String> = all
            .iter()
            .filter_map(|i| match i {
                Item::Action { label, .. } | Item::Sub { label, .. } => Some(label.to_string()),
                Item::Separator => None,
            })
            .collect();
        // (and their pictures into the config folder, for the same list: `ext_icon_path`)
        for i in all.iter() {
            if let Item::Action { label, icon: MenuIcon::Image(img), .. } | Item::Sub { label, icon: MenuIcon::Image(img), .. } = i {
                save_ext_icon(label, img);
            }
        }
        let known = cx.global::<crate::settings::Settings>().menu.known_ext.clone();
        let new: Vec<String> = seen.into_iter().filter(|n| !n.trim().is_empty() && !known.contains(n)).collect();
        if !new.is_empty() {
            crate::settings::update(cx, move |s| {
                for n in new {
                    if !s.menu.known_ext.contains(&n) {
                        s.menu.known_ext.push(n);
                    }
                }
            });
        }
        let submenu = cx.global::<crate::settings::Settings>().menu.ext_submenu || !self.explorer_context;
        let pins = cx.global::<crate::settings::Settings>().menu.pinned_ext.clone();
        let pinned_apps = cx.global::<crate::settings::Settings>().menu.pinned_apps.clone();
        let label = |i: &Item| match i {
            Item::Action { label, .. } | Item::Sub { label, .. } => Some(label.to_string()),
            Item::Separator => None,
        };
        // a row is pinned by its own name (the pin on the row) or by its app (Windows' settings' switches)
        let is_pinned = |i: &Item| {
            label(i).is_some_and(|l| pins.iter().any(|p| *p == l) || ext_family(&l).is_some_and(|f| pinned_apps.contains(&f)))
        };
        // (in the Windows look the submenu has the apps' commands alone, as Windows 11's "App extensions": the classic menu's own
        // items are under "Show more options")
        let in_submenu = |i: &Item| !self.explorer_context || matches!(i, Item::Separator) || label(i).is_some_and(|l| ext_family(&l).is_some());
        let pinned: Vec<Item> = all.iter().filter(|i| is_pinned(i)).cloned().collect();
        let rest: Vec<Item> = without_stray_separators(all.iter().filter(|i| !is_pinned(i) && in_submenu(i)).cloned().collect());
        // remember this menu's pinned rows for the next one of its kind
        if let Some(kind) = self.pin_kind.clone() {
            let rows: Vec<HeldRow> = pinned
                .iter()
                .filter_map(|i| match i {
                    Item::Action { label, icon, .. } | Item::Sub { label, icon, .. } => Some((label.clone(), icon.clone(), matches!(i, Item::Sub { .. }))),
                    Item::Separator => None,
                })
                .collect();
            PIN_CACHE.with(|c| c.borrow_mut().insert(kind.clone(), rows));
            let sub_rows: Vec<HeldRow> = rest
                .iter()
                .filter_map(|i| match i {
                    Item::Action { label, icon, .. } | Item::Sub { label, icon, .. } => Some((label.clone(), icon.clone(), matches!(i, Item::Sub { .. }))),
                    Item::Separator => None,
                })
                .collect();
            SUB_CACHE.with(|c| c.borrow_mut().insert(kind, sub_rows));
        }
        let first = self.root_base.is_none();
        if first && !self.placeholders.is_empty() {
            // (the placeholder rows, and the line before them, are not part of the menu's own rows)
            let mut own: Vec<Item> = Vec::new();
            for it in self.root.iter() {
                if !is_holder(it) {
                    own.push(it.clone());
                }
            }
            self.root_base = Some(Rc::new(without_stray_separators(own)));
        }
        let base = self.root_base.get_or_insert_with(|| self.root.clone()).clone();
        // (nothing pinned and nothing pinned before: the top level stays as it is, and its window is not built again; rebuilding it
        // as the extensions came made the open menu flicker and jump)
        if pinned.is_empty() && submenu && self.placeholders.is_empty() && (first || Rc::ptr_eq(&self.root, &base)) {
            self.pending.insert("more", Pending::Ready(Rc::new(rest)));
            cx.notify();
            return;
        }
        let mut root: Vec<Item> = Vec::with_capacity(base.len() + pinned.len() + 1);
        for it in base.iter() {
            if matches!(it, Item::Sub { items: Sub::Pending { key: "more", .. }, .. }) && !pinned.is_empty() {
                if !matches!(root.last(), Some(Item::Separator) | None) {
                    root.push(Item::Separator);
                }
                root.extend(pinned.iter().cloned());
            }
            // ("App extensions" switched off: the extensions that are not pinned are not in the menu at all)
            if !submenu && matches!(it, Item::Sub { items: Sub::Pending { key: "more", .. }, .. }) {
                continue;
            }
            root.push(it.clone());
        }
        let root = without_stray_separators(root);
        self.pending.insert("more", Pending::Ready(Rc::new(rest)));
        // the same rows as the menu has now (the placeholders were right): drawn again in its window, not a new window
        let same_shape = root.len() == self.root.len()
            && root.iter().zip(self.root.iter()).all(|(a, b)| match (a, b) {
                (Item::Separator, Item::Separator) => true,
                (Item::Action { label: x, .. } | Item::Sub { label: x, .. }, Item::Action { label: y, .. } | Item::Sub { label: y, .. }) => x == y,
                _ => false,
            });
        self.root = Rc::new(root);
        if !same_shape {
            self.root_gen += 1;
            self.open.clear();
            self.hl = None;
            self.glides.borrow_mut().clear();
        }
        cx.notify();
    }

    fn toggle_pin(&mut self, label: SharedString, cx: &mut Context<Self>) {
        let l = label.to_string();
        crate::settings::update(cx, move |s| {
            if let Some(i) = s.menu.pinned_ext.iter().position(|p| *p == l) {
                s.menu.pinned_ext.remove(i);
            } else {
                s.menu.pinned_ext.push(l);
            }
        });
        self.apply_pins(cx);
    }

    fn sub_items(&self, item: &Item) -> Option<Rc<Vec<Item>>> {
        match item {
            Item::Sub { items: Sub::Items(v), .. } => Some(v.clone()),
            Item::Sub { items: Sub::Pending { key, fallback }, .. } => Some(match (self.pending.get(key), fallback) {
                (Some(Pending::Ready(v)), _) if !v.is_empty() => v.clone(),
                (None, Some(f)) => f.clone(),
                // (Stephen's patch: the rows of the last menu of this kind stand in only until this menu's own answer is here;
                // when nothing came they are not left there, looking like commands)
                (Some(Pending::Ready(_) | Pending::Failed), Some(f)) if !f.iter().any(is_holder) => f.clone(),
                (Some(Pending::Ready(_)), _) => Rc::new(vec![placeholder(crate::t!("Başka seçenek yok"))]),
                (None, None) => Rc::new(vec![placeholder(crate::t!("Yükleniyor…"))]),
                (Some(Pending::Failed), _) => Rc::new(vec![placeholder(crate::t!("Seçenekler yüklenemedi"))]),
            }),
            _ => None,
        }
    }

    /// Items of every visible level: root, then each open submenu.
    fn levels(&self) -> Vec<Rc<Vec<Item>>> {
        let mut out = vec![self.root.clone()];
        for &ix in &self.open {
            let Some(item) = out.last().and_then(|l| l.get(ix)).cloned() else { break };
            match self.sub_items(&item) {
                Some(v) => out.push(v),
                None => break,
            }
        }
        out
    }

    fn activate(&mut self, level: usize, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_as(level, ix, false, window, cx)
    }

    /// `open_sub`: a submenu row opens its submenu even when a click on it does something (the right arrow).
    fn activate_as(&mut self, level: usize, ix: usize, open_sub: bool, window: &mut Window, cx: &mut Context<Self>) {
        let levels = self.levels();
        let Some(item) = levels.get(level).and_then(|l| l.get(ix)).cloned() else { return };
        // (Stephen's patch) a row of the last menu of this kind, whose own command has not come yet: it runs when it comes, a
        // moment later (`run_early`); the menu stays until then
        if is_holder(&item)
            && let Item::Action { label, .. } = &item
        {
            self.early = Some(label.clone());
            return;
        }
        match item {
            Item::Action { enabled: true, run, .. } => run_in_main(run, window, cx),
            Item::Sub { click: Some(run), .. } if !open_sub => run_in_main(run, window, cx),
            Item::Sub { .. } => {
                self.open.truncate(level);
                self.open.push(ix);
                self.hl = Some((level + 1, usize::MAX));
                self.skip_to_selectable(1, cx);
                cx.notify();
            }
            _ => {}
        }
    }

    fn hover_row(&mut self, level: usize, ix: usize, is_sub: bool, cx: &mut Context<Self>) {
        self.hl = Some((level, ix));
        self.hover_gen += 1;
        let gen_ = self.hover_gen;
        // already showing exactly this: nothing to schedule
        if is_sub && self.open.len() == level + 1 && self.open[level] == ix {
            cx.notify();
            return;
        }
        if !is_sub && self.open.len() <= level {
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_DELAY).await;
            let _ = this.update(cx, |m, cx| {
                if m.hover_gen != gen_ {
                    return;
                }
                m.open.truncate(level);
                if is_sub {
                    m.open.push(ix);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Moves the keyboard highlight within its level by `dir`, skipping separators.
    fn skip_to_selectable(&mut self, dir: isize, _cx: &mut Context<Self>) {
        let levels = self.levels();
        let (lv, start) = self.hl.unwrap_or((0, usize::MAX));
        let Some(items) = levels.get(lv) else { return };
        let n = items.len() as isize;
        if n == 0 {
            return;
        }
        // usize::MAX = "before the first / after the last"
        let mut i = if start == usize::MAX { if dir > 0 { -1 } else { n } } else { start as isize };
        for _ in 0..n {
            i = (i + dir).rem_euclid(n);
            if items[i as usize].selectable() {
                self.hl = Some((lv, i as usize));
                return;
            }
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        match key {
            "escape" => close(window, cx),
            "down" | "up" => {
                if self.hl.is_none() {
                    self.hl = Some((self.open.len(), usize::MAX));
                }
                self.skip_to_selectable(if key == "down" { 1 } else { -1 }, cx);
                cx.notify();
            }
            "right" => {
                if let Some((lv, ix)) = self.hl {
                    let is_sub = self.levels().get(lv).and_then(|l| l.get(ix)).is_some_and(|i| matches!(i, Item::Sub { .. }));
                    if is_sub {
                        self.activate_as(lv, ix, true, window, cx);
                    }
                }
            }
            "left" => {
                if let Some((lv, _)) = self.hl.filter(|(lv, _)| *lv > 0) {
                    let parent = self.open[lv - 1];
                    self.open.truncate(lv - 1);
                    self.hl = Some((lv - 1, parent));
                    cx.notify();
                }
            }
            "enter" | "space" => {
                if let Some((lv, ix)) = self.hl {
                    self.activate(lv, ix, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_quick(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let explorer_toolbar = self.labeled_quick();
        // (Stephen's patch: the row takes in the menu's padding at its end, so that the buttons stand in the middle between the
        // menu's edge and the line, the same at the top and at the bottom; the menu's height is what it was)
        let mut row = h_flex().h(px(self.quick_h() - 1. + liquid::metrics(self.liquid).pad_y)).px_1().items_center();
        if explorer_toolbar {
            row = row.w_full();
        } else {
            row = row.gap_1();
        }
        for (i, q) in self.quick.iter().enumerate() {
            let run = q.run.clone();
            let tip = q.tip.clone();
            let icon = q.icon;
            let tint = (!self.original_icons && self.windows_icons).then(|| explorer_icon_color(icon, p.dark)).flatten();
            row = row.child(
                div()
                    .id(("mq", i))
                    .when(explorer_toolbar, |d| d.flex_1().flex_col().gap_1())
                    .when(!explorer_toolbar, |d| d.w(px(36.)))
                    .h(px(if explorer_toolbar { 52. } else { 32. }))
                    // (the picture and the name a touch lower: the name's line has more room under its letters than the picture
                    // has over its own, so centred by their boxes they looked high)
                    .when(explorer_toolbar, |d| d.pt(px(3.)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(w, cx))
                    .text_color(if q.enabled { p.text } else { p.text_tertiary })
                    .when(q.enabled, |d| {
                        d.hover(|s| s.bg(p.hover))
                            .active(|s| s.bg(p.pressed))
                            .on_click(cx.listener(move |_, _, window, cx| run_in_main(run.clone(), window, cx)))
                    })
                    .child(if self.original_icons {
                        Icon::new(q.icon).size(px(16.)).into_any_element()
                    } else if let Some(el) = self
                        .windows_icons
                        .then(|| crate::twotone::element(icon, px(16.), if q.enabled { p.text } else { p.text_tertiary }, p.dark, q.enabled))
                        .flatten()
                    {
                        el
                    } else if self.windows_icons {
                        lucide_menu_icon(icon, true, false, tint)
                    } else {
                        Icon::new(q.icon).size(px(16.)).into_any_element()
                    })
                    // (the name under the picture, as Windows 11's menu has it: the tip without its shortcut)
                    .when(explorer_toolbar, |d| {
                        let name = q.tip.split("  (").next().unwrap_or("").trim().to_string();
                        d.child(div().text_xs().whitespace_nowrap().child(name))
                    }),
            );
            if explorer_toolbar && i + 1 < self.quick.len() {
                row = row.child(div().w(px(1.)).h(px(30.)).bg(p.divider));
            }
        }
        // (the line is between the buttons and the rows, whichever end they are at)
        let line = div().h(px(1.)).mx(px(-liquid::metrics(self.liquid).pad_x)).bg(p.divider);
        if self.quick_low.get() {
            v_flex().child(line).child(row).into_any_element()
        } else {
            v_flex().child(row).child(line).into_any_element()
        }
    }

    fn capsule_row(&self, lv: usize, items: &[Item]) -> Capsule {
        capsule_target(self.hl, &self.open, lv, items)
    }

    /// Where the capsule of level `lv` is drawn now (top, in the list's own coordinates), or `None` when no row has it. The capsule
    /// glides: a new row aims it there and it moves over about 120 ms.
    fn capsule_top(&self, lv: usize, items: &[Item], m: &Metrics) -> Option<f32> {
        let key = self.open.get(..lv).unwrap_or(&self.open).to_vec();
        let ix = match self.capsule_row(lv, items) {
            Capsule::Row(ix) => ix,
            // over a row that cannot be chosen: not drawn, but it keeps its place, so the next row it goes to is a glide from there
            Capsule::Hidden => return None,
            Capsule::Gone => {
                self.glides.borrow_mut().remove(&key);
                return None;
            }
        };
        let row_top: f32 = items[..ix].iter().map(|i| i.height(m)).sum();
        let to = liquid::highlight_top(row_top, m);
        let mut all = self.glides.borrow_mut();
        let g = all.entry(key).or_insert_with(|| Glide::at(to));
        Some(g.aim(to, Instant::now(), crate::settings::animations()))
    }

    /// Whether the capsule of level `lv` is still on its way.
    fn glide_busy(&self, lv: usize) -> bool {
        if !self.liquid {
            return false;
        }
        let key = self.open.get(..lv).unwrap_or(&self.open).to_vec();
        self.glides.borrow().get(&key).is_some_and(|g| g.running(Instant::now(), crate::settings::animations()))
    }

    /// Whether any level has a capsule on its way (the in-window menu draws all its levels in one view).
    fn any_glide_busy(&self) -> bool {
        (0..=self.open.len()).any(|lv| self.glide_busy(lv))
    }

    /// `column`: the level reserves the leading tick column (liquid look, some row ticked).
    /// A shell extension's row gets a pin at its end (Stephen's patch): shown while the row is highlighted, or always when it is
    /// pinned; a click pins it into the menu itself or takes it back under "More extensions".
    fn with_pin(&self, content: AnyElement, item: &Item, level: usize, ix: usize, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        // (not in the Windows look: there the apps are pinned in Settings > Context menu, as in Windows 11)
        if self.explorer_context {
            return content;
        }
        let Some(label) = self.ext_label(item) else { return content };
        let pinned = cx.global::<crate::settings::Settings>().menu.pinned_ext.iter().any(|x| x.as_str() == label.as_ref());
        let highlighted = self.hl == Some((level, ix)) || self.open.get(level) == Some(&ix);
        let hover = p.hover;
        h_flex()
            .size_full()
            .child(div().flex_1().min_w_0().h_full().child(content))
            .child(
                div()
                    .id(("mpin", level * 1000 + ix))
                    .w(px(28.))
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .hover(move |s| s.bg(hover))
                    .text_color(if pinned { p.accent } else { p.text_secondary })
                    .when(pinned || highlighted, |d| d.child(Icon::new(if pinned { L::PinOff } else { L::Pin }).size(px(14.))))
                    .on_click(cx.listener(move |m, _, _, cx| {
                        cx.stop_propagation();
                        m.toggle_pin(label.clone(), cx);
                    })),
            )
            .into_any_element()
    }

    fn render_row(&self, level: usize, ix: usize, item: &Item, column: bool, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let highlighted = self.hl == Some((level, ix)) || self.open.get(level) == Some(&ix);
        let m = liquid::metrics(self.liquid);
        match item {
            // (no row shrinks: in a level that scrolls, the list squeezed its rows to fit instead, and a submenu then opened beside
            // where its row would have been; issue 175)
            Item::Separator => div()
                .h(px(m.sep_h))
                .flex_shrink_0()
                .flex()
                .items_center()
                .child(div().h(px(1.)).flex_1().mx(px(m.sep_inset)).bg(p.divider))
                .into_any_element(),
            Item::Action { label, icon, hint, enabled, checked, .. } => {
                let enabled = *enabled;
                let content = if self.liquid {
                    // the tick is in the leading column and the icon keeps its place after it
                    row_content(
                        label.clone(),
                        icon.clone(),
                        hint.clone(),
                        false,
                        enabled,
                        liquid::tick_slot(column, *checked),
                        p,
                        self.windows_icons,
                        self.original_icons,
                    )
                } else {
                    row_content(
                        label.clone(),
                        if *checked { MenuIcon::Lucide(L::Check) } else { icon.clone() },
                        hint.clone(),
                        false,
                        enabled,
                        liquid::TickSlot::None,
                        p,
                        self.windows_icons,
                        self.original_icons,
                    )
                };
                div()
                    .id(("mr", level * 1000 + ix))
                    .h(px(m.row_h))
                    .flex_shrink_0()
                    // (the liquid highlight is the capsule behind the rows, not a fill of the row)
                    .when(!self.liquid, |d| d.rounded(px(4.)).when(highlighted && enabled, |d| d.bg(p.hover)).when(enabled, |d| d.active(|s| s.bg(p.pressed))))
                    .on_hover(cx.listener(move |m, on: &bool, _, cx| {
                        if *on {
                            m.hover_row(level, ix, false, cx)
                        }
                    }))
                    .when(enabled, |d| d.on_click(cx.listener(move |m, _, window, cx| m.activate(level, ix, window, cx))))
                    .child(self.with_pin(content, item, level, ix, p, cx))
                    .into_any_element()
            }
            Item::Sub { label, icon, .. } => div()
                .id(("mr", level * 1000 + ix))
                .h(px(m.row_h))
                .flex_shrink_0()
                .when(!self.liquid, |d| d.rounded(px(4.)).when(highlighted, |d| d.bg(p.hover)))
                .on_hover(cx.listener(move |m, on: &bool, _, cx| {
                    if *on {
                        m.hover_row(level, ix, true, cx)
                    }
                }))
                .on_click(cx.listener(move |m, _, window, cx| m.activate(level, ix, window, cx)))
                .child(self.with_pin(
                    row_content(
                        label.clone(),
                        icon.clone(),
                        None,
                        true,
                        true,
                        liquid::tick_slot(column, false),
                        p,
                        self.windows_icons,
                        self.original_icons,
                    ),
                    item,
                    level,
                    ix,
                    p,
                    cx,
                ))
                .into_any_element(),
        }
    }
}

/// The colour File Explorer gives a command's picture in its menus and its command bar (blue for the clipboard, rename, share and sort,
/// yellow for folders, grey for the rest). Also the command bar's, in the Windows look (Stephen's patch).
pub(crate) fn explorer_icon_color(icon: L, dark: bool) -> Option<Hsla> {
    let color = match icon {
        L::Scissors | L::Copy | L::ClipboardCopy | L::ClipboardPaste | L::Share2 | L::Link | L::SquareArrowOutUpRight
        | L::TextCursorInput | L::PencilLine | L::ArrowUpDown | L::ListTree | L::Undo2 | L::Redo2 => {
            if dark { 0x60CDFF } else { 0x0067C0 }
        }
        L::Folder | L::FolderOpen | L::FolderDown | L::FolderInput | L::FolderOutput | L::FolderTree => {
            if dark { 0xF0C75E } else { 0xE2B53A }
        }
        L::Trash | L::Wrench | L::Info | L::FileText => {
            if dark { 0xC5C6C8 } else { 0x626262 }
        }
        _ => return None,
    };
    Some(rgb(color).into())
}

/// A row as the last menu of its kind had it: its name, its picture, and whether it opens a submenu.
type HeldRow = (SharedString, MenuIcon, bool);

thread_local! {
    /// The pinned extensions' rows the last menu of each kind had (Stephen's patch): the next menu of that kind shows them at once,
    /// as they will be, so that the menu does not grow and jump when the extensions come.
    static PIN_CACHE: RefCell<std::collections::HashMap<String, Vec<HeldRow>>> = RefCell::new(Default::default());
}

thread_local! {
    /// The rows "App extensions" had in the last menu of each kind (Stephen's patch): shown at once in the next one, until its own
    /// come (a moment later), instead of "Loading…".
    static SUB_CACHE: RefCell<std::collections::HashMap<String, Vec<HeldRow>>> = RefCell::new(Default::default());
}

/// The lazy submenu of a held row that opens one: never filled, the row is replaced by the real one.
const HOLDER_KEY: &str = "holder";

thread_local! {
    /// What a held row "does": nothing, and the mark such a row is known by (`is_holder`).
    static HOLDER_RUN: Run = Rc::new(|_: &mut Window, _: &mut App| {});
}

/// A row of the last menu of this kind, standing in until this menu's own come (Stephen's patch). It looks as the real row will
/// (not greyed: the rows lit up a moment after the menu opened); a click on it is kept and runs the real command when it is here.
fn holder((label, icon, sub): &HeldRow) -> Item {
    if *sub {
        Item::Sub { label: label.clone(), icon: icon.clone(), items: Sub::Pending { key: HOLDER_KEY, fallback: None }, click: None }
    } else {
        Item::Action { label: label.clone(), icon: icon.clone(), hint: None, enabled: true, checked: false, run: HOLDER_RUN.with(|r| r.clone()) }
    }
}

fn is_holder(item: &Item) -> bool {
    match item {
        Item::Action { run, .. } => HOLDER_RUN.with(|r| Rc::ptr_eq(r, run)),
        Item::Sub { items: Sub::Pending { key, .. }, .. } => *key == HOLDER_KEY,
        _ => false,
    }
}

/// The rows to show under "App extensions" until its own come, for a menu of `kind` (`None` the first time).
pub(crate) fn submenu_placeholders(kind: &str) -> Option<Rc<Vec<Item>>> {
    SUB_CACHE.with(|c| {
        c.borrow().get(kind).filter(|rows| !rows.is_empty()).map(|rows| Rc::new(rows.iter().map(holder).collect()))
    })
}

/// The rows to stand where the pinned extensions will be, for a menu of `kind` (empty the first time).
pub(crate) fn pinned_placeholders(kind: &str) -> Vec<Item> {
    PIN_CACHE.with(|c| {
        c.borrow().get(kind).map(|rows| rows.iter().map(holder).collect()).unwrap_or_default()
    })
}

thread_local! {
    /// The packaged apps' rows by their names: the app (package family) each belongs to (Stephen's patch).
    static EXT_FAMILY: RefCell<std::collections::HashMap<String, String>> = RefCell::new(Default::default());
}

pub(crate) fn note_ext_family(title: &str, family: &str) {
    if !family.is_empty() {
        EXT_FAMILY.with(|m| m.borrow_mut().insert(title.to_string(), family.to_string()));
    }
}

fn ext_family(title: &str) -> Option<String> {
    EXT_FAMILY.with(|m| m.borrow().get(title).cloned())
}

/// Where an extension's picture is kept for the settings' list (Stephen's patch): one PNG for each name, in the config folder.
pub(crate) fn ext_icon_path(name: &str) -> Option<std::path::PathBuf> {
    // (FNV-1a of the name: a file name that any extension name makes)
    let mut h: u64 = 0xcbf29ce484222325;
    for b in name.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    crate::settings::app_dir().map(|d| d.join("ext-icons").join(format!("{h:016x}.png")))
}

fn save_ext_icon(name: &str, img: &Arc<RenderImage>) {
    let Some(path) = ext_icon_path(name) else { return };
    if path.exists() {
        return;
    }
    let size = img.size(0);
    let (w, h) = (size.width.0 as u32, size.height.0 as u32);
    let Some(bytes) = img.as_bytes(0) else { return };
    // (the picture is BGRA: PNG wants RGBA)
    let mut rgba = bytes.to_vec();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let Some(buf) = image::RgbaImage::from_raw(w, h, rgba) else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = buf.save(&path) {
        log::warn!("extension icon not saved: {e}");
    }
}

fn placeholder(text: &str) -> Item {
    Item::Action { label: text.to_string().into(), icon: MenuIcon::None, hint: None, enabled: false, checked: false, run: Rc::new(|_, _| {}) }
}

fn row_content(
    label: SharedString,
    icon: MenuIcon,
    hint: Option<SharedString>,
    sub: bool,
    enabled: bool,
    tick: liquid::TickSlot,
    p: &Palette,
    explorer_context: bool,
    original_icons: bool,
) -> AnyElement {
    let icon_el: AnyElement = match icon {
        MenuIcon::None => div().into_any_element(),
        MenuIcon::Lucide(l) => {
            // (Stephen's patch: Explorer's two-tone pictures where there is one)
            let two = (!original_icons && explorer_context && !crate::settings::own_glyphs())
                .then(|| crate::twotone::element(l, px(16.), if enabled { p.text } else { p.text_tertiary }, p.dark, enabled))
                .flatten();
            match two {
                Some(el) => el,
                None => {
                    let tint = (!original_icons && explorer_context).then(|| explorer_icon_color(l, p.dark)).flatten();
                    lucide_menu_icon(l, explorer_context, original_icons, tint)
                }
            }
        }
        MenuIcon::Tinted(l, c) => lucide_menu_icon(l, explorer_context, original_icons, Some(c)),
        MenuIcon::Image(img) => div()
            .when(!enabled, |d| d.opacity(0.45))
            .child(gpui_kit::img(img).size(px(16.)))
            .into_any_element(),
        MenuIcon::Dot(c) => div().size(px(10.)).rounded_full().bg(c).into_any_element(),
    };
    h_flex()
        .h_full()
        .px_3()
        .gap_3()
        .items_center()
        .text_sm()
        .text_color(if enabled { p.text } else { p.text_tertiary })
        .children(liquid::tick_cell(tick, if enabled { p.text } else { p.text_tertiary }))
        .child(div().w(px(16.)).flex_shrink_0().flex().items_center().justify_center().child(icon_el))
        .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(label))
        .children(hint.map(|h| div().flex_shrink_0().text_xs().text_color(p.text_secondary).child(h)))
        .when(sub, |d| d.child(Icon::new(L::ChevronRight).size(px(12.)).text_color(p.text_secondary)))
        .into_any_element()
}

fn lucide_menu_icon(icon: L, explorer_context: bool, original_icons: bool, tint: Option<Hsla>) -> AnyElement {
    #[cfg(target_os = "windows")]
    if explorer_context && !original_icons {
        if let Some(glyph) = crate::icons::windows_theme_icon_glyph(icon) {
            return crate::icons::windows_theme_glyph(glyph, px(16.));
        }
    }

    if original_icons {
        return Icon::new(icon).size(px(16.)).into_any_element();
    }

    let icon = Icon::new(icon).size(px(16.));
    match tint {
        Some(color) => icon.text_color(color).into_any_element(),
        None => icon.into_any_element(),
    }
}

impl MenuView {
    /// Rects of every visible level inside `area`, for a menu opened at `anchor` (same space:
    /// window-local for the in-window menu, screen for popups). Fixed width + known row heights
    /// mean positions are computed, not measured, so cascading submenus flip left / move up
    /// before the first frame.
    fn layout(&self, area: Bounds<Pixels>, anchor: Point<Pixels>) -> Vec<Bounds<Pixels>> {
        self.layout_ex(area, anchor).into_iter().map(|(b, _)| b).collect()
    }

    /// [`Self::layout`], and with each level the height it will have when its rows have all been revealed (Stephen's patch: its
    /// content is laid out for that height, and its place on the screen is chosen for it, so that it does not move on the way).
    fn layout_ex(&self, area: Bounds<Pixels>, anchor: Point<Pixels>) -> Vec<(Bounds<Pixels>, f32)> {
        let levels = self.levels();
        let m = liquid::metrics(self.liquid);
        let (ax, ay) = (f32::from(area.origin.x), f32::from(area.origin.y));
        let (right, bottom) = (ax + f32::from(area.size.width), ay + f32::from(area.size.height));
        let max_h = (bottom - ay - 2. * EDGE).max(m.row_h);
        let mut out: Vec<(Bounds<Pixels>, f32)> = Vec::new();
        for (lv, items) in levels.iter().enumerate() {
            let quick = lv == 0 && !self.quick.is_empty();
            let full = level_height(items, false, &m) + if quick { self.quick_h() } else { 0. };
            // (rows that have just come are still being revealed: the level is that much lower for now)
            let h_full = full.min(max_h);
            let h = (full - self.hidden_h(lv, items, &m)).min(max_h).max(1.);
            let (x, y) = match out.last() {
                None => {
                    let (px_, py_) = (f32::from(anchor.x), f32::from(anchor.y));
                    let mut x = if px_ + W > right - EDGE { px_ - W } else { px_ };
                    x = x.clamp(ax + EDGE, (right - EDGE - W).max(ax + EDGE));
                    // (above the pointer it grows upwards: its bottom stays where the pointer is)
                    let above = py_ + h_full > bottom - EDGE;
                    let mut y = if above { py_ - h } else { py_ };
                    if (if above { py_ - h_full } else { py_ }) < ay + EDGE {
                        y = (bottom - EDGE - h_full).max(ay + EDGE);
                    }
                    // (the buttons go to the end that is nearer the pointer: the bottom when the menu is mostly above it)
                    self.quick_low.set(quick && quick_goes_low(py_, y, h));
                    (x, y)
                }
                Some((prev, _)) => {
                    let (px0, py0) = (f32::from(prev.origin.x), f32::from(prev.origin.y));
                    let parent = &levels[lv - 1];
                    let ix = self.open[lv - 1];
                    // (buttons at the bottom do not push the rows down)
                    let parent_quick = lv == 1 && !self.quick.is_empty() && !self.quick_low.get();
                    // (a parent that scrolls: where the row is now; the offset is 0 or below)
                    let scrolled = f32::from(self.scroll_of(lv - 1).offset().y);
                    let row_y = py0 + m.pad_y + if parent_quick { self.quick_h() } else { 0. } + parent[..ix].iter().map(|i| i.height(&m)).sum::<f32>() + scrolled;
                    let mut x = px0 + W - 2.;
                    if x + W > right - EDGE {
                        x = px0 - W + 2.;
                    }
                    x = x.max(ax + EDGE);
                    let mut y = row_y - m.pad_y;
                    if y + h_full > bottom - EDGE {
                        y = (bottom - EDGE - h_full).max(ay + EDGE);
                    }
                    // (its row scrolled up past the screen's top: the submenu stays on the screen; above it, its window was given
                    // a place on no display and came up as large as the screen, issue 205)
                    y = y.max(ay + EDGE);
                    (x, y)
                }
            };
            out.push((Bounds::new(point(px(x), px(y)), size(px(W), px(h))), h_full));
        }
        out
    }

    /// The scroll of level `lv`'s list (made on first use).
    fn scroll_of(&self, lv: usize) -> ScrollHandle {
        let mut v = self.scrolls.borrow_mut();
        while v.len() <= lv {
            v.push(ScrollHandle::new());
        }
        v[lv].clone()
    }

    /// Content of one level (quick row + rows), scrolling when taller than `max_h`.
    fn render_level(&self, lv: usize, items: &Rc<Vec<Item>>, p: &Palette, max_h: Option<f32>, cx: &mut Context<Self>) -> AnyElement {
        let m = liquid::metrics(self.liquid);
        let quick = lv == 0 && !self.quick.is_empty();
        let full = level_height(items, false, &m) + if quick { self.quick_h() } else { 0. };
        let scroll = max_h.is_some_and(|mh| full > mh + 0.5);
        let list_max = max_h.unwrap_or(full) - 2. * m.pad_y - if quick { self.quick_h() } else { 0. };
        let handle = self.scroll_of(lv);
        let mut list =
            v_flex().id(("menu-list", lv)).relative().when(scroll, |d| d.max_h(px(list_max)).overflow_y_scroll().track_scroll(&handle));
        // the leading tick column: only in the liquid look, only when some row of this level is ticked
        let column = liquid::has_tick_column(self.liquid, items.iter().any(|i| matches!(i, Item::Action { checked: true, .. })));
        if self.liquid {
            // one capsule behind the rows (the list's first child), gliding from row to row
            if let Some(top) = self.capsule_top(lv, items, &m) {
                list = list.child(liquid::highlight_capsule(top, &m, p.dark));
            }
        }
        let mut rows: Vec<AnyElement> = Vec::with_capacity(items.len());
        for (ix, item) in items.iter().enumerate() {
            rows.push(self.render_row(lv, ix, item, column, p, cx));
        }
        // (Stephen's patch) rows that have just come: their place opens from the height of what was there to their own, in step with
        // the level's window, and the rows that are new fade in. Rows that went: their place closes.
        if let Some((rv, t)) = self.reveal_of(lv, items) {
            let came_h: f32 = items[rv.at..rv.at + rv.came].iter().map(|i| i.height(&m)).sum();
            let box_h = (rv.gone_h + (came_h - rv.gone_h) * t).max(0.);
            let tail = rows.split_off(rv.at + rv.came);
            let block: Vec<AnyElement> = rows
                .split_off(rv.at)
                .into_iter()
                .zip(rv.fresh.iter())
                .map(|(row, fresh)| if *fresh { v_flex().w_full().flex_shrink_0().opacity(t).child(row).into_any_element() } else { row })
                .collect();
            rows.push(div().w_full().h(px(box_h)).flex_shrink_0().overflow_hidden().child(v_flex().w_full().children(block)).into_any_element());
            rows.extend(tail);
        }
        list = list.children(rows);
        // a level taller than the screen scrolls, and shows that it does (issue 175: "the context menu often gets cut off")
        let body: AnyElement = if scroll {
            div()
                .relative()
                .child(list)
                .child(Scrollbar::vertical(&handle).id(("menu-scrollbar", lv)).mode(ScrollbarMode::Always))
                .into_any_element()
        } else {
            list.into_any_element()
        };
        v_flex()
            .w_full()
            .px(px(m.pad_x))
            // (the quick row has the padding of its own end)
            .pt(px(if quick && !self.quick_low.get() { 0. } else { m.pad_y }))
            .pb(px(if quick && self.quick_low.get() { 0. } else { m.pad_y }))
            .when(quick && !self.quick_low.get(), |d| d.child(self.render_quick(p, cx)))
            .child(body)
            .when(quick && self.quick_low.get(), |d| d.child(self.render_quick(p, cx)))
            .into_any_element()
    }
}

impl Render for MenuView {
    /// The in-window fallback (popup mode renders through `LevelView`s instead).
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let vp = window.viewport_size();
        let area = Bounds::new(point(px(0.), px(0.)), vp);
        let levels = self.levels();
        let rects = self.layout_ex(area, self.pos);
        let mut panels: Vec<AnyElement> = Vec::new();
        for (lv, (items, (r, full))) in levels.iter().zip(&rects).enumerate() {
            let (x, y) = (f32::from(r.origin.x), f32::from(r.origin.y));
            let content = self.render_level(lv, items, &p, Some(*full), cx);
            panels.push(
                div()
                    .id(("menu", lv))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(W))
                    .rounded(theme::RADIUS)
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .shadow_lg()
                    .text_color(p.text)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .child(content)
                    // Fluent flyout entrance: a short fade with a few pixels of drop
                    .with_animation(("menu-in", lv), crate::motion::enter(crate::motion::FAST), {
                        let way = if self.quick_low.get() { 1. } else { -1. };
                        move |el, t| el.opacity(t).top(px(y + way * crate::motion::DROP * (1. - t)))
                    })
                    .into_any_element(),
            );
        }

        // a highlight capsule still on its way: draw again next frame (and only then)
        if self.any_glide_busy() || self.reveal_busy() {
            window.request_animation_frame();
        }
        div()
            .id("menu-layer")
            .absolute()
            .inset_0()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|m, ev: &KeyDownEvent, window, cx| m.on_key(ev, window, cx)))
            // click-away
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, window, cx| close(window, cx)))
            // right-click elsewhere: the click also reaches the list below, which may open a
            // new menu (in either order) — only close if this menu is still the open one
            .on_mouse_down(MouseButton::Right, cx.listener(|_, _, window, cx| {
                let me = cx.entity_id();
                if host(cx).is_some_and(|h| h.view.entity_id() == me) {
                    close(window, cx)
                }
            }))
            .on_scroll(cx.listener(|_, _, window, cx| close(window, cx)))
            .children(panels)
    }
}

#[cfg(test)]
mod tests {
    use super::{Capsule, Item, MenuIcon, block_change, capsule_target, holder, is_holder, level_height, without_stray_separators};

    /// Rows that come into an open menu are one block: where it is, how high what it replaces was, and which rows are new.
    #[test]
    fn rows_that_come_are_one_block_and_only_the_new_ones_fade() {
        let m = crate::liquid::metrics(false);
        let a = |s: &str| Item::action(s.to_string(), MenuIcon::None, |_, _| {});
        let was = vec![a("Open"), a("Copy"), Item::Separator, a("App extensions"), a("Show more options")];
        // two pinned rows and their line come before "App extensions"
        let now = vec![a("Open"), a("Copy"), Item::Separator, a("Edit with X"), a("Scan"), Item::Separator, a("App extensions"), a("Show more options")];
        let (at, came, gone_h, fresh) = block_change(&was, &now, &m).unwrap();
        assert_eq!((at, came, gone_h), (3, 3, 0.));
        assert_eq!(fresh, vec![true, true, true]);
        // the same rows, with their commands: nothing to reveal
        assert!(block_change(&now, &now.clone(), &m).is_none());
        // a row went: its place closes
        let (at, came, gone_h, _) = block_change(&now, &was, &m).unwrap();
        assert_eq!((at, came), (3, 0));
        assert_eq!(gone_h, 2. * m.row_h + m.sep_h);
        // one row replaced by three, one of which was there
        let (at, came, gone_h, fresh) = block_change(&[a("Open"), a("Loading"), a("End")], &[a("Open"), a("New"), a("Loading"), a("More"), a("End")], &m).unwrap();
        assert_eq!((at, came, gone_h), (1, 3, m.row_h));
        assert_eq!(fresh, vec![true, false, true]);
    }

    /// A row of the last menu of this kind is known as one, looks enabled, and a real row is not taken for it.
    #[test]
    fn a_held_row_is_known_and_looks_like_the_real_one() {
        let row = holder(&("Scan".into(), MenuIcon::None, false));
        assert!(is_holder(&row));
        assert!(matches!(row, Item::Action { enabled: true, .. }));
        assert!(is_holder(&holder(&("Send".into(), MenuIcon::None, true))));
        assert!(!is_holder(&Item::action("Scan", MenuIcon::None, |_, _| {})));
        assert!(!is_holder(&Item::sub("Send", MenuIcon::None, Vec::new())));
    }

    /// Issue 368: when an empty "Show more options" row goes, the separators around it do not pile up.
    #[test]
    fn a_removed_row_leaves_no_stray_separators() {
        let a = || Item::action("a", MenuIcon::None, |_, _| {});
        let kinds = |v: &[Item]| v.iter().map(|i| if matches!(i, Item::Separator) { '-' } else { 'a' }).collect::<String>();
        assert_eq!(kinds(&without_stray_separators(vec![a(), Item::Separator, Item::Separator, a()])), "a-a");
        assert_eq!(kinds(&without_stray_separators(vec![a(), Item::Separator])), "a");
        assert_eq!(kinds(&without_stray_separators(vec![Item::Separator, a(), Item::Separator, a()])), "a-a");
    }
    use crate::liquid::metrics;

    fn rows(n: usize, seps: usize) -> Vec<Item> {
        let mut v: Vec<Item> = (0..n).map(|i| Item::action(format!("row {i}"), MenuIcon::None, |_, _| {})).collect();
        v.extend((0..seps).map(|_| Item::Separator));
        v
    }

    #[test]
    fn the_classic_menu_keeps_its_measures() {
        let m = metrics(false);
        // 4 px above and below, 32 px rows, 9 px separators: what the menu always was
        assert_eq!(level_height(&rows(5, 2), false, &m), 8.0 + 5.0 * 32.0 + 2.0 * 9.0);
        // the quick row of icon buttons sits on top
        assert_eq!(level_height(&rows(1, 0), true, &m), 8.0 + 45.0 + 32.0);
    }

    #[test]
    fn the_capsule_follows_the_pointer_and_keeps_its_place_over_a_disabled_row() {
        let items = vec![
            Item::action("a", MenuIcon::None, |_, _| {}),
            Item::action("b (disabled)", MenuIcon::None, |_, _| {}).enabled(false),
            Item::Separator,
            Item::action("c", MenuIcon::None, |_, _| {}),
            Item::sub("d", MenuIcon::None, vec![]),
        ];
        // a chosen row, a sub
        assert_eq!(capsule_target(Some((0, 0)), &[], 0, &items), Capsule::Row(0));
        assert_eq!(capsule_target(Some((0, 4)), &[], 0, &items), Capsule::Row(4));
        // on a disabled row (or a separator) there is no capsule but it is not forgotten: a -> b -> c glides from a to c
        assert_eq!(capsule_target(Some((0, 1)), &[], 0, &items), Capsule::Hidden);
        assert_eq!(capsule_target(Some((0, 2)), &[], 0, &items), Capsule::Hidden);
        // nothing highlighted in this level (the highlight is in another one): it is gone
        assert_eq!(capsule_target(None, &[], 0, &items), Capsule::Gone);
        assert_eq!(capsule_target(Some((1, 0)), &[], 0, &items), Capsule::Gone);
        // a row beyond the level (the items changed under the highlight) is not a row
        assert_eq!(capsule_target(Some((0, 9)), &[], 0, &items), Capsule::Gone);
        // the row whose submenu is open keeps the capsule while the pointer is in the submenu, and over a disabled row of this level
        assert_eq!(capsule_target(Some((1, 0)), &[4], 0, &items), Capsule::Row(4));
        assert_eq!(capsule_target(Some((0, 1)), &[4], 0, &items), Capsule::Row(4));
        // ... but a chosen row under the pointer wins
        assert_eq!(capsule_target(Some((0, 0)), &[4], 0, &items), Capsule::Row(0));
    }

    #[test]
    fn the_liquid_menu_has_34_px_rows_and_6_px_above_and_below() {
        let m = metrics(true);
        assert_eq!(level_height(&rows(5, 2), false, &m), 12.0 + 5.0 * 34.0 + 2.0 * 9.0);
        assert_eq!(Item::Separator.height(&m), 9.0);
        assert_eq!(rows(1, 0)[0].height(&m), 34.0);
    }
}

#[cfg(test)]
mod quick_low_tests {
    use super::quick_goes_low;

    #[test]
    fn the_quick_buttons_stand_at_the_end_nearer_the_pointer() {
        assert!(!quick_goes_low(100., 100., 600.), "opened downwards: at the top");
        assert!(quick_goes_low(900., 300., 600.), "opened upwards: at the bottom");
        // too tall for either side, moved up to fit: the half the pointer is in
        assert!(quick_goes_low(700., 200., 600.));
        assert!(!quick_goes_low(300., 200., 600.));
    }
}
