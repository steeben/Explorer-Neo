//! Which monitor holds the main dock (Stephen's patch): by default Windows' primary monitor; with `dock_main_display` set to "left"
//! or "right", the leftmost or rightmost connected monitor (by position: Windows' device names, `\\.\DISPLAY45`, change number when
//! monitors are reconnected, the arrangement does not). Everything that asks for "the primary monitor" in the dock
//! (`system::primary_monitor`, `monitors::displays`, the taskbar hide's work areas) asks here, so the main dock, with the tray, the
//! network and volume buttons and the notifications, moves to that monitor and the primary one gets a secondary dock.

use std::sync::Mutex;

static CHOSEN: Mutex<String> = Mutex::new(String::new());

/// The setting "hide Explorer's taskbar" (`shell_hide_taskbar`), for placing the docks of the other monitors (see [`secondary_area`]).
static TASKBAR_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_taskbar_hidden(on: bool) {
    TASKBAR_HIDDEN.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Where a secondary monitor's dock stands, given what `monitors::placement_area` made of its work area. With Explorer's taskbar
/// hidden by us, the strip its hidden taskbar still keeps out of a secondary monitor's work area is the dock's place, as on the main
/// monitor: the islands go down to the monitor's bottom edge. (Seen on Stephen's PC: the hidden secondary taskbars kept a 90 px strip,
/// the docks were told another band height, and they stood 90 px above the bottom.) A strip taller than a quarter of the monitor is
/// left alone: that is no taskbar.
pub fn secondary_area(rect: super::layout::Rect, work: super::layout::Rect, placed: super::layout::Rect) -> super::layout::Rect {
    if !TASKBAR_HIDDEN.load(std::sync::atomic::Ordering::Relaxed) || placed != work {
        return placed;
    }
    let below = rect.bottom - work.bottom;
    let sides = work.left == rect.left && work.right == rect.right && work.top == rect.top;
    if sides && below > 0 && below * 4 < rect.height() { super::layout::Rect::new(work.left, work.top, work.right, rect.bottom) } else { placed }
}

/// Sets the choice (`""`: Windows' primary monitor, `"left"`, `"right"`). True when it changed.
pub fn set(choice: &str) -> bool {
    let mut g = CHOSEN.lock().unwrap_or_else(|p| p.into_inner());
    if *g == choice {
        return false;
    }
    *g = choice.to_string();
    true
}

/// The choice, `None` for Windows' primary monitor.
pub fn chosen() -> Option<String> {
    let g = CHOSEN.lock().unwrap_or_else(|p| p.into_inner());
    matches!(g.as_str(), "left" | "right").then(|| g.clone())
}

/// Marks the main dock's monitor as the "primary" one in a list of monitors (each: its left edge and its primary flag). The list is
/// left as Windows gave it when nothing is chosen or there is one monitor.
pub fn apply<T>(list: &mut [T], left: impl Fn(&T) -> i32, primary: impl Fn(&mut T) -> &mut bool) {
    let Some(want) = chosen() else { return };
    if list.len() < 2 {
        return;
    }
    let pick = if want == "left" { list.iter().map(&left).min() } else { list.iter().map(&left).max() };
    let Some(x) = pick else { return };
    let mut done = false;
    for m in list.iter_mut() {
        let is = !done && left(m) == x;
        done |= is;
        *primary(m) = is;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chosen_side_becomes_the_primary_monitor() {
        let three = || vec![(0, true), (-1707, false), (3413, false)];
        set("right");
        let mut l = three();
        apply(&mut l, |m| m.0, |m| &mut m.1);
        assert_eq!(l, vec![(0, false), (-1707, false), (3413, true)]);
        set("left");
        let mut l = three();
        apply(&mut l, |m| m.0, |m| &mut m.1);
        assert_eq!(l, vec![(0, false), (-1707, true), (3413, false)]);
        set("");
        let mut l = three();
        apply(&mut l, |m| m.0, |m| &mut m.1);
        assert_eq!(l, three());
        set("right");
        let mut one = vec![(0, true)];
        apply(&mut one, |m| m.0, |m| &mut m.1);
        assert!(one[0].1);
        set("");
    }
}
