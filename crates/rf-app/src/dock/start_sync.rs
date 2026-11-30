//! The Start panel's pinned apps follow Windows' own Start pins, both ways (Stephen's patch).
//!
//! The same three-way merge as the sidebar's pins (`explorer_pins.rs`), against the list of the last sync (`start-pins-sync.json`
//! in the config folder): an app pinned or unpinned on either side since then is pinned or unpinned on the other. The order and the
//! folders are the panel's own. Windows' list is exported again only when its store changed (`rf_win::dock::winstart::stamp`), as
//! the export takes about a second. Blocking work: worker threads only.

use rf_win::apps::App;
use rf_win::dock::startpins::{Pin, PinFile, same_id};
use rf_win::dock::winstart;

const STATE_FILE: &str = "start-pins-sync.json";

#[derive(Default, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct State {
    /// The panel's ids after the last sync.
    ours: Vec<String>,
    /// Windows' ids as read after the last sync.
    theirs: Vec<String>,
    /// Windows' store's modified time when `theirs` was read.
    stamp: u64,
}

fn state_path() -> Option<std::path::PathBuf> {
    crate::settings::app_dir().map(|d| d.join(STATE_FILE))
}

fn load_state() -> Option<State> {
    serde_json::from_str(&std::fs::read_to_string(state_path()?).ok()?).ok()
}

fn save_state(s: &State) {
    if let (Some(p), Ok(t)) = (state_path(), serde_json::to_string_pretty(s)) {
        if let Err(e) = std::fs::write(&p, t) {
            log::warn!("start sync: the state was not saved: {e:#}");
        }
    }
}

fn has(list: &[String], id: &str) -> bool {
    list.iter().any(|x| same_id(x, id))
}

/// The merged list of ids: `ours` the panel's, `theirs` Windows', `base` the last sync's (`None`: the first sync, which joins both).
fn merge(ours: &[String], theirs: &[String], base: Option<&[String]>) -> Vec<String> {
    let kept = |id: &String| match base {
        Some(b) if has(b, id) => has(ours, id) && has(theirs, id),
        _ => true,
    };
    let mut r: Vec<String> = Vec::new();
    for id in ours.iter().chain(theirs) {
        if kept(id) && !has(&r, id) {
            r.push(id.clone());
        }
    }
    r
}

/// Brings `file` and Windows' Start in line. Returns the file to use (and saves it when it changed). `force_read`: export Windows'
/// list even when its store looks unchanged.
pub fn sync(file: PinFile, apps: &[App], force_read: bool) -> PinFile {
    let base = load_state();
    let stamp = winstart::stamp();
    let theirs = match &base {
        Some(b) if !force_read && b.stamp == stamp && stamp != 0 => b.theirs.clone(),
        _ => match winstart::pinned(apps) {
            Some(t) => t,
            None => {
                log::warn!("start sync: Windows' Start pins could not be read");
                return file;
            }
        },
    };
    let ours: Vec<String> = file.pins.iter().map(|p| p.id.clone()).collect();
    let result = merge(&ours, &theirs, base.as_ref().map(|b| b.ours.as_slice()));
    let (pin, unpin): (Vec<String>, Vec<String>) =
        (result.iter().filter(|id| !has(&theirs, id)).cloned().collect(), theirs.iter().filter(|id| !has(&result, id)).cloned().collect());
    // only apps that are installed can be pinned in Windows (a pin of the panel whose app is gone stays the panel's alone)
    let pin: Vec<String> = pin.into_iter().filter(|id| apps.iter().any(|a| same_id(&a.id, id))).collect();
    if !pin.is_empty() || !unpin.is_empty() {
        let (p, u) = (pin.clone(), unpin.clone());
        let done = rf_win::sta::call(std::time::Duration::from_secs(20), move || {
            let owner = windows::Win32::Foundation::HWND::default();
            for id in &u {
                if let Err(e) = winstart::set_pinned(owner, id, false) {
                    log::warn!("start sync: {id} was not unpinned in Windows' Start: {e:#}");
                }
            }
            for id in &p {
                if let Err(e) = winstart::set_pinned(owner, id, true) {
                    log::warn!("start sync: {id} was not pinned in Windows' Start: {e:#}");
                }
            }
        });
        if done.is_none() {
            log::warn!("start sync: the shell did not answer in time");
        }
    }
    // the new file: the panel's own entries (with their folders) where they stay, Windows' new ones after them
    let mut next = file.clone();
    next.pins.retain(|p| has(&result, &p.id));
    for id in &result {
        if !next.pins.iter().any(|p| same_id(&p.id, id)) {
            let name = apps.iter().find(|a| same_id(&a.id, id)).map(|a| a.name.clone()).unwrap_or_default();
            next.pins.push(Pin { id: id.clone(), name, folder: None });
        }
    }
    let changed = next != file;
    // Windows' list as it is after the changes (its store's time moved with them)
    let (theirs_after, stamp_after) = if pin.is_empty() && unpin.is_empty() {
        (theirs, stamp)
    } else {
        let s = winstart::stamp();
        (winstart::pinned(apps).unwrap_or_else(|| result.clone()), s)
    };
    let state = State { ours: result, theirs: theirs_after, stamp: stamp_after };
    if base.as_ref() != Some(&state) {
        save_state(&state);
    }
    if changed {
        log::info!("start sync: the panel's pins follow Windows' Start ({} pins)", next.pins.len());
    }
    next
}

/// Whether Windows' Start pins may have changed since the last sync (a cheap look at its store's time).
pub fn windows_changed() -> bool {
    load_state().is_none_or(|b| b.stamp != winstart::stamp())
}

#[cfg(test)]
mod tests {
    use super::merge;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_first_sync_joins_both_lists() {
        assert_eq!(merge(&v(&["A"]), &v(&["B", "a"]), None), v(&["A", "B"]));
    }

    #[test]
    fn changes_on_either_side_reach_the_other() {
        let base = v(&["A", "B", "C"]);
        // the panel dropped A and added X; Windows dropped C and added Y
        assert_eq!(merge(&v(&["B", "C", "X"]), &v(&["A", "B", "Y"]), Some(&base)), v(&["B", "X", "Y"]));
    }

    #[test]
    fn nothing_changed_is_the_panels_order() {
        let base = v(&["A", "B"]);
        assert_eq!(merge(&v(&["B", "A"]), &v(&["A", "B"]), Some(&base)), v(&["B", "A"]));
    }
}
