//! Small top-level window helpers that GPUI does not expose.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    WS_EX_TOPMOST,
};

/// Keeps the window above all non-topmost windows ("compact overlay" / always on top).
pub fn set_topmost(hwnd: isize, on: bool) -> windows::core::Result<()> {
    let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
    unsafe { SetWindowPos(HWND(hwnd as *mut _), Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }
}

pub fn is_topmost(hwnd: isize) -> bool {
    let ex = unsafe { GetWindowLongPtrW(HWND(hwnd as *mut _), GWL_EXSTYLE) };
    ex as u32 & WS_EX_TOPMOST.0 != 0
}

/// Whether the foreground window belongs to this process.
pub fn app_in_front() -> bool {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        pid == GetCurrentProcessId()
    }
}

/// Window rectangle in physical pixels `[left, top, right, bottom]`, and whether it is maximized.
pub fn rect(hwnd: isize) -> Option<([i32; 4], bool)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsZoomed};
    let h = HWND(hwnd as *mut _);
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r).ok()? };
    Some(([r.left, r.top, r.right, r.bottom], unsafe { IsZoomed(h).as_bool() }))
}

/// Restores (un-maximizes) and moves/resizes the window, physical pixels.
pub fn place(hwnd: isize, r: [i32; 4]) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_RESTORE, SWP_NOZORDER, ShowWindow};
    let h = HWND(hwnd as *mut _);
    unsafe {
        let _ = ShowWindow(h, SW_RESTORE);
        let _ = SetWindowPos(h, None, r[0], r[1], r[2] - r[0], r[3] - r[1], SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Stephen's patch: how much taller the window is than what it draws in (physical pixels). A popup made without a title bar
/// still has Windows' frame below it; a window resized to its content's height alone lost that much of the content's bottom.
pub fn frame_height(hwnd: isize) -> i32 {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect};
    let h = HWND(hwnd as *mut _);
    let (mut outer, mut inner) = (RECT::default(), RECT::default());
    if unsafe { GetWindowRect(h, &mut outer) }.is_err() || unsafe { GetClientRect(h, &mut inner) }.is_err() {
        return 0;
    }
    ((outer.bottom - outer.top) - (inner.bottom - inner.top)).max(0)
}

/// Moves/resizes the window (physical pixels) without restoring, activating or reordering it: a popup that grows to its content
/// while another program keeps the keyboard.
pub fn place_quietly(hwnd: isize, r: [i32; 4]) {
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOOWNERZORDER, SWP_NOZORDER};
    let h = HWND(hwnd as *mut _);
    unsafe {
        let _ = SetWindowPos(h, None, r[0], r[1], r[2] - r[0], r[3] - r[1], SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE);
    }
}

/// Whether the window under the mouse belongs to another top-level window than `own` (another program, or another window of ours).
/// Both sides are compared by their top-level window, so a window that is a child of Explorer's desktop counts as itself.
pub fn other_window_at_cursor(own: isize) -> bool {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetCursorPos, WindowFromPoint};
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return false;
    }
    let under = unsafe { WindowFromPoint(pt) };
    if under.0.is_null() {
        return false;
    }
    let root = unsafe { GetAncestor(under, GA_ROOT) };
    let own_root = unsafe { GetAncestor(HWND(own as *mut _), GA_ROOT) };
    !root.0.is_null() && root != own_root && root.0 as isize != own
}

pub fn is_minimized(hwnd: isize) -> bool {
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(HWND(hwnd as *mut _)).as_bool() }
}

pub fn maximize(hwnd: isize) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_MAXIMIZE, ShowWindow};
    unsafe {
        let _ = ShowWindow(HWND(hwnd as *mut _), SW_MAXIMIZE);
    }
}

/// Overrides the minimum window size (logical pixels) at runtime, `None` = back to the
/// size given at creation. Read by our GPUI fork on WM_GETMINMAXINFO.
pub fn set_min_size(hwnd: isize, size: Option<(u16, u16)>) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::UI::WindowsAndMessaging::{RemovePropW, SetPropW};
    let h = HWND(hwnd as *mut _);
    let name = windows::core::w!("rustyfiles.MinSize");
    unsafe {
        match size {
            Some((w, hh)) => {
                let v = ((w as usize) << 16) | hh as usize;
                let _ = SetPropW(h, name, Some(HANDLE(v as *mut _)));
            }
            None => {
                let _ = RemovePropW(h, name);
            }
        }
    }
}

/// Dark or light window frame / system backdrop (Mica follows it), independent of the system
/// setting — so the app's own Light / Dark choice also tints Mica.
/// The process's AppUserModelID: windows group under, and pins match, the shortcuts carrying
/// the same id (not the exe path, which changes folder on every update).
pub fn set_app_id(id: &str) {
    let w = crate::wide::wide(id);
    if let Err(e) = unsafe { windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(windows::core::PCWSTR(w.as_ptr())) } {
        log::warn!("app id: {e}");
    }
}

pub fn set_dark_mode(hwnd: isize, dark: bool) {
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let v: i32 = dark as i32;
    unsafe {
        let _ = DwmSetWindowAttribute(HWND(hwnd as *mut _), DWMWA_USE_IMMERSIVE_DARK_MODE, &v as *const _ as _, std::mem::size_of::<i32>() as u32);
    }
}

/// Gives a window the system's own corners back (`DWMWCP_DEFAULT`: what Windows rounds every window to). The Acrylic material asks
/// for small corners on the way (right for a popup); a main window with Acrylic got them too and looked squarer than the other
/// windows (issue 385). Ignored before Windows 11.
pub fn set_system_corners(hwnd: isize) {
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DwmSetWindowAttribute};
    let v = DWMWCP_DEFAULT;
    unsafe {
        let _ = DwmSetWindowAttribute(HWND(hwnd as *mut _), DWMWA_WINDOW_CORNER_PREFERENCE, &v as *const _ as _, std::mem::size_of_val(&v) as u32);
    }
}

/// Asks the system for small round corners (4 px at 100 %) on a window: what the Acrylic popups get from their material, for a popup
/// whose background is the glass engine's instead. The glass takes its own corners from what the system reports, so this is also what
/// the glass is cut to. Ignored before Windows 11.
pub fn set_small_corners(hwnd: isize) {
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL, DwmSetWindowAttribute};
    let v = DWMWCP_ROUNDSMALL;
    unsafe {
        let _ = DwmSetWindowAttribute(HWND(hwnd as *mut _), DWMWA_WINDOW_CORNER_PREFERENCE, &v as *const _ as _, std::mem::size_of_val(&v) as u32);
    }
}

/// Asks the system for its ordinary round corners (8 px at 100 %): for the large panels, which are not menus.
pub fn set_round_corners(hwnd: isize) {
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
    let v = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(HWND(hwnd as *mut _), DWMWA_WINDOW_CORNER_PREFERENCE, &v as *const _ as _, std::mem::size_of_val(&v) as u32);
    }
}

/// Where another program's window is, for putting its dialog over it.
pub struct OwnerPlace {
    /// The monitor it is on (its handle).
    pub monitor: isize,
    /// That monitor's scale (1.0 at 96 DPI).
    pub scale: f32,
    /// That monitor's whole size and its work area, device pixels: `[x, y, width, height]`.
    pub screen: [i32; 4],
    pub work: [i32; 4],
    /// The window as it is seen (without its invisible resize borders); `None` when there is no window to go by.
    pub window: Option<[i32; 4]>,
}

/// The place of `owner`'s top window. With no window to go by (none given, a hidden or tiny helper window, a minimized one) the
/// window in front stands in for it when `owner` is none, else the monitor under the pointer.
pub fn owner_place(owner: isize) -> Option<OwnerPlace> {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetCursorPos, GetForegroundWindow, GetWindowRect, IsIconic, IsWindowVisible};
    let seen = |h: HWND| -> Option<RECT> {
        unsafe {
            if h.is_invalid() || !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                return None;
            }
            let mut r = RECT::default();
            if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
                GetWindowRect(h, &mut r).ok()?;
            }
            (r.right - r.left >= 200 && r.bottom - r.top >= 120).then_some(r)
        }
    };
    unsafe {
        let asked = if owner != 0 { HWND(owner as *mut _) } else { GetForegroundWindow() };
        let root = if asked.is_invalid() { asked } else { GetAncestor(asked, GA_ROOT) };
        let found = seen(root).map(|r| (root, r));
        let monitor = match found {
            Some((h, _)) => MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST),
            None => {
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST)
            }
        };
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let xywh = |r: RECT| [r.left, r.top, r.right - r.left, r.bottom - r.top];
        Some(OwnerPlace {
            monitor: monitor.0 as isize,
            scale: dx.max(1) as f32 / 96.0,
            screen: xywh(info.rcMonitor),
            work: xywh(info.rcWork),
            window: found.map(|(_, r)| xywh(r)),
        })
    }
}

/// The program of the window `hwnd` (of any process).
pub fn exe_of_window(hwnd: isize) -> Option<std::path::PathBuf> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
    (pid != 0).then(|| crate::switcher::source::exe_of(pid)).flatten()
}

/// Whether the left button went down just now (since the last call, `was_down` keeps that) on the window `owner` is part of, while
/// not on `dialog`: the user clicked the app that a dialog holds shut. The caller then looks whether the click took the front.
pub fn click_on_blocked_app(dialog: isize, owner: isize, was_down: &mut bool) -> bool {
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetCursorPos, GetWindowRect};
    let down = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000 != 0;
    let pressed = down && !*was_down;
    *was_down = down;
    if !pressed {
        return false;
    }
    let inside = |h: HWND, p: POINT| {
        let mut r = RECT::default();
        unsafe { GetWindowRect(h, &mut r) }.is_ok() && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
    };
    let mut p = POINT::default();
    if unsafe { GetCursorPos(&mut p) }.is_err() || inside(HWND(dialog as *mut _), p) {
        return false;
    }
    let root = unsafe { GetAncestor(HWND(owner as *mut _), GA_ROOT) };
    !root.is_invalid() && inside(root, p)
}

/// Colours the thin border Windows 11 draws round a window (the one a dialog's edge is, and its round corners follow).
pub fn set_border_color(hwnd: isize, r: u8, g: u8, b: u8) {
    use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DwmSetWindowAttribute};
    let colorref: u32 = u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16;
    unsafe {
        let _ = DwmSetWindowAttribute(HWND(hwnd as *mut _), DWMWA_BORDER_COLOR, &colorref as *const _ as _, std::mem::size_of::<u32>() as u32);
    }
}

/// Makes `owner` (a window of another process, possibly) the owner of `hwnd`: it stays above
/// it and minimizes with it, like the owner's own dialog.
pub fn set_owner(hwnd: isize, owner: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GWLP_HWNDPARENT, SetWindowLongPtrW};
    unsafe {
        SetWindowLongPtrW(HWND(hwnd as *mut _), GWLP_HWNDPARENT, owner);
    }
}

/// Puts `hwnd` above the window that owns it, without activating anything.
///
/// An owner set after the window exists (`set_owner`) does not move it: our picker could be the
/// window in front and still lie under the app that asked for it (seen with WhatsApp: you click
/// the disabled app, it beeps, and only then does the picker come up). Raised to the top this way
/// (no SWP_NOOWNERZORDER), Windows places the owner right under it. Moving the owner waits for
/// the owner's thread: call it on a thread of its own, so a hung app can't hold ours.
pub fn raise_above_owner(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos};
    unsafe {
        let _ = SetWindowPos(HWND(hwnd as *mut _), Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

/// Makes a window usable again (EnableWindow): a dialog disables its owner while it is open.
pub fn enable(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    unsafe {
        let _ = EnableWindow(HWND(hwnd as *mut _), true);
    }
}

/// Gives the foreground back to `owner` (another app's window) while we still hold it: when our
/// window closes, Windows would otherwise activate whatever window comes next.
pub fn hand_foreground(owner: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow};
    unsafe {
        let h = HWND(owner as *mut _);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let _ = SetForegroundWindow(h);
    }
}

/// Stephen's patch: one try to put `hwnd` in front when another process asked for it (a Start menu pin starts a second copy that
/// hands the folder over, and Windows may refuse the new window the front and flash its taskbar button red for some seconds).
/// The plain call; then after an empty mouse movement, which makes this process the last that got input and so one that may take
/// the front; then the switch Alt+Tab uses. Any flash is taken back. The step that put it in front (1 to 3), 0 while it is not.
pub fn front_attempt(hwnd: isize) -> u8 {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput};
    use windows::Win32::UI::WindowsAndMessaging::{BringWindowToTop, GetForegroundWindow, SetForegroundWindow, SwitchToThisWindow};
    let h = HWND(hwnd as *mut _);
    let step = unsafe {
        let mut step = 1;
        if GetForegroundWindow() != h {
            let _ = SetForegroundWindow(h);
        }
        if GetForegroundWindow() != h {
            step = 2;
            let nudge = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: MOUSEEVENTF_MOVE, ..Default::default() } } };
            SendInput(&[nudge], std::mem::size_of::<INPUT>() as i32);
            let _ = BringWindowToTop(h);
            let _ = SetForegroundWindow(h);
        }
        if GetForegroundWindow() != h {
            step = 3;
            SwitchToThisWindow(h, true);
        }
        if GetForegroundWindow() == h { step } else { 0 }
    };
    stop_flash(hwnd);
    step
}

/// Stephen's patch: whether the window in front is Windows' Start menu or its search. They keep the front while the program they
/// started has shown no window, and no other program may take it meanwhile: a folder pinned in Start starts a second copy of us,
/// which shows none and hands the folder to the running one.
pub fn start_menu_in_front() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    pid != 0
        && crate::tasklist::process_exe_path(pid)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
            .is_some_and(|n| matches!(n.as_str(), "startmenuexperiencehost.exe" | "searchhost.exe" | "searchapp.exe"))
}

/// Stephen's patch: called by a second launch once the running program has shown the window it asked for. Windows gives the front
/// to the first window of a program the user has just started, and to nobody else while the Start menu is open: so this launch
/// shows a window of its own (one see-through pixel, no taskbar button), which gets the front, and from there hands the front to
/// the running program's new window, which the one in front may do. No click, no key. True when that window is in front after.
pub fn pass_front_to_running_window() -> bool {
    use windows::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, CreateWindowExW, DestroyWindow, DispatchMessageW, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect,
        GetWindowThreadProcessId, IsWindowVisible, LWA_ALPHA, MSG, PM_REMOVE, PeekMessageW, SW_SHOWNORMAL, SetForegroundWindow, SetLayeredWindowAttributes, ShowWindow, WS_EX_LAYERED,
        WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::{BOOL, w};
    // the running program's window highest in the pile: the one it has just shown
    struct Search {
        me: u32,
        found: Option<(HWND, u32)>,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let s = unsafe { &mut *(l.0 as *mut Search) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        let mut r = RECT::default();
        let plain = unsafe {
            pid != 0
                && pid != s.me
                && IsWindowVisible(h).as_bool()
                && GetWindow(h, GW_OWNER).map_or(true, |o| o.is_invalid())
                && GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 == 0
                && GetWindowRect(h, &mut r).is_ok()
                && r.right - r.left >= 300
                && r.bottom - r.top >= 200
        };
        let ours = plain
            && crate::tasklist::process_exe_path(pid)
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .is_some_and(|n| crate::APP_EXE_NAMES.iter().any(|a| n.eq_ignore_ascii_case(a)));
        if ours {
            s.found = Some((h, pid));
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search { me: std::process::id(), found: None };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut search as *mut Search as isize));
        let Some((target, pid)) = search.found else { return false };
        if GetForegroundWindow() == target {
            return true;
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(target, &mut r);
        let Ok(own) = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED, w!("STATIC"), w!(""), WS_POPUP, r.left + 40, r.top + 40, 1, 1, None, None, None, None) else { return false };
        let _ = SetLayeredWindowAttributes(own, windows::Win32::Foundation::COLORREF(0), 0, LWA_ALPHA);
        let pump = || {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        };
        let _ = ShowWindow(own, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(own);
        let mut got = false;
        for _ in 0..20 {
            pump();
            if GetForegroundWindow() == own {
                got = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = AllowSetForegroundWindow(pid);
        let mut front = false;
        for _ in 0..20 {
            let _ = SetForegroundWindow(target);
            pump();
            if GetForegroundWindow() == target {
                front = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = DestroyWindow(own);
        crate::handover::trace(&format!("second: own window in front {got}, the running program's window in front {front}"));
        front
    }
}

/// Closes the Start menu with an Escape, which goes to it as the window in front; nothing when it is not in front.
pub fn close_start_menu() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_ESCAPE};
    if !start_menu_in_front() {
        return;
    }
    let key = |flags| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_ESCAPE, dwFlags: flags, ..Default::default() } } };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Whether what is seen at `p` belongs to this program, as UI Automation has it. `WindowFromPoint` alone is not enough: Windows'
/// Start menu lies in a band of its own, and a point it covers can still answer with the window beneath, so a click meant for our
/// title bar pressed one of Start's tiles and opened some program. False when it cannot be told, or not in time. Not for the UI
/// thread: our own window is asked too.
fn ours_at(p: windows::Win32::Foundation::POINT) -> bool {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let ours = (|| -> windows::core::Result<bool> {
            let ui: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            Ok(ui.ElementFromPoint(p)?.CurrentProcessId()? as u32 == std::process::id())
        })();
        CoUninitialize();
        let _ = tx.send(ours.unwrap_or(false));
    });
    rx.recv_timeout(std::time::Duration::from_millis(700)).unwrap_or(false)
}

/// A click on an empty stretch of `hwnd`'s title bar, made as the user would: the one way a window comes to the front over
/// Windows' Start menu, which no program may take the front from by asking (asking only flashed the taskbar button). The move
/// there, the press, the release and the move back go to Windows as one piece of input, so the pointer is not seen to leave its
/// place and the user's own movements do not come between. The window is raised for it (kept on top until [`end_click`]) and
/// the `n`th of the usual empty spots that is this window's own is used. Some(whether it was on top before) when the click was
/// made, None when no spot shows (another window lies over them).
pub fn click_title_bar(hwnd: isize, n: usize) -> Option<bool> {
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
        MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GWL_EXSTYLE, GetAncestor, GetCursorPos, GetSystemMetrics, GetWindowLongW, GetWindowRect, HWND_TOPMOST, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_SWAPBUTTON, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, WS_EX_TOPMOST, WindowFromPoint,
    };
    let h = HWND(hwnd as *mut _);
    unsafe {
        let was_on_top = GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let mut r = RECT::default();
        let spots: Vec<POINT> = GetWindowRect(h, &mut r).ok().map_or_else(Vec::new, |()| {
            let s = GetDpiForWindow(h).max(96) as f32 / 96.0;
            let y = r.top + (16.0 * s) as i32;
            let width = r.right - r.left;
            // (a new window has one tab: past it and before the caption buttons the bar is bare)
            [r.left + width * 3 / 5, r.right - (220.0 * s) as i32, r.right - (320.0 * s) as i32, r.left + width / 2]
                .into_iter()
                .map(|x| POINT { x, y })
                .filter(|p| {
                    let under = WindowFromPoint(*p);
                    !under.is_invalid() && GetAncestor(under, GA_ROOT) == h && ours_at(*p)
                })
                .collect()
        });
        let mut back = POINT::default();
        if spots.is_empty() || GetCursorPos(&mut back).is_err() {
            end_click(hwnd, was_on_top);
            return None;
        }
        let p = spots[n % spots.len()];
        // (absolute input is in 65536ths of the whole desktop; rounded up, so that it comes back to the same pixel)
        let (left, top) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let (w, hgt) = (GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as i64, GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as i64);
        let unit = |v: i32, from: i32, size: i64| (((v - from) as i64 * 65536 + size - 1) / size) as i32;
        let mouse = |dx: i32, dy: i32, flags: MOUSE_EVENT_FLAGS| INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, dwFlags: flags, ..Default::default() } } };
        let go = |p: POINT| mouse(unit(p.x, left, w), unit(p.y, top, hgt), MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
        // (with the buttons swapped the main button is the right one)
        let (down, up) = if GetSystemMetrics(SM_SWAPBUTTON) != 0 { (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP) } else { (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP) };
        let all = [go(p), mouse(0, 0, down), mouse(0, 0, up), go(back)];
        if SendInput(&all, std::mem::size_of::<INPUT>() as i32) != all.len() as u32 {
            end_click(hwnd, was_on_top);
            return None;
        }
        Some(was_on_top)
    }
}

/// Once the click has been handled: the window is no longer kept on top (unless it was before).
pub fn end_click(hwnd: isize, was_on_top: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{HWND_NOTOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos};
    if !was_on_top {
        unsafe {
            let _ = SetWindowPos(HWND(hwnd as *mut _), Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

/// Takes back a taskbar button's flash (Windows starts one when it refuses a window the front).
pub fn stop_flash(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{FLASHW_STOP, FLASHWINFO, FlashWindowEx};
    let info = FLASHWINFO { cbSize: std::mem::size_of::<FLASHWINFO>() as u32, hwnd: HWND(hwnd as *mut _), dwFlags: FLASHW_STOP, uCount: 0, dwTimeout: 0 };
    unsafe {
        let _ = FlashWindowEx(&info);
    }
}

/// Brings `hwnd` to the front and gives it the keyboard (the caller was allowed to by the app
/// in front, see AllowSetForegroundWindow).
///
/// When that permission didn't come (Chrome asks from a background helper process, which
/// can't grant it), the window would open behind the app: then our thread shares the input
/// state of the window in front for a moment, which lets the switch through.
pub fn bring_to_front(hwnd: isize) {
    bring_to_front_inner(hwnd, true);
}

/// [`bring_to_front`] without the last resort of tapping the Alt key: that tap goes to whatever window is in front and can light up
/// its menu bar. For a panel the user opened by clicking in our own window the first two ways are enough, and when Windows still
/// refuses the panel is left on top without the keyboard and closes itself like any panel that never got the foreground.
pub fn bring_to_front_quietly(hwnd: isize) {
    bring_to_front_inner(hwnd, false);
}

fn bring_to_front_inner(hwnd: isize, alt_tap: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SW_SHOW, SetForegroundWindow, ShowWindow};
    unsafe {
        let h = HWND(hwnd as *mut _);
        let _ = ShowWindow(h, SW_SHOW);
        if SetForegroundWindow(h).as_bool() && GetForegroundWindow() == h {
            return;
        }
        let front = GetForegroundWindow();
        let theirs = GetWindowThreadProcessId(front, None);
        let mine = GetCurrentThreadId();
        let attached = theirs != 0 && theirs != mine && AttachThreadInput(mine, theirs, true).as_bool();
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        if attached {
            let _ = AttachThreadInput(mine, theirs, false);
        }
        if alt_tap && GetForegroundWindow() != h {
            // Windows lifts the foreground lock while Alt is down (how Alt+Tab works): a tap of
            // it, then the switch (GPUI's activate does the same)
            use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_MENU};
            let key = |flags| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_MENU, dwFlags: flags, ..Default::default() } } };
            let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
            SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            let _ = SetForegroundWindow(h);
            let _ = BringWindowToTop(h);
        }
        if GetForegroundWindow() != h {
            // no keyboard focus granted: at least on top of every other window
            use windows::Win32::UI::WindowsAndMessaging::{HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos};
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            let _ = SetWindowPos(h, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
        }
    }
}

/// Whether `hwnd` is the window in front (has the keyboard).
pub fn is_foreground(hwnd: isize) -> bool {
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow().0 as isize == hwnd }
}

/// The colour on screen down a column of `hwnd`'s client area: `x` and `y0..y1` in client
/// pixels. The median of each channel, so icons and markers crossing the column don't count.
/// What the user sees there, Mica's wallpaper tint included, which the app can't know otherwise.
pub fn screen_color(hwnd: isize, x: i32, y0: i32, y1: i32) -> Option<[u8; 3]> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
    };
    let h = (y1 - y0).max(0);
    if h == 0 {
        return None;
    }
    unsafe {
        let mut p = POINT { x, y: y0 };
        if !ClientToScreen(HWND(hwnd as *mut _), &mut p).as_bool() {
            return None;
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, 1, h);
        let old = SelectObject(mem, bmp.into());
        let copied = BitBlt(mem, 0, 0, 1, h, Some(screen), p.x, p.y, SRCCOPY).is_ok();
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: 1, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut px = vec![0u32; h as usize];
        let rows = if copied { GetDIBits(mem, bmp, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS) } else { 0 };
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if rows <= 0 {
            return None;
        }
        let median = |shift: u32| {
            let mut v: Vec<u8> = px.iter().map(|c| (c >> shift) as u8).collect();
            v.sort_unstable();
            v[v.len() / 2]
        };
        Some([median(16), median(8), median(0)])
    }
}

/// A window for a log line: handle, process, class and title.
pub fn describe(hwnd: isize) -> String {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetWindowTextW, GetWindowThreadProcessId};
    if hwnd == 0 {
        return "none".into();
    }
    unsafe {
        let h = HWND(hwnd as *mut _);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let exe = crate::tasklist::exe_of(pid).and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| "?".into());
        let mut class = [0u16; 128];
        let n = GetClassNameW(h, &mut class);
        let mut title = [0u16; 128];
        let t = GetWindowTextW(h, &mut title);
        format!(
            "0x{hwnd:x} {exe}[{pid}] {} '{}'",
            String::from_utf16_lossy(&class[..n.max(0) as usize]),
            String::from_utf16_lossy(&title[..t.max(0) as usize])
        )
    }
}

/// The window that owns `hwnd` (0 when none).
pub fn owner_of(hwnd: isize) -> isize {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GW_OWNER, GetWindow};
    unsafe { GetWindow(HWND(hwnd as *mut _), GW_OWNER).map_or(0, |h| h.0 as isize) }
}

/// Whether `a` lies above `b` in the z-order (`None` when either isn't a top-level window).
pub fn is_above(a: isize, b: isize) -> Option<bool> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDNEXT, GetTopWindow, GetWindow};
    unsafe {
        let mut h = GetTopWindow(None).ok()?;
        for _ in 0..10_000 {
            let v = h.0 as isize;
            if v == a {
                return Some(true);
            }
            if v == b {
                return Some(false);
            }
            h = GetWindow(HWND(h.0), GW_HWNDNEXT).ok()?;
        }
        None
    }
}

/// Whether `hwnd` is still a window.
pub fn exists(hwnd: isize) -> bool {
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(windows::Win32::Foundation::HWND(hwnd as *mut _))).as_bool() }
}

/// The window in front (0 when none).
pub fn foreground() -> isize {
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow().0 as isize }
}

/// Gives a window the icon at `index` of `file` (an .exe, .dll or .ico; `None`: this program's own), in the title bar, Alt+Tab and
/// the taskbar (Stephen's patch: the Windows look shows File Explorer's own icon).
pub fn set_icon_from(hwnd: isize, file: Option<&std::path::Path>, index: i32) {
    use windows::Win32::UI::Shell::ExtractIconExW;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{HICON, ICON_BIG, ICON_SMALL, SendMessageW, WM_SETICON};
    let own = std::env::current_exe().ok();
    let Some(file) = file.or(own.as_deref()) else { return };
    let w = crate::wide::wide(file);
    let (mut big, mut small) = (HICON::default(), HICON::default());
    let n = unsafe { ExtractIconExW(windows::core::PCWSTR(w.as_ptr()), index, Some(&mut big), Some(&mut small), 1) };
    if n == 0 {
        return;
    }
    unsafe {
        let h = HWND(hwnd as *mut _);
        if !big.is_invalid() {
            SendMessageW(h, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(big.0 as isize)));
        }
        if !small.is_invalid() {
            SendMessageW(h, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(small.0 as isize)));
        }
    }
}
