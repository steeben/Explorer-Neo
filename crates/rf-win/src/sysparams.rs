//! Read-only Windows system parameters the UI follows.

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SPI_GETSNAPTODEFBUTTON, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetCursorPos, SystemParametersInfoW};

/// Windows' "Animation effects" (Settings → Accessibility → Visual effects). True when it can't be read (the Windows default).
///
/// The answer is kept (Stephen's patch): the animation code asks at every frame, and the system is asked only once and again when
/// Windows says a setting changed (`WM_SETTINGCHANGE`, heard by a hidden window of our own on a thread of its own: the broadcast goes
/// to top-level windows, and the toolkit's own windows keep it to themselves).
pub fn client_area_animation() -> bool {
    use std::sync::atomic::Ordering;
    match ANIMATION.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = read_client_area_animation();
            ANIMATION.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            WATCH.call_once(|| {
                let _ = std::thread::Builder::new().name("settings-watch".into()).spawn(watch_settings);
            });
            on
        }
    }
}

/// 0: not read yet, 1: off, 2: on.
static ANIMATION: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static WATCH: std::sync::Once = std::sync::Once::new();

fn read_client_area_animation() -> bool {
    // a Win32 BOOL
    let mut on: i32 = 1;
    unsafe {
        if SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut i32 as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_err() {
            return true;
        }
    }
    on != 0
}

/// A hidden top-level window that hears `WM_SETTINGCHANGE` and reads the animation setting again. Lives as long as the process.
fn watch_settings() {
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WM_SETTINGCHANGE, WNDCLASSW, WS_POPUP,
    };
    use windows::core::w;
    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_SETTINGCHANGE {
            let on = read_client_area_animation();
            ANIMATION.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: module.into(), lpszClassName: w!("RustyfilesSettingsWatch"), ..Default::default() };
        if RegisterClassW(&class) == 0 {
            return;
        }
        // (never shown: a top-level window is enough to be sent the broadcast)
        if CreateWindowExW(WINDOW_EX_STYLE(0), w!("RustyfilesSettingsWatch"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(module.into()), None).is_err() {
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Windows' "Snap To" (Mouse settings → Pointer Options: "Automatically move pointer to the default button in a dialog box"). False
/// when it can't be read (the Windows default).
pub fn snap_to_default_button() -> bool {
    let mut on: i32 = 0;
    unsafe {
        if SystemParametersInfoW(SPI_GETSNAPTODEFBUTTON, 0, Some(&mut on as *mut i32 as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_err() {
            return false;
        }
    }
    on != 0
}

/// Puts the pointer on a point of a window's client area (device px), as Windows' own dialogs do for "Snap To" (issue 148).
pub fn put_pointer_in(hwnd: isize, x: i32, y: i32) -> bool {
    let mut p = POINT { x, y };
    unsafe { ClientToScreen(HWND(hwnd as *mut _), &mut p).as_bool() && SetCursorPos(p.x, p.y).is_ok() }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_animation_effects() {
        // whatever the machine says, the call must not fail or panic
        let _ = super::client_area_animation();
        let _ = super::snap_to_default_button();
    }
}
