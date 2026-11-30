//! The sidebar's pins follow File Explorer's Quick Access pins, both ways (Stephen's patch).
//!
//! A three-way merge against the list of the last sync (`quickaccess-sync.json` in the config folder): a folder pinned or unpinned
//! on either side since then is pinned or unpinned on the other. Explorer appends new pins at its end and cannot be reordered from
//! here, so the order is the sidebar's own; only when the sidebar's list did not change and Explorer's order did is Explorer's taken.
//! The first sync (no file yet) takes Explorer's pins when the sidebar still has its default ones, else both lists together.

use gpui_kit::{App, AppContext};
use rf_win::quickaccess;
use std::path::PathBuf;

const STATE_FILE: &str = "quickaccess-sync.json";

#[derive(Default, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct State {
    /// The sidebar's list after the last sync.
    ours: Vec<PathBuf>,
    /// Explorer's list as read after the last sync (its order may differ from `ours`).
    theirs: Vec<PathBuf>,
}

fn state_path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join(STATE_FILE))
}

fn load_state() -> Option<State> {
    serde_json::from_str(&std::fs::read_to_string(state_path()?).ok()?).ok()
}

fn save_state(s: &State) {
    if let (Some(p), Ok(t)) = (state_path(), serde_json::to_string_pretty(s)) {
        if let Err(e) = std::fs::write(&p, t) {
            log::warn!("explorer pins: the sync state was not saved: {e:#}");
        }
    }
}

/// What a sync decides: the sidebar's new list (when it changes) and the folders to pin and unpin in Explorer.
#[derive(Debug, PartialEq)]
struct Plan {
    ours: Option<Vec<PathBuf>>,
    pin: Vec<PathBuf>,
    unpin: Vec<PathBuf>,
    result: Vec<PathBuf>,
}

fn contains(list: &[PathBuf], p: &PathBuf) -> bool {
    list.iter().any(|q| quickaccess::same(q, p))
}

fn same_list(a: &[PathBuf], b: &[PathBuf]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| quickaccess::same(x, y))
}

/// `ours`: the sidebar's pins (`None` = its defaults); `theirs`: Explorer's; `base`: the last sync, if any.
fn plan(ours: Option<&[PathBuf]>, theirs: &[PathBuf], base: Option<&State>) -> Plan {
    let result: Vec<PathBuf> = match (base, ours) {
        // first sync: Explorer's pins replace the defaults; a list of the user's own is joined with Explorer's
        (None, None) => theirs.to_vec(),
        (None, Some(o)) => {
            let mut r = o.to_vec();
            r.extend(theirs.iter().filter(|p| !contains(o, p)).cloned());
            r
        }
        (Some(b), ours) => {
            let ours: Vec<PathBuf> = ours.map(|o| o.to_vec()).unwrap_or_else(|| b.ours.clone());
            let kept = |p: &PathBuf| {
                let in_base = contains(&b.ours, p);
                // a folder in the last sync stays only if neither side dropped it; a new one stays if either side added it
                if in_base { contains(&ours, p) && contains(theirs, p) } else { true }
            };
            let ours_changed = !same_list(&ours, &b.ours);
            let theirs_changed = !same_list(theirs, &b.theirs);
            let (first, second) = if !ours_changed && theirs_changed { (theirs, ours.as_slice()) } else { (ours.as_slice(), theirs) };
            let mut r: Vec<PathBuf> = Vec::new();
            for p in first.iter().chain(second) {
                if kept(p) && !contains(&r, p) {
                    r.push(p.clone());
                }
            }
            r
        }
    };
    let ours_now: Option<&[PathBuf]> = ours;
    let changed_ours = match ours_now {
        Some(o) => !same_list(o, &result),
        None => true,
    };
    Plan {
        ours: changed_ours.then(|| result.clone()),
        pin: result.iter().filter(|p| !contains(theirs, p)).cloned().collect(),
        unpin: theirs.iter().filter(|p| !contains(&result, p)).cloned().collect(),
        result,
    }
}

struct Sync {
    /// The sidebar's list as this module last saw or set it: a change of the setting to anything else is the user's.
    seen: Option<Vec<PathBuf>>,
    running: bool,
    again: bool,
}

/// Starts the sync: now, whenever the sidebar's pins change, and whenever Explorer's jump list is written.
pub fn start(cx: &mut App) {
    let state = std::rc::Rc::new(std::cell::RefCell::new(Sync { seen: cx.global::<crate::settings::Settings>().pinned.clone(), running: false, again: false }));
    {
        let state = state.clone();
        cx.observe_global::<crate::settings::Settings>(move |cx| {
            let now = cx.global::<crate::settings::Settings>().pinned.clone();
            if now != state.borrow().seen {
                state.borrow_mut().seen = now;
                run(state.clone(), cx);
            }
        })
        .detach();
    }
    // Explorer's file: the folder holds every app's jump list, so only a new modified time of Explorer's own is a change
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    let watch = quickaccess::watch_dir().and_then(|d| {
        rf_win::watch::watch_dir(&d, std::time::Duration::from_millis(800), move || {
            let _ = tx.unbounded_send(());
        })
        .map_err(|e| log::warn!("explorer pins: Explorer's pins cannot be watched: {e:#}"))
        .ok()
    });
    let modified = || quickaccess::file().and_then(|f| std::fs::metadata(f).ok()).and_then(|m| m.modified().ok());
    {
        let state = state.clone();
        cx.spawn(async move |cx| {
            use futures::StreamExt;
            let _watch = watch;
            let mut last = modified();
            while rx.next().await.is_some() {
                while rx.try_recv().is_ok() {}
                let now = modified();
                if now != last {
                    last = now;
                    let state = state.clone();
                    cx.update(|cx| run(state, cx));
                }
            }
        })
        .detach();
    }
    run(state, cx);
}

fn run(state: std::rc::Rc<std::cell::RefCell<Sync>>, cx: &mut App) {
    {
        let mut s = state.borrow_mut();
        if s.running {
            s.again = true;
            return;
        }
        s.running = true;
        s.again = false;
    }
    let ours = cx.global::<crate::settings::Settings>().pinned.clone();
    cx.spawn(async move |cx| {
        let work = cx.background_spawn(async move {
            // (a read caught in the middle of Explorer's write: a moment later)
            let mut theirs = quickaccess::pinned();
            for _ in 0..3 {
                if theirs.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
                theirs = quickaccess::pinned();
            }
            let Some(theirs) = theirs else {
                log::warn!("explorer pins: Explorer's pins could not be read");
                return None;
            };
            let base = load_state();
            let p = plan(ours.as_deref(), &theirs, base.as_ref());
            if !p.pin.is_empty() || !p.unpin.is_empty() {
                let (pin, unpin) = (p.pin.clone(), p.unpin.clone());
                let done = rf_win::sta::call(std::time::Duration::from_secs(20), move || {
                    let owner = windows::Win32::Foundation::HWND::default();
                    for d in &unpin {
                        if let Err(e) = quickaccess::unpin(owner, d) {
                            log::warn!("explorer pins: {} was not unpinned in Explorer: {e:#}", d.display());
                        }
                    }
                    for d in &pin {
                        if let Err(e) = quickaccess::pin(owner, d) {
                            log::warn!("explorer pins: {} was not pinned in Explorer: {e:#}", d.display());
                        }
                    }
                });
                if done.is_none() {
                    log::warn!("explorer pins: the shell did not answer in time");
                }
            }
            // Explorer's list as it is now (with its own order of what was just pinned), for the next comparison
            let theirs_after = quickaccess::pinned().unwrap_or_else(|| p.result.clone());
            let next = State { ours: p.result.clone(), theirs: theirs_after };
            if base.as_ref() != Some(&next) {
                save_state(&next);
            }
            Some(p.ours)
        });
        let new_ours = work.await;
        let _ = cx.update(|cx| {
            if let Some(Some(list)) = new_ours {
                state.borrow_mut().seen = Some(list.clone());
                crate::settings::update(cx, move |s| s.pinned = Some(list));
            }
            let again = {
                let mut s = state.borrow_mut();
                s.running = false;
                s.again
            };
            if again {
                run(state, cx);
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(xs: &[&str]) -> Vec<PathBuf> {
        xs.iter().map(PathBuf::from).collect()
    }
    fn st(ours: &[&str], theirs: &[&str]) -> State {
        State { ours: v(ours), theirs: v(theirs) }
    }

    #[test]
    fn the_first_sync_takes_explorers_pins_over_the_defaults() {
        let p = plan(None, &v(&[r"C:\A", r"C:\B"]), None);
        assert_eq!(p.ours, Some(v(&[r"C:\A", r"C:\B"])));
        assert!(p.pin.is_empty() && p.unpin.is_empty());
    }

    #[test]
    fn the_first_sync_joins_a_list_of_the_users_own_with_explorers() {
        let p = plan(Some(&v(&[r"C:\X", r"C:\A"])), &v(&[r"c:\a\", r"C:\B"]), None);
        assert_eq!(p.result, v(&[r"C:\X", r"C:\A", r"C:\B"]));
        assert_eq!(p.pin, v(&[r"C:\X"]));
        assert!(p.unpin.is_empty());
    }

    #[test]
    fn a_pin_added_in_the_sidebar_is_pinned_in_explorer() {
        let base = st(&["A", "B"], &["A", "B"]);
        let p = plan(Some(&v(&["A", "X", "B"])), &v(&["A", "B"]), Some(&base));
        assert_eq!(p.ours, None);
        assert_eq!(p.pin, v(&["X"]));
    }

    #[test]
    fn explorer_putting_the_new_pin_at_its_end_does_not_reorder_the_sidebar() {
        let base = st(&["A", "X", "B"], &["A", "B", "X"]);
        let p = plan(Some(&v(&["A", "X", "B"])), &v(&["A", "B", "X"]), Some(&base));
        assert_eq!(p.ours, None);
        assert!(p.pin.is_empty() && p.unpin.is_empty());
    }

    #[test]
    fn a_pin_removed_in_the_sidebar_is_unpinned_in_explorer() {
        let base = st(&["A", "B"], &["A", "B"]);
        let p = plan(Some(&v(&["B"])), &v(&["A", "B"]), Some(&base));
        assert_eq!(p.unpin, v(&["A"]));
        assert_eq!(p.ours, None);
    }

    #[test]
    fn explorers_changes_come_into_the_sidebar() {
        let base = st(&["A", "B"], &["A", "B"]);
        let p = plan(Some(&v(&["A", "B"])), &v(&["B", "C"]), Some(&base));
        assert_eq!(p.ours, Some(v(&["B", "C"])));
        assert!(p.pin.is_empty() && p.unpin.is_empty());
    }

    #[test]
    fn changes_on_both_sides_are_both_kept() {
        let base = st(&["A", "B", "C"], &["A", "B", "C"]);
        // the sidebar dropped A and added X; Explorer dropped C and added Y
        let p = plan(Some(&v(&["B", "C", "X"])), &v(&["A", "B", "Y"]), Some(&base));
        assert_eq!(p.result, v(&["B", "X", "Y"]));
        assert_eq!(p.pin, v(&["X"]));
        assert_eq!(p.unpin, v(&["A"]));
    }
}
