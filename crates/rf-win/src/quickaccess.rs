//! File Explorer's pinned Quick Access folders: read from Explorer's own jump list (no shell enumeration, so a pinned network share
//! that is asleep costs nothing), pinned and unpinned through the shell's own verbs, as Explorer does it.
//!
//! (Stephen's patch: the sidebar's pins follow Explorer's, see rf-app `explorer_pins`.)

use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFUIObject, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu, IEnumShellItems, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL};
use windows::core::{PCSTR, PCWSTR};

/// Explorer's AppUserModelID's jump-list file: its Quick Access (pins and frequent folders).
const FILE: &str = "f01b4d95cf55d32a.automaticDestinations-ms";
/// The Quick Access shell folder (Home in Windows 11 lists the same pins).
const QUICK_ACCESS: &str = "shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}";

/// The folder that holds the file; a change of Explorer's pins is a change in it.
pub fn watch_dir() -> Option<PathBuf> {
    crate::jumplists::appid::recent_root().map(|r| r.join("AutomaticDestinations"))
}

/// The file itself (its modified time tells whether a change in [`watch_dir`] was Explorer's).
pub fn file() -> Option<PathBuf> {
    watch_dir().map(|d| d.join(FILE))
}

/// The folders pinned to Quick Access, in Explorer's order. `None` when the file cannot be read (it may be in the middle of a write:
/// try again later); an empty list when nothing is pinned. Items that are not file system folders (the Recycle Bin) are left out.
pub fn pinned() -> Option<Vec<PathBuf>> {
    let path = file()?;
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    let (dl, _) = crate::jumplists::read_destlist(&bytes)?;
    Some(dl.pinned().into_iter().filter_map(|e| resolve(&e.path)).collect())
}

/// A path as the jump list notes it: `knownfolder:{GUID}` for Desktop, Downloads... , a plain path for the rest.
fn resolve(noted: &str) -> Option<PathBuf> {
    if let Some(guid) = noted.strip_prefix("knownfolder:") {
        return known_folder(guid);
    }
    let p = PathBuf::from(noted);
    // (`::{CLSID}` shell items and anything else without a drive or a share are not folders on disk)
    let s = noted.as_bytes();
    let drive = s.len() >= 3 && s[0].is_ascii_alphabetic() && s[1] == b':' && s[2] == b'\\';
    (drive || noted.starts_with(r"\\")).then_some(p)
}

fn known_folder(guid: &str) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let g = windows::core::GUID::try_from(guid.trim_matches(|c| c == '{' || c == '}')).ok()?;
    unsafe {
        let p = SHGetKnownFolderPath(&g, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// The same folder, whatever the case or a trailing backslash.
pub fn same(a: &Path, b: &Path) -> bool {
    key(a) == key(b)
}

/// A comparison key for a folder path.
pub fn key(p: &Path) -> String {
    let s = p.to_string_lossy().to_lowercase();
    let t = s.trim_end_matches('\\');
    // (a drive's root keeps its backslash: "c:" alone is the drive's current folder)
    if t.len() == 2 && t.ends_with(':') { format!("{t}\\") } else { t.to_string() }
}

/// Pins `dir` to Quick Access (Explorer's "Pin to Quick access"). Call on the shell STA thread.
pub fn pin(owner: HWND, dir: &Path) -> anyhow::Result<()> {
    crate::shell::ensure_com();
    let w = crate::wide::wide(dir);
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None)? };
    invoke(owner, &item, "pintohome")
}

/// Unpins `dir` from Quick Access: the verb lives on the Quick Access item, not on the folder in its own parent. `Ok(false)` when it
/// was not pinned. Call on the shell STA thread.
pub fn unpin(owner: HWND, dir: &Path) -> anyhow::Result<bool> {
    crate::shell::ensure_com();
    let w = crate::wide::wide(QUICK_ACCESS);
    let folder: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None)? };
    let en: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems)? };
    loop {
        let mut buf: [Option<IShellItem>; 32] = std::array::from_fn(|_| None);
        let mut got = 0u32;
        let _ = unsafe { en.Next(&mut buf, Some(&mut got)) };
        for item in buf.iter().take(got as usize).flatten() {
            let Some(path) = fs_path(item) else { continue };
            if same(&path, dir) {
                invoke(owner, item, "unpinfromhome")?;
                return Ok(true);
            }
        }
        if got < 32 {
            return Ok(false);
        }
    }
}

fn fs_path(item: &IShellItem) -> Option<PathBuf> {
    unsafe {
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

pub(crate) fn invoke(owner: HWND, item: &IShellItem, verb: &str) -> anyhow::Result<()> {
    unsafe {
        let cm: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject)?;
        // (handlers only answer verbs after QueryContextMenu)
        let menu = CreatePopupMenu()?;
        let _ = cm.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL);
        let verb_a = std::ffi::CString::new(verb)?;
        let info = CMINVOKECOMMANDINFO {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
            fMask: 0x0000_0400, // CMIC_MASK_FLAG_NO_UI
            hwnd: owner,
            lpVerb: PCSTR(verb_a.as_ptr() as *const u8),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let r = cm.InvokeCommand(&info);
        let _ = DestroyMenu(menu);
        r.map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_ignore_case_and_trailing_backslashes_but_keep_a_drive_root() {
        assert!(same(Path::new(r"C:\Users\A\Apps\"), Path::new(r"c:\users\a\apps")));
        assert_eq!(key(Path::new(r"A:\")), r"a:\");
        assert_eq!(key(Path::new("A:")), r"a:\");
    }

    #[test]
    fn only_folders_on_disk_come_out_of_the_noted_paths() {
        assert_eq!(resolve(r"M:\AI"), Some(PathBuf::from(r"M:\AI")));
        assert_eq!(resolve(r"\\server\share"), Some(PathBuf::from(r"\\server\share")));
        assert_eq!(resolve("::{645FF040-5081-101B-9F08-00AA002F954E}"), None);
        assert_eq!(resolve(""), None);
    }
}
