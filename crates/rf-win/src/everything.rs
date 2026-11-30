//! Searching through a running Everything (voidtools), when the user asks for it (Stephen's patch). Everything keeps its own index
//! of every NTFS volume, hard drives included, from the volumes' master file tables; rustyfiles asks it by Everything 1.4's message
//! protocol (`WM_COPYDATA` to its hidden window, the protocol of its SDK's `everything_ipc.h`), so nothing has to be installed or
//! shipped besides Everything itself. When it is not running, or does not answer, the callers fall back to rustyfiles' own index.
//!
//! The query goes out as `EVERYTHING_IPC_QUERY2` (the full paths only), the answer comes back to a message-only window of the asking
//! thread as `EVERYTHING_IPC_LIST2`. Blocking (milliseconds): call off the UI thread.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, HWND_MESSAGE, MSG, MsgWaitForMultipleObjects, PM_REMOVE,
    PeekMessageW, QS_ALLINPUT, RegisterClassW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_COPYDATA, WM_USER, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

/// The window classes Everything answers on: 1.4, then 1.5's default instance.
const CLASSES: [PCWSTR; 2] = [w!("EVERYTHING_TASKBAR_NOTIFICATION"), w!("EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)")];
/// `EVERYTHING_IPC_COPYDATA_QUERY2W`.
const COPYDATA_QUERY2W: usize = 18;
/// `EVERYTHING_IPC_IS_DB_LOADED` (sent as `WM_USER` with this in `wParam`).
const IPC_IS_DB_LOADED: usize = 401;
/// `EVERYTHING_REQUEST_FULL_PATH_AND_FILE_NAME` and `EVERYTHING_REQUEST_ATTRIBUTES`.
const REQUEST_FULL_PATH: u32 = 0x4;
const REQUEST_ATTRIBUTES: u32 = 0x100;
/// The `dwData` the answer comes with (any number of ours).
const REPLY_ID: u32 = 0x5246_4556;
/// How long an answer may take (a search of millions of names is milliseconds; a busy Everything a little more).
const WAIT: Duration = Duration::from_secs(3);
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;

fn window() -> Option<HWND> {
    CLASSES.iter().find_map(|c| unsafe { FindWindowW(*c, PCWSTR::null()) }.ok().filter(|h| !h.is_invalid()))
}

/// Whether an Everything is running and has its database loaded (it answers searches).
pub fn available() -> bool {
    let Some(hwnd) = window() else { return false };
    let mut r = 0usize;
    let ok = unsafe { SendMessageTimeoutW(hwnd, WM_USER, WPARAM(IPC_IS_DB_LOADED), LPARAM(0), SMTO_ABORTIFHUNG, 1000, Some(&mut r)) };
    ok.0 != 0 && r != 0
}

thread_local! {
    /// The answer to this thread's last query, as Everything sent it (the bytes of its `EVERYTHING_IPC_LIST2`).
    static REPLY: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

unsafe extern "system" fn reply_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_COPYDATA && lp.0 != 0 {
        let cds = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
        if cds.dwData == REPLY_ID as usize && !cds.lpData.is_null() {
            let bytes = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }.to_vec();
            REPLY.with(|r| *r.borrow_mut() = Some(bytes));
            return LRESULT(1);
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn reply_class() -> Option<PCWSTR> {
    static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *REGISTERED.get_or_init(|| unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return false };
        let class = WNDCLASSW { lpfnWndProc: Some(reply_proc), hInstance: module.into(), lpszClassName: w!("RustyfilesEverythingReply"), ..Default::default() };
        RegisterClassW(&class) != 0
    });
    ok.then_some(w!("RustyfilesEverythingReply"))
}

/// Everything's search text for `query` under `root` (none: everywhere): the folder as a quoted path term, which keeps the hits under
/// it, then the query as typed (Everything's own syntax: words, wildcards, `ext:`, `size:` ...).
pub fn search_text(query: &str, root: Option<&Path>) -> String {
    match root.filter(|r| !r.as_os_str().is_empty()) {
        Some(r) => {
            let mut dir = r.to_string_lossy().into_owned();
            if !dir.ends_with('\\') {
                dir.push('\\');
            }
            format!("\"{dir}\" {}", query.trim())
        }
        None => query.trim().to_string(),
    }
}

/// The hits of `query` under `root` (none: every volume Everything knows), at most `max`; hidden and system files only with
/// `include_hidden`. `None` when no Everything answered (not running, still loading, or too slow).
pub fn search(query: &str, root: Option<&Path>, include_hidden: bool, max: usize) -> Option<Vec<PathBuf>> {
    let target = window()?;
    let class = reply_class()?;
    let text = search_text(query, root);
    let reply = unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(module.into()), None).ok()?;
        REPLY.with(|r| *r.borrow_mut() = None);
        // EVERYTHING_IPC_QUERY2: reply window (32 bits), reply id, search flags, offset, max results, request flags, sort; the text
        let mut q: Vec<u8> = Vec::new();
        for v in [hwnd.0 as usize as u32, REPLY_ID, 0, 0, max.min(u32::MAX as usize) as u32, REQUEST_FULL_PATH | REQUEST_ATTRIBUTES, 1] {
            q.extend_from_slice(&v.to_le_bytes());
        }
        for u in text.encode_utf16().chain(std::iter::once(0)) {
            q.extend_from_slice(&u.to_le_bytes());
        }
        let cds = COPYDATASTRUCT { dwData: COPYDATA_QUERY2W, cbData: q.len() as u32, lpData: q.as_mut_ptr() as *mut _ };
        let mut r = 0usize;
        let sent = SendMessageTimeoutW(target, WM_COPYDATA, WPARAM(hwnd.0 as usize), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 2000, Some(&mut r));
        let mut reply = None;
        if sent.0 != 0 && r != 0 {
            // the answer is sent to the reply window: wait for it, handling this thread's messages
            let until = Instant::now() + WAIT;
            loop {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                reply = REPLY.with(|r| r.borrow_mut().take());
                let left = until.saturating_duration_since(Instant::now());
                if reply.is_some() || left.is_zero() {
                    break;
                }
                MsgWaitForMultipleObjects(None, false, left.as_millis().min(100) as u32, QS_ALLINPUT);
            }
        }
        let _ = DestroyWindow(hwnd);
        reply
    }?;
    Some(parse_list2(&reply, include_hidden))
}

/// The full paths of an `EVERYTHING_IPC_LIST2` asked for with the full path and the attributes: its header (five numbers), one
/// item (flags, offset of its data) for each hit, then each hit's data: the path (its length in characters, the characters, a 0),
/// then its attributes.
pub(crate) fn parse_list2(b: &[u8], include_hidden: bool) -> Vec<PathBuf> {
    let u32_at = |at: usize| b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    let Some(n) = u32_at(4) else { return Vec::new() };
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n as usize {
        let item = 20 + i * 8;
        let Some(data) = u32_at(item + 4).map(|d| d as usize) else { break };
        let Some(len) = u32_at(data).map(|l| l as usize) else { continue };
        let start = data + 4;
        let Some(chars) = b.get(start..start + len * 2) else { continue };
        let units: Vec<u16> = chars.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let attrs = u32_at(start + (len + 1) * 2).unwrap_or(0);
        if !include_hidden && attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0 {
            continue;
        }
        out.push(PathBuf::from(String::from_utf16_lossy(&units)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{parse_list2, search_text};
    use std::path::Path;

    fn list(items: &[(&str, u32)]) -> Vec<u8> {
        let mut head: Vec<u8> = Vec::new();
        for v in [items.len() as u32, items.len() as u32, 0, 0x104, 1] {
            head.extend_from_slice(&v.to_le_bytes());
        }
        let mut data: Vec<u8> = Vec::new();
        let data_at = 20 + items.len() * 8;
        let mut offsets = Vec::new();
        for (p, attrs) in items {
            offsets.push(data_at + data.len());
            let u: Vec<u16> = p.encode_utf16().collect();
            data.extend_from_slice(&(u.len() as u32).to_le_bytes());
            for c in u.iter().chain(std::iter::once(&0)) {
                data.extend_from_slice(&c.to_le_bytes());
            }
            data.extend_from_slice(&attrs.to_le_bytes());
        }
        for o in offsets {
            head.extend_from_slice(&0u32.to_le_bytes());
            head.extend_from_slice(&(o as u32).to_le_bytes());
        }
        head.extend(data);
        head
    }

    #[test]
    fn an_answer_gives_its_paths_and_leaves_hidden_ones_out_unless_asked() {
        let b = list(&[(r"C:\a\report.pdf", 0x20), (r"C:\a\.cache", 0x12), (r"D:\Ölçü\x.txt", 0x20)]);
        let names = |v: Vec<std::path::PathBuf>| v.into_iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(parse_list2(&b, false)), vec![r"C:\a\report.pdf", r"D:\Ölçü\x.txt"]);
        assert_eq!(parse_list2(&b, true).len(), 3);
        assert!(parse_list2(&[1, 2, 3], true).is_empty());
    }

    #[test]
    fn a_search_in_a_folder_keeps_to_it() {
        assert_eq!(search_text(" pdf ", None), "pdf");
        assert_eq!(search_text("*.psd", Some(Path::new(r"C:\Users\me"))), r#""C:\Users\me\" *.psd"#);
        assert_eq!(search_text("x", Some(Path::new(r"D:\"))), r#""D:\" x"#);
        assert_eq!(search_text("x", Some(Path::new(""))), "x");
    }

    /// Against the Everything running on this PC (skipped where none is).
    #[test]
    #[ignore]
    fn the_running_everything_answers() {
        assert!(super::available(), "no Everything running");
        let all = super::search("notepad.exe", None, true, 20).expect("an answer");
        assert!(!all.is_empty());
        let under = super::search("notepad.exe", Some(Path::new(r"C:\Users")), true, 20).expect("an answer");
        println!("{under:#?}");
        assert!(!under.is_empty() && under.iter().all(|p| p.starts_with(r"C:\Users")));
    }
}
