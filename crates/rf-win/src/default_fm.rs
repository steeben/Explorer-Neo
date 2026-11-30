//! "Set as default file manager" (Files' Advanced setting), per-user (HKCU only, no admin):
//! folders and Win+E open in rustyfiles. Same keys as Files' SetFilesAsDefault.reg. Archives
//! are offered as an app registration (see `register_app`): the user picks rustyfiles for them
//! in Windows' Default apps.
//!
//! The app must hand non-folder arguments (e.g. `::{CLSID}` shell namespaces like Control Panel)
//! back to explorer.exe — see `rf-app` main.

use windows_registry::{CURRENT_USER, Key};

pub const CLASSES: &str = r"Software\Classes";
const WIN_E_CLSID: &str = r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
/// zip (CompressedFolder) and 7z, rar, tar, gz… (ArchiveFolder): their `open` verbs. Earlier
/// versions pointed these at rustyfiles; no more: "Open with" then merged Windows' own handler
/// ("File Explorer") with ours into one entry with Explorer's name. Ours are removed.
const ARCHIVE_VERBS: [&str; 2] = [r"CompressedFolder\shell\open", r"ArchiveFolder\shell\open"];

fn set_command(base: &Key, sub: &str, command: &str) -> anyhow::Result<()> {
    let k = base.create(sub)?;
    k.set_string("", command)?;
    k.set_string("DelegateExecute", "")?;
    Ok(())
}

/// Registers `exe` under `classes_root` (normally `CLASSES`; tests pass a scratch key).
/// The types whose "open" rustyfiles takes (Stephen's patch, the way File Pilot does it): real folders and drives. Windows asks these
/// before the generic `Folder` (which also holds This PC, Control Panel, Home and the rest of Explorer's own places), so a folder
/// opened from the Start menu, a shortcut or another program starts rustyfiles and Explorer never comes up; Explorer's own places
/// stay Explorer's.
const TAKEN: [(&str, &str); 2] = [("Directory", r"Directory\shell"), ("Drive", r"Drive\shell")];
/// The verbs of the older registration, on `Folder` (taken out when the new one is written or rustyfiles stops being the default).
const LEGACY: [&str; 2] = [r"Folder\shell\open", r"Folder\shell\explore"];

/// Where what stood in `Directory` and `Drive` before rustyfiles took them is kept, to be put back.
fn before_key(classes_root: &str) -> String {
    format!(r"{}\rustyfiles\DefaultFmBefore", software_root(classes_root))
}

pub fn enable(exe: &str, classes_root: &str) -> anyhow::Result<()> {
    let base = CURRENT_USER.create(classes_root)?;
    let cmd = format!("\"{exe}\" \"%1\"");
    let before = CURRENT_USER.create(before_key(classes_root))?;
    for (name, shell) in TAKEN {
        let open = format!(r"{shell}\open");
        // (what another program had here, File Pilot for one, is kept the first time: rustyfiles off, it is put back)
        if !ours(classes_root, &open) && before.get_string(format!("{name}.kept")).is_err() {
            if let Ok(d) = base.open(shell).and_then(|k| k.get_string("")) {
                before.set_string(format!("{name}.default"), &d)?;
            }
            if let Some(c) = verb_command(classes_root, &open) {
                before.set_string(format!("{name}.command"), &c)?;
            }
            before.set_string(format!("{name}.kept"), "1")?;
        }
        base.create(shell)?.set_string("", "open")?;
        let k = base.create(format!(r"{open}\command"))?;
        k.set_string("", &cmd)?;
        let _ = k.remove_value("DelegateExecute");
    }
    remove_legacy(classes_root);
    // (Stephen's patch) and the generic folder's "open" too: a shortcut to a folder (the Start menu's, the desktop's, a pinned one)
    // is opened through it, never through Directory or Drive, and Explorer came up before rustyfiles could take the window. Not
    // "explore": Explorer's own places keep their way. Places that are no folders come here too and are handed back to Explorer
    // (`should_forward_to_explorer`).
    set_command(&base, FOLDER_OPEN_COMMAND, &cmd)?;
    remove_archive_verbs(classes_root);
    let r = register_app(exe, classes_root);
    // (Explorer and the Start menu read the change at once)
    crate::shell::notify_assoc_changed();
    r
}

const FOLDER_OPEN_COMMAND: &str = r"Folder\shell\open\command";

/// Deletes the default value of `HKCU\{path}` (the registry crate's `remove_value("")` leaves it).
fn remove_default_value(path: &str) {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteKeyValueW};
    let w = crate::wide::wide(std::path::Path::new(path));
    let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, windows::core::PCWSTR(w.as_ptr()), windows::core::PCWSTR::null()) };
}

/// The older registration's `Folder` verbs, when they are rustyfiles'.
fn remove_legacy(classes_root: &str) {
    let Ok(base) = CURRENT_USER.create(classes_root) else { return };
    for v in LEGACY {
        if ours(classes_root, v) {
            let _ = base.remove_tree(v);
        }
    }
}

/// Win+E opens rustyfiles (its own switch: Stephen's patch). Explorer's "new window" command of its Win+E object, and the key layer
/// that takes the keys themselves where Windows no longer asks the command (`crate::win_e_enabled`'s readers).
pub fn enable_win_e(exe: &str, classes_root: &str) -> anyhow::Result<()> {
    let base = CURRENT_USER.create(classes_root)?;
    // (a window at Home, as Explorer's Win+E opens: the bare command opened a copy of the last window)
    set_command(&base, &format!(r"{WIN_E_CLSID}\shell\opennewwindow\command"), &format!("\"{exe}\" shell:MyComputerFolder"))
}

pub fn disable_win_e(classes_root: &str) -> anyhow::Result<()> {
    let base = CURRENT_USER.create(classes_root)?;
    let _ = base.remove_tree(WIN_E_CLSID);
    Ok(())
}

pub fn win_e_enabled(classes_root: &str) -> bool {
    ours(classes_root, &format!(r"{WIN_E_CLSID}\shell\opennewwindow"))
}

/// Archive types rustyfiles browses, offered in Windows' Default apps and "Open with". Which
/// app opens them is the user's choice (Windows keeps it signed; no program may set it).
pub const ARCHIVE_EXTS: [&str; 9] = [".zip", ".7z", ".rar", ".tar", ".tgz", ".txz", ".tzst", ".tbz2", ".tbz"];
const PROGID: &str = "rustyfiles.Archive";
/// Name under RegisteredApplications (`ms-settings:defaultapps?registeredAppUser=rustyfiles`).
pub const APP_NAME: &str = "rustyfiles";

/// `Software` for `Software\Classes` (tests use a scratch root).
fn software_root(classes_root: &str) -> &str {
    classes_root.strip_suffix(r"\Classes").unwrap_or(classes_root)
}

/// Registers rustyfiles as an app that opens archives (Default Programs capabilities): it
/// can then be picked in Settings → Default apps or "Open with → Always". Changes no default.
pub fn register_app(exe: &str, classes_root: &str) -> anyhow::Result<()> {
    let base = CURRENT_USER.create(classes_root)?;
    let p = base.create(PROGID)?;
    p.set_string("", "Sıkıştırılmış arşiv")?;
    // the zip folder icon, not ours: archives must still look like archives
    // (Stephen's patch: rustyfiles' own archive picture, once chosen, stays)
    if base.open(PROGID).and_then(|k| k.get_string(KEEP)).is_err() {
        base.create(format!(r"{PROGID}\DefaultIcon"))?.set_expand_string("", r"%SystemRoot%\system32\zipfldr.dll")?;
    }
    // a plain command: `DelegateExecute` (needed above to beat HKLM's) would make Windows list
    // this handler as File Explorer
    let _ = base.remove_tree(format!(r"{PROGID}\shell"));
    base.create(format!(r"{PROGID}\shell\open\command"))?.set_string("", format!("\"{exe}\" \"%1\""))?;
    // the name and icon "Open with" / Default apps show for this handler
    let app = base.create(format!(r"{PROGID}\Application"))?;
    app.set_string("ApplicationName", "Explorer Neo")?;
    app.set_string("ApplicationIcon", format!("\"{exe}\",0"))?;
    app.set_string("ApplicationCompany", "rustyfiles")?;
    for e in ARCHIVE_EXTS {
        base.create(format!(r"{e}\OpenWithProgids"))?.set_string(PROGID, "")?;
    }
    let root = software_root(classes_root);
    let caps_path = format!(r"{root}\rustyfiles\Capabilities");
    let caps = CURRENT_USER.create(&caps_path)?;
    caps.set_string("ApplicationName", "Explorer Neo")?;
    caps.set_string("ApplicationDescription", "Hızlı dosya yöneticisi")?;
    let fa = caps.create("FileAssociations")?;
    for e in ARCHIVE_EXTS {
        fa.set_string(e, PROGID)?;
    }
    CURRENT_USER.create(format!(r"{root}\RegisteredApplications"))?.set_string(APP_NAME, &caps_path)?;
    Ok(())
}

/// The three archive types rustyfiles offers to be the default app for (Stephen's patch).
pub const DEFAULT_ARCHIVES: [&str; 3] = [".zip", ".7z", ".rar"];

/// Stephen's patch: rustyfiles registered as an archive app on its own (not only while it is the default file manager), with its own
/// archive picture (`icon`, an .ico file), and named as the type's class for [`DEFAULT_ARCHIVES`] (Windows uses it where the user
/// has made no choice of their own). The choice itself is the user's, in Windows' Default apps page: Windows lets no program make
/// it. Marked to stay when the default file manager is switched off.
pub fn register_archives(exe: &str, icon: Option<&str>, classes_root: &str) -> anyhow::Result<()> {
    register_app(exe, classes_root)?;
    let base = CURRENT_USER.create(classes_root)?;
    if let Some(icon) = icon {
        base.create(format!(r"{PROGID}\DefaultIcon"))?.set_string("", icon)?;
    }
    base.create(PROGID)?.set_string(KEEP, "1")?;
    for e in DEFAULT_ARCHIVES {
        let k = base.create(e)?;
        if k.get_string("").map_or(true, |v| v.is_empty()) {
            k.set_string("", PROGID)?;
        }
    }
    Ok(())
}

/// Undoes [`register_archives`] (the archive type goes when the default file manager is not on).
pub fn unregister_archives(classes_root: &str) {
    let Ok(base) = CURRENT_USER.create(classes_root) else { return };
    if let Ok(k) = base.open(PROGID) {
        let _ = k.remove_value(KEEP);
    }
    for e in DEFAULT_ARCHIVES {
        if base.open(e).and_then(|k| k.get_string("")).is_ok_and(|v| v == PROGID) {
            remove_default_value(&format!(r"{classes_root}\{e}"));
        }
    }
    if !is_enabled(classes_root) {
        unregister_app(classes_root);
    }
}

/// Whether rustyfiles is registered as an archive app of its own ([`register_archives`]).
pub fn archives_registered(classes_root: &str) -> bool {
    CURRENT_USER.open(format!(r"{classes_root}\{PROGID}")).and_then(|k| k.get_string(KEEP)).is_ok()
}

const KEEP: &str = "RustyfilesKeep";

fn unregister_app(classes_root: &str) {
    let Ok(base) = CURRENT_USER.create(classes_root) else { return };
    let _ = base.remove_tree(PROGID);
    for e in ARCHIVE_EXTS {
        if let Ok(k) = base.open(format!(r"{e}\OpenWithProgids")) {
            let _ = k.remove_value(PROGID);
        }
    }
    let root = software_root(classes_root);
    let _ = CURRENT_USER.remove_tree(format!(r"{root}\rustyfiles"));
    if let Ok(k) = CURRENT_USER.open(format!(r"{root}\RegisteredApplications")) {
        let _ = k.remove_value(APP_NAME);
    }
}

/// True when the archive app registration points at `exe`.
fn app_registered(exe: &str, classes_root: &str) -> bool {
    verb_command(classes_root, &format!(r"{PROGID}\shell\open")).is_some_and(|c| c == format!("\"{exe}\" \"%1\""))
        && CURRENT_USER.open(format!(r"{}\RegisteredApplications", software_root(classes_root))).and_then(|k| k.get_string(APP_NAME)).is_ok()
        // registrations before the name fix had DelegateExecute and no Application key
        && CURRENT_USER.open(format!(r"{classes_root}\{PROGID}\Application")).and_then(|k| k.get_string("ApplicationName")).is_ok()
        && CURRENT_USER.open(format!(r"{classes_root}\{PROGID}\shell\open\command")).and_then(|k| k.get_string("DelegateExecute")).is_err()
}

fn verb_command(classes_root: &str, verb: &str) -> Option<String> {
    CURRENT_USER.open(format!(r"{classes_root}\{verb}\command")).and_then(|k| k.get_string("")).ok()
}

fn ours(classes_root: &str, verb: &str) -> bool {
    verb_command(classes_root, verb).is_some_and(|v| names_us(&v))
}

/// A command or path of this app's program: a build's rustyfiles.exe, or Explorer Neo's published explorer_neo.exe in its
/// ExplorerNeo folder (Stephen's patch: the switch never turned on for the published copy, whose path names neither).
fn names_us(s: &str) -> bool {
    let l = s.to_lowercase();
    l.contains("rustyfiles") || l.contains("explorer_neo") || l.contains("explorerneo")
}

/// Our old archive verb overrides go (another app's own ones stay).
fn remove_archive_verbs(classes_root: &str) -> bool {
    let Ok(base) = CURRENT_USER.create(classes_root) else { return false };
    let mut removed = false;
    for v in ARCHIVE_VERBS {
        if ours(classes_root, v) {
            removed |= base.remove_tree(v).is_ok();
        }
    }
    removed
}

/// Brings an older registration up to date: the archive app registration added, the old archive
/// verb overrides removed. True when it changed something.
pub fn add_archives(exe: &str, classes_root: &str) -> bool {
    if !is_enabled(classes_root) {
        return false;
    }
    let removed = remove_archive_verbs(classes_root);
    let added = !app_registered(exe, classes_root) && register_app(exe, classes_root).is_ok();
    removed || added
}

/// Removes our overrides (the system defaults under HKLM take over again).
pub fn disable(classes_root: &str) -> anyhow::Result<()> {
    let base = CURRENT_USER.create(classes_root)?;
    let before = CURRENT_USER.open(before_key(classes_root)).ok();
    let kept = |v: String| before.as_ref().and_then(|k| k.get_string(v).ok());
    for (name, shell) in TAKEN {
        let open = format!(r"{shell}\open");
        if !ours(classes_root, &open) {
            continue;
        }
        // what was there goes back (another program's command, the type's default verb), or nothing does
        match kept(format!("{name}.command")) {
            Some(c) => base.create(format!(r"{open}\command"))?.set_string("", &c)?,
            None => {
                let _ = base.remove_tree(&open);
            }
        }
        match kept(format!("{name}.default")) {
            Some(d) => base.create(shell)?.set_string("", &d)?,
            None => remove_default_value(&format!(r"{classes_root}\{shell}")),
        }
    }
    remove_legacy(classes_root);
    remove_archive_verbs(classes_root);
    if archives_registered(classes_root) {
        // (rustyfiles stays the archives' app: only what was kept for the folders goes)
        let _ = CURRENT_USER.remove_tree(before_key(classes_root));
    } else {
        unregister_app(classes_root);
    }
    crate::shell::notify_assoc_changed();
    Ok(())
}

pub fn is_enabled(classes_root: &str) -> bool {
    ours(classes_root, r"Directory\shell\open") || ours(classes_root, LEGACY[0])
}

/// The exe our `Directory\shell\open` command (or the older `Folder\shell\open` one) points at (None when not enabled).
pub fn registered_exe(classes_root: &str) -> Option<std::path::PathBuf> {
    let v = verb_command(classes_root, r"Directory\shell\open").filter(|c| names_us(c)).or_else(|| verb_command(classes_root, LEGACY[0]))?;
    let v = v.trim();
    let exe = match v.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => v.split(' ').next()?,
    };
    names_us(exe).then(|| exe.into())
}

/// While we are the default, a registered exe that no longer exists (moved, rebuilt elsewhere,
/// its folder cleaned) would leave Windows unable to open any folder: point it at `current`.
/// Returns true when it re-registered.
///
/// Also a registration that lost its `open` verb while its `explore` verb is still ours (issue 97: on a reporter's PC `Folder\shell\open`
/// was an empty key, so "Show in folder" from a browser went to Explorer, or to nothing, while every other folder opened here): it is
/// written again whole.
pub fn heal(current: &str, classes_root: &str) -> bool {
    if !std::path::Path::new(current).exists() {
        return false;
    }
    // (a Win+E command whose exe is gone is pointed here too)
    let win_e = win_e_enabled(classes_root)
        && verb_command(classes_root, &format!(r"{WIN_E_CLSID}\shell\opennewwindow"))
            .is_some_and(|c| {
                let c = c.trim();
                let exe = match c.strip_prefix('"') {
                    Some(rest) => rest.split('"').next().unwrap_or(""),
                    None => c.split(' ').next().unwrap_or(""),
                };
                !std::path::Path::new(exe).exists() || !c.contains("shell:MyComputerFolder")
            })
        && enable_win_e(current, classes_root).is_ok();
    // the older registration (on `Folder`) is written the new way (Stephen's patch)
    let legacy = ours(classes_root, LEGACY[1]) || (ours(classes_root, LEGACY[0]) && !ours(classes_root, r"Directory\shell\open"));
    let no_folder_open = ours(classes_root, r"Directory\shell\open") && !ours(classes_root, LEGACY[0]);
    let main = match registered_exe(classes_root) {
        _ if legacy || no_folder_open => enable(current, classes_root).is_ok(),
        Some(old) if !old.exists() => enable(current, classes_root).is_ok(),
        _ => false,
    };
    main || win_e
}

/// True when the argument should be handed back to Explorer (shell namespaces, non-folders).
pub fn should_forward_to_explorer(arg: &str) -> bool {
    let a = arg.trim().trim_matches('"');
    !a.is_empty() && (a.starts_with("::") || a.starts_with("shell:") || !std::path::Path::new(a).is_dir())
}

/// Explorer opens folders through the same `Folder\shell\open` verb we take over, so an
/// argument we hand to it can come straight back (a server root like `\\nas`, a folder that
/// looked like a file). Forwards are remembered for a few seconds to break such a loop.
fn forward_log() -> std::path::PathBuf {
    std::env::temp_dir().join("rustyfiles-forward.txt")
}

fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis())
}

/// True when `arg` was handed to Explorer within the last few seconds.
pub fn forwarded_recently(arg: &str) -> bool {
    forwarded_within(&forward_log(), arg, now_ms(), 5_000)
}

/// Remembers that `arg` is being handed to Explorer.
pub fn note_forward(arg: &str) {
    note_in(&forward_log(), arg, now_ms());
}

fn forwarded_within(log: &std::path::Path, arg: &str, now: u128, window_ms: u128) -> bool {
    let Ok(text) = std::fs::read_to_string(log) else { return false };
    text.lines().filter_map(|l| l.split_once('\t')).any(|(t, a)| a == arg && t.parse::<u128>().is_ok_and(|t| now.saturating_sub(t) <= window_ms))
}

fn note_in(log: &std::path::Path, arg: &str, now: u128) {
    let old = std::fs::read_to_string(log).unwrap_or_default();
    let mut lines: Vec<&str> = old.lines().filter(|l| !l.is_empty()).collect();
    let keep = lines.len().saturating_sub(7);
    lines.drain(..keep);
    let mut out: String = lines.iter().map(|l| format!("{l}\n")).collect();
    out.push_str(&format!("{now}\t{arg}\n"));
    let _ = std::fs::write(log, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_disable_in_scratch_key() {
        let root = format!(r"Software\rustyfiles-test-{}\Classes", std::process::id());
        enable(r"C:\x\rustyfiles.exe", &root).unwrap();
        assert!(is_enabled(&root));
        // folders and drives open here; Win+E is a switch of its own
        for shell in [r"Directory\shell", r"Drive\shell"] {
            assert_eq!(CURRENT_USER.open(format!(r"{root}\{shell}")).unwrap().get_string("").unwrap(), "open");
            assert_eq!(verb_command(&root, &format!(r"{shell}\open")).unwrap(), r#""C:\x\rustyfiles.exe" "%1""#);
        }
        assert!(!win_e_enabled(&root));
        enable_win_e(r"C:\x\rustyfiles.exe", &root).unwrap();
        assert!(win_e_enabled(&root));
        let k = CURRENT_USER.open(format!(r"{root}\{WIN_E_CLSID}\shell\opennewwindow\command")).unwrap();
        assert_eq!(k.get_string("").unwrap(), "\"C:\\x\\rustyfiles.exe\" shell:MyComputerFolder");
        disable_win_e(&root).unwrap();
        assert!(!win_e_enabled(&root));
        // Windows' own archive handlers stay Explorer's
        assert!(!ARCHIVE_VERBS.iter().any(|v| ours(&root, v)));
        assert!(app_registered(r"C:\x\rustyfiles.exe", &root));
        let fa = CURRENT_USER.open(format!(r"Software\rustyfiles-test-{}\rustyfiles\Capabilities\FileAssociations", std::process::id())).unwrap();
        assert_eq!(fa.get_string(".zip").unwrap(), PROGID);
        // an older registration: its archive verb overrides go
        let base = CURRENT_USER.create(&root).unwrap();
        set_command(&base, &format!(r"{}\command", ARCHIVE_VERBS[1]), r#""C:\x\rustyfiles.exe" "%1""#).unwrap();
        assert!(add_archives(r"C:\x\rustyfiles.exe", &root));
        assert!(!ours(&root, ARCHIVE_VERBS[1]));
        assert!(!add_archives(r"C:\x\rustyfiles.exe", &root)); // nothing left to do
        // an older registration (on Folder, its open verb lost: issue 97) is written the new way
        let _ = base.remove_tree(r"Directory\shell\open");
        set_command(&base, r"Folder\shell\explore\command", r#""C:\x\rustyfiles.exe" "%1""#).unwrap();
        assert!(heal(&std::env::current_exe().unwrap().display().to_string(), &root));
        assert!(is_enabled(&root) && ours(&root, r"Directory\shell\open") && ours(&root, r"Folder\shell\open") && !ours(&root, r"Folder\shell\explore"));
        disable(&root).unwrap();
        assert!(!is_enabled(&root));
        assert!(!ARCHIVE_VERBS.iter().any(|v| ours(&root, v)));
        assert!(!app_registered(r"C:\x\rustyfiles.exe", &root));
        assert!(CURRENT_USER.open(format!(r"{root}\{PROGID}")).is_err());
        // another app's archive verb survives
        set_command(&base, &format!(r"{}\command", ARCHIVE_VERBS[0]), r"C:\7z\7zFM.exe %1").unwrap();
        disable(&root).unwrap();
        assert!(CURRENT_USER.open(format!(r"{root}\{}\command", ARCHIVE_VERBS[0])).is_ok());
        let _ = CURRENT_USER.remove_tree(format!(r"Software\rustyfiles-test-{}", std::process::id()));
        assert!(should_forward_to_explorer("::{26EE0668-A00A-44D7-9371-BEB064C98683}"));
        assert!(!should_forward_to_explorer(r"C:\Windows"));
    }

    /// Another program had the folders (File Pilot): rustyfiles takes them, and gives them back as they were.
    #[test]
    fn what_was_there_comes_back() {
        let root = format!(r"Software\rustyfiles-back-{}\Classes", std::process::id());
        let base = CURRENT_USER.create(&root).unwrap();
        base.create(r"Directory\shell").unwrap().set_string("", "open").unwrap();
        base.create(r"Directory\shell\open\command").unwrap().set_string("", r#""C:\fp\FPilot.exe" "%1""#).unwrap();
        base.create(r"Directory\shell\WizTree\command").unwrap().set_string("", "wiz").unwrap();
        enable(r"C:\x\rustyfiles.exe", &root).unwrap();
        // (a second time keeps the first time's)
        enable(r"C:\x\rustyfiles.exe", &root).unwrap();
        assert!(ours(&root, r"Directory\shell\open"));
        disable(&root).unwrap();
        assert_eq!(verb_command(&root, r"Directory\shell\open").unwrap(), r#""C:\fp\FPilot.exe" "%1""#);
        assert_eq!(CURRENT_USER.open(format!(r"{root}\Directory\shell")).unwrap().get_string("").unwrap(), "open");
        // Drive had nothing: nothing is left
        assert!(verb_command(&root, r"Drive\shell\open").is_none());
        assert!(CURRENT_USER.open(format!(r"{root}\Drive\shell")).unwrap().get_string("").is_err());
        // another program's own verbs are never touched
        assert_eq!(verb_command(&root, r"Directory\shell\WizTree").unwrap(), "wiz");
        let _ = CURRENT_USER.remove_tree(format!(r"Software\rustyfiles-back-{}", std::process::id()));
    }

    /// rustyfiles as the archives' app on its own: its icon, the types' class, and it outlives the default file manager.
    #[test]
    fn archives_on_their_own() {
        let root = format!(r"Software\rustyfiles-arch-{}\Classes", std::process::id());
        register_archives(r"C:\x\rustyfiles.exe", Some(r"C:\cfg\archive.ico"), &root).unwrap();
        assert!(archives_registered(&root));
        assert_eq!(CURRENT_USER.open(format!(r"{root}\{PROGID}\DefaultIcon")).unwrap().get_string("").unwrap(), r"C:\cfg\archive.ico");
        assert_eq!(CURRENT_USER.open(format!(r"{root}\.7z")).unwrap().get_string("").unwrap(), PROGID);
        // the default file manager on and off again: the archive app and its icon stay
        enable(r"C:\x\rustyfiles.exe", &root).unwrap();
        disable(&root).unwrap();
        assert!(archives_registered(&root));
        assert_eq!(CURRENT_USER.open(format!(r"{root}\{PROGID}\DefaultIcon")).unwrap().get_string("").unwrap(), r"C:\cfg\archive.ico");
        unregister_archives(&root);
        assert!(!archives_registered(&root));
        assert!(CURRENT_USER.open(format!(r"{root}\.7z")).unwrap().get_string("").is_err());
        let _ = CURRENT_USER.remove_tree(format!(r"Software\rustyfiles-arch-{}", std::process::id()));
    }

    #[test]
    fn heals_a_missing_exe() {
        let root = format!(r"Software\rustyfiles-heal-{}\Classes", std::process::id());
        let me = std::env::current_exe().unwrap().display().to_string();
        enable(r"C:\yok\rustyfiles.exe", &root).unwrap();
        assert_eq!(registered_exe(&root), Some(std::path::PathBuf::from(r"C:\yok\rustyfiles.exe")));
        // current_exe is a test binary: name it like the app for the "is it ours" check
        let fake = std::env::temp_dir().join(format!("rustyfiles-heal-{}.exe", std::process::id()));
        std::fs::copy(&me, &fake).unwrap();
        assert!(heal(&fake.display().to_string(), &root));
        assert_eq!(registered_exe(&root), Some(fake.clone()));
        assert!(!heal(&fake.display().to_string(), &root)); // already fine
        let _ = CURRENT_USER.remove_tree(format!(r"Software\rustyfiles-heal-{}", std::process::id()));
        let _ = std::fs::remove_file(&fake);
    }

    #[test]
    fn forward_loop_guard() {
        let log = std::env::temp_dir().join(format!("rf-fwd-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&log);
        assert!(!forwarded_within(&log, r"\\nas", 1_000, 5_000));
        note_in(&log, r"\\nas", 1_000);
        assert!(forwarded_within(&log, r"\\nas", 4_000, 5_000));
        assert!(!forwarded_within(&log, r"\\nas", 9_000, 5_000)); // long ago: forward again
        assert!(!forwarded_within(&log, r"\\other", 2_000, 5_000));
        for i in 0..20 {
            note_in(&log, &format!("x{i}"), 2_000 + i);
        }
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 8); // bounded
        let _ = std::fs::remove_file(&log);
    }
}

#[cfg(test)]
mod neo_tests {
    #[test]
    fn the_published_program_is_ours() {
        assert!(super::names_us(r#""C:\Users\u\AppData\Local\ExplorerNeo\current\explorer_neo.exe" "%1""#));
        assert!(super::names_us(r"C:\x\rustyfiles.exe"));
        assert!(!super::names_us(r"C:\Windows\explorer.exe"));
    }
}
