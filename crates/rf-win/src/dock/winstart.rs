//! Windows' own Start menu pins (Stephen's patch): read with `Export-StartLayout` (Windows 11's supported export of the pinned list),
//! changed with the shell's own "Pin to Start" / "Unpin from Start" verbs on the app's `shell:AppsFolder` item. The dock's Start panel
//! keeps its list in step with them (rf-app `dock/start_sync.rs`).

use std::path::PathBuf;

use crate::apps::App;

/// Where Windows keeps the pinned list: a change of its modified time is a change of the pins.
pub fn store() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join(r"Packages\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\LocalState\start2.bin"))
}

/// The store's modified time, as milliseconds since 1970 (0: not there).
pub fn stamp() -> u64 {
    store()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

/// One entry of the exported list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exported {
    /// A Store app's AppUserModelID.
    Packaged(String),
    /// A desktop app's shortcut in a Start menu folder.
    Link(String),
}

/// The entries of `Export-StartLayout`'s JSON, in order.
pub fn parse_export(json: &str) -> Option<Vec<Exported>> {
    let v: serde_json::Value = serde_json::from_str(json.trim_start_matches('\u{feff}')).ok()?;
    let list = v.get("pinnedList")?.as_array()?;
    Some(
        list.iter()
            .filter_map(|e| {
                if let Some(id) = e.get("packagedAppId").and_then(|x| x.as_str()) {
                    return Some(Exported::Packaged(id.to_string()));
                }
                e.get("desktopAppLink").and_then(|x| x.as_str()).map(|l| Exported::Link(l.to_string()))
            })
            .collect(),
    )
}

/// The app of "All apps" an exported entry is: a Store app by its id, a shortcut by its name (the file's name without `.lnk` /
/// `.url` is the name Start shows). `None` when no app matches.
pub fn app_of<'a>(e: &Exported, apps: &'a [App]) -> Option<&'a App> {
    match e {
        Exported::Packaged(id) => apps.iter().find(|a| a.id.eq_ignore_ascii_case(id)),
        Exported::Link(link) => {
            let file = link.rsplit(['\\', '/']).next()?;
            let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
            apps.iter().find(|a| a.name.eq_ignore_ascii_case(stem))
        }
    }
}

/// Windows' pinned apps, as ids of "All apps", in Start's order. `None` when the list could not be exported (it takes about a
/// second: a worker thread).
pub fn pinned(apps: &[App]) -> Option<Vec<String>> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::env::temp_dir().join(format!("rustyfiles-start-{}.json", std::process::id()));
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", "Export-StartLayout -Path $env:RF_START_OUT"])
        .env("RF_START_OUT", &out)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .ok()?;
    let text = std::fs::read_to_string(&out).ok();
    let _ = std::fs::remove_file(&out);
    if !status.success() {
        return None;
    }
    let mut ids: Vec<String> = Vec::new();
    for e in parse_export(&text?)? {
        if let Some(a) = app_of(&e, apps)
            && !ids.iter().any(|i| i.eq_ignore_ascii_case(&a.id))
        {
            ids.push(a.id.clone());
        }
    }
    Some(ids)
}

/// Pins (`true`) or unpins the app with this id in Windows' Start. Call on the shell STA thread.
pub fn set_pinned(owner: windows::Win32::Foundation::HWND, id: &str, pin: bool) -> anyhow::Result<()> {
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName};
    use windows::core::PCWSTR;
    crate::shell::ensure_com();
    let w = crate::wide::wide(format!(r"shell:AppsFolder\{id}"));
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None)? };
    crate::quickaccess::invoke(owner, &item, if pin { "pintostartscreen" } else { "unpinfromstart" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, id: &str) -> App {
        App { name: name.into(), id: id.into() }
    }

    #[test]
    fn the_export_is_read_and_matched_to_all_apps() {
        let json = r#"{"pinnedList":[{"desktopAppLink":"%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Steam\\Steam.lnk"},{"packagedAppId":"microsoft.windowscalculator_8wekyb3d8bbwe!App"},{"desktopAppLink":"%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Steam\\VRChat.url"},{"desktopAppLink":"C:\\x\\Gone.lnk"}]}"#;
        let e = parse_export(json).unwrap();
        assert_eq!(e.len(), 4);
        let apps = vec![app("Steam", r"{7C5A40EF}\Steam\steam.exe"), app("Calculator", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), app("VRChat", "steam://rungameid/438100")];
        let ids: Vec<&str> = e.iter().filter_map(|x| app_of(x, &apps)).map(|a| a.id.as_str()).collect();
        assert_eq!(ids, [r"{7C5A40EF}\Steam\steam.exe", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", "steam://rungameid/438100"]);
    }
}
