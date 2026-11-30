//! The app's motion in one place (Stephen's patch): the durations, the easing curves and the helpers every animated piece of the
//! chrome uses, after Windows 11's Fluent motion (WinUI 3).
//!
//! * TIMES: [`MICRO`] 83 ms (hover, press, selection, opacity alone), [`FAST`] 167 ms (menus, flyouts, tooltips, dropdowns, chevrons),
//!   [`PANE`] 200 ms and [`LARGE`] 250 ms (panes, dialogs, tabs).
//! * CURVES: [`ease_enter`] (0, 0, 0, 1: fast out, slow in) for what comes in, [`ease_exit`] (1, 0, 1, 1) for what leaves,
//!   [`ease_point`] (0.55, 0, 0, 1) for what moves from one place to another; opacity alone is linear.
//! * THE SYSTEM'S SETTING: [`enabled`] is Settings > Appearance > Animations, which follows Windows' own "Animation effects"
//!   (`SPI_GETCLIENTAREAANIMATION`) unless the user chose otherwise. [`sync`] tells the toolkit at every frame of a window, so every
//!   `with_animation` in the app snaps to its end when animations are off; [`Tween`] and [`progress`] ask [`enabled`] themselves.
//! * THE CLOCK: everything is a function of the monotonic clock (`Instant`), never of frames: the same motion at 60, 120 and 240 Hz.
//!   A frame is asked for only while something moves ([`Tween::running`], [`progress`] below 1), then the window is idle again.
//! * NEVER: rows of a file list as they scroll (the one stagger is [`ListEntrance`], once, when a folder is navigated to), anything
//!   that waits for an animation before it takes input. A motion that is
//!   under way is retargeted from where it is ([`Tween::aim`]) or dropped; nothing queues behind it.

// (the whole set of Fluent's tokens is here, also the ones nothing uses yet)
#![allow(dead_code)]

use std::time::{Duration, Instant};

use gpui_kit::*;

/// Hover, press, selection highlights, opacity alone.
pub const MICRO: Duration = Duration::from_millis(83);
/// Menus, flyouts, tooltips, dropdowns, a tree's chevron.
pub const FAST: Duration = Duration::from_millis(167);
/// A pane that slides, a tab that opens or closes.
pub const PANE: Duration = Duration::from_millis(200);
/// Dialogs and other large surfaces.
pub const LARGE: Duration = Duration::from_millis(250);

/// A dialog or a toast that leaves: a quick fade, so that it does not pop out (and never in the way: what is under it takes the
/// pointer and the keyboard from the first moment).
pub const EXIT: Duration = Duration::from_millis(110);

/// A folder's rows coming in after a navigation (`ListEntrance`).
pub const LIST_IN: Duration = Duration::from_millis(226);
/// The delay between two rows of that entrance: 10 ms up to 20 rows, down to 5 ms at 50 rows and more.
pub const LIST_STAGGER_MS: (f32, f32) = (10.0, 5.0);
/// From this row on, rows come in all at the delay of this one: a large folder never waits for its rows.
pub const LIST_STAGGER_CAP: usize = 50;

/// A thumbnail that has just been made, coming in over its tile's placeholder (`thumb_reveal`).
pub const THUMB_IN: Duration = Duration::from_millis(250);
/// The placeholder under it fading out.
pub const THUMB_PLACEHOLDER_OUT: Duration = Duration::from_millis(213);
/// The scale the thumbnail starts at.
pub const THUMB_FROM_SCALE: f32 = 0.92;
/// A thumbnail that came quicker than this (from memory or from the disk's cache) is simply there: no reveal.
pub const THUMB_INSTANT: Duration = Duration::from_millis(24);
/// One sweep of the shimmer over a placeholder whose thumbnail is being made.
pub const SHIMMER: Duration = Duration::from_millis(1200);

/// How far a flyout travels as it fades in (logical px), from the side of what opened it.
pub const DROP: f32 = 6.0;

/// Whether animations play: the setting, which follows Windows' own unless the user chose (see the module's words).
pub fn enabled() -> bool {
    crate::settings::animations()
}

/// Tells the toolkit whether animations play (a comparison when nothing changed). Called at every frame of a main window.
pub fn sync(cx: &mut App) {
    cx.set_reduce_motion(!enabled());
}

/// A point of the cubic Bézier easing curve (0,0) (x1,y1) (x2,y2) (1,1): the value at time `x` (both 0..=1).
pub fn bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.0 || x >= 1.0 {
        return x;
    }
    let axis = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    // the curve's parameter for this time: bisection (x is monotonic in t for control points within 0..=1), 16 steps are below a
    // thousandth of a pixel for any length the app animates
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..16 {
        let mid = (lo + hi) / 2.0;
        if axis(x1, x2, mid) < x { lo = mid } else { hi = mid }
    }
    axis(y1, y2, (lo + hi) / 2.0)
}

/// Entering, invoking: fast out, slow in.
pub fn ease_enter(t: f32) -> f32 {
    bezier(0.0, 0.0, 0.0, 1.0, t)
}

/// Leaving, dismissing: slow out, fast in.
pub fn ease_exit(t: f32) -> f32 {
    bezier(1.0, 0.0, 1.0, 1.0, t)
}

/// From one place to another (a selection pill, a sliding pane, a tab's width).
pub fn ease_point(t: f32) -> f32 {
    bezier(0.55, 0.0, 0.0, 1.0, t)
}

/// Draws the view `cx` belongs to again and again for `d` (about every 8 ms, the screen takes what it can), from a task of its own:
/// a frame asked for from inside a draw (`request_animation_frame`, `notify`) did not always come in the main window, and the
/// sidebar's tree and headings stood still until the pointer moved (Stephen's report). `slot` keeps the task; a new call replaces it.
pub fn drive<T: 'static>(slot: &mut Option<Task<()>>, d: Duration, cx: &mut Context<T>) {
    if !enabled() {
        *slot = None;
        return;
    }
    let until = Instant::now() + d + Duration::from_millis(20);
    *slot = Some(cx.spawn(async move |this, cx| {
        while Instant::now() < until {
            cx.background_executor().timer(Duration::from_millis(8)).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        }
    }));
}

/// The toolkit's animation for something that comes in.
pub fn enter(d: Duration) -> Animation {
    Animation::new(d).with_easing(ease_enter)
}

/// The toolkit's animation for something that leaves.
pub fn exit(d: Duration) -> Animation {
    Animation::new(d).with_easing(ease_exit)
}

/// The toolkit's animation for something that moves or changes size.
pub fn point(d: Duration) -> Animation {
    Animation::new(d).with_easing(ease_point)
}

/// The toolkit's animation for opacity alone (linear, [`MICRO`]).
pub fn fade() -> Animation {
    Animation::new(MICRO)
}

/// How far along something that began at `since` is, eased by `curve`: 1.0 when it is over or animations are off. The caller asks
/// for a frame while this is below 1.
pub fn progress(since: Instant, d: Duration, curve: fn(f32) -> f32) -> f32 {
    if !enabled() {
        return 1.0;
    }
    let t = since.elapsed().as_secs_f32() / d.as_secs_f32().max(0.001);
    if t >= 1.0 { 1.0 } else { curve(t) }
}

/// The rows of a folder that was navigated to, dropping in one after another (Stephen's patch, after WinUI's list entrance): each
/// row (in the grid, each row of tiles) waits its turn, then fades in linearly over [`LIST_IN`] while it comes down [`DROP`] px on
/// [`ease_enter`]. Only the rows on screen when the folder came are part of it: a row scrolled in later is simply there.
#[derive(Clone, Copy, Debug)]
pub struct ListEntrance {
    since: Instant,
    /// The first row on screen when the folder came, and how many rows the list has (they set the delay between rows).
    first: usize,
    count: usize,
    /// The rows on screen then (the first and the one after the last): only they come in.
    shown: (usize, usize),
}

impl ListEntrance {
    pub fn new(first: usize, last: usize, count: usize) -> ListEntrance {
        ListEntrance { since: Instant::now(), first, count, shown: (first, last) }
    }

    /// The delay between two rows for a list of `count` rows (ms).
    pub fn stagger_ms(count: usize) -> f32 {
        let t = (count.saturating_sub(20) as f32 / (LIST_STAGGER_CAP - 20) as f32).clamp(0.0, 1.0);
        LIST_STAGGER_MS.0 + (LIST_STAGGER_MS.1 - LIST_STAGGER_MS.0) * t
    }

    /// When the row `row` begins to come in (after the start).
    pub fn delay(&self, row: usize) -> Duration {
        let ix = row.saturating_sub(self.first).min(LIST_STAGGER_CAP);
        Duration::from_secs_f32(ix as f32 * Self::stagger_ms(self.count) / 1000.0)
    }

    /// The row's (opacity, offset in px) now; `None` when it stands as it is (it is not part of the entrance, or its part is over).
    pub fn row(&self, row: usize) -> Option<(f32, f32)> {
        if !enabled() || row < self.shown.0 || row >= self.shown.1 {
            return None;
        }
        let d = self.delay(row);
        let el = self.since.elapsed();
        if el >= d + LIST_IN {
            return None;
        }
        let t = el.saturating_sub(d).as_secs_f32() / LIST_IN.as_secs_f32();
        Some((t, -DROP * (1.0 - ease_enter(t))))
    }

    /// More rows of the folder came while the list stands where it stood (a listing that arrives in parts): they are part of it.
    pub fn grow(&mut self, first: usize, last: usize, count: usize) {
        if first == self.first && last > self.shown.1 {
            self.shown.1 = last;
            self.count = count;
        }
    }

    /// Whether some row is still coming in (frames are asked for meanwhile, and only then).
    pub fn running(&self) -> bool {
        enabled() && self.since.elapsed() < self.delay(self.shown.1.saturating_sub(1)) + LIST_IN
    }
}

/// A thumbnail revealed at `at`: (its opacity, linear; its scale, 0.92 to 1 on [`ease_enter`]; the placeholder's opacity under it),
/// or `None` when it simply stands (over, never revealed, or animations off).
pub fn thumb_reveal(at: Option<Instant>) -> Option<(f32, f32, f32)> {
    let el = at?.elapsed();
    if !enabled() || el >= THUMB_IN {
        return None;
    }
    let t = el.as_secs_f32() / THUMB_IN.as_secs_f32();
    let under = 1.0 - (el.as_secs_f32() / THUMB_PLACEHOLDER_OUT.as_secs_f32()).min(1.0);
    Some((t, THUMB_FROM_SCALE + (1.0 - THUMB_FROM_SCALE) * ease_enter(t), under))
}

/// A value on its way from one number to another (a width, a place, an angle), on the monotonic clock. Aimed anew at any moment, it
/// goes on from where it is: nothing waits for it to finish.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tween {
    from: f32,
    to: f32,
    since: Option<Instant>,
    dur: Duration,
}

impl Tween {
    /// At rest at `to`.
    pub fn at(to: f32, dur: Duration) -> Tween {
        Tween { from: to, to, since: None, dur }
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    /// The value now (the point-to-point curve).
    pub fn value(&self) -> f32 {
        match self.since {
            Some(s) if enabled() => {
                let t = s.elapsed().as_secs_f32() / self.dur.as_secs_f32().max(0.001);
                if t >= 1.0 { self.to } else { self.from + (self.to - self.from) * ease_point(t) }
            }
            _ => self.to,
        }
    }

    /// Still on its way (a frame has to be asked for).
    pub fn running(&self) -> bool {
        enabled() && self.since.is_some_and(|s| s.elapsed() < self.dur)
    }

    /// Aims at `to` from where the value is now; returns the value now.
    pub fn aim(&mut self, to: f32) -> f32 {
        if (to - self.to).abs() > 0.01 {
            self.from = self.value();
            self.to = to;
            self.since = Some(Instant::now());
        }
        self.value()
    }

    /// Puts it at `to` at once.
    pub fn jump(&mut self, to: f32) {
        self.from = to;
        self.to = to;
        self.since = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{FAST, LARGE, LIST_STAGGER_CAP, ListEntrance, MICRO, PANE, Tween, ease_enter, ease_exit, ease_point};

    #[test]
    fn a_thumbnail_that_was_never_revealed_or_long_ago_simply_stands() {
        assert!(super::thumb_reveal(None).is_none());
        let long_ago = std::time::Instant::now() - std::time::Duration::from_secs(1);
        assert!(super::thumb_reveal(Some(long_ago)).is_none());
    }

    #[test]
    fn the_list_entrance_staggers_less_in_a_long_list_and_stops_at_the_cap() {
        assert_eq!(ListEntrance::stagger_ms(5), 10.0);
        assert_eq!(ListEntrance::stagger_ms(20), 10.0);
        assert!((ListEntrance::stagger_ms(35) - 7.5).abs() < 1e-4);
        assert_eq!(ListEntrance::stagger_ms(50), 5.0);
        assert_eq!(ListEntrance::stagger_ms(5000), 5.0);
        let e = ListEntrance::new(3, 200, 200);
        // delays count from the first row on screen; past the cap every row has the cap's delay
        assert_eq!(e.delay(3).as_millis(), 0);
        assert_eq!(e.delay(4).as_millis(), 5);
        assert_eq!(e.delay(3 + LIST_STAGGER_CAP), e.delay(3 + LIST_STAGGER_CAP + 40));
    }

    #[test]
    fn the_curves_start_at_zero_end_at_one_and_lean_the_right_way() {
        for f in [ease_enter as fn(f32) -> f32, ease_exit, ease_point] {
            assert_eq!(f(0.0), 0.0);
            assert_eq!(f(1.0), 1.0);
            let mut last = 0.0;
            for i in 1..=20 {
                let v = f(i as f32 / 20.0);
                assert!(v >= last - 1e-4, "monotonic");
                last = v;
            }
        }
        // fast out, slow in: most of the way after a quarter of the time; slow out, fast in: hardly begun
        assert!(ease_enter(0.25) > 0.6, "{}", ease_enter(0.25));
        assert!(ease_exit(0.25) < 0.1, "{}", ease_exit(0.25));
        // the point-to-point curve starts slowly and has done most of its way a little past the middle
        assert!(ease_point(0.2) < 0.15 && ease_point(0.6) > 0.8, "{} {}", ease_point(0.2), ease_point(0.6));
    }

    #[test]
    fn the_times_are_fluents() {
        assert_eq!((MICRO.as_millis(), FAST.as_millis(), PANE.as_millis(), LARGE.as_millis()), (83, 167, 200, 250));
    }

    #[test]
    fn a_tween_at_rest_is_at_its_target_and_asks_for_no_frame() {
        let mut t = Tween::at(10.0, FAST);
        assert_eq!(t.value(), 10.0);
        assert!(!t.running());
        t.jump(4.0);
        assert_eq!((t.value(), t.target()), (4.0, 4.0));
        assert!(!t.running());
    }
}
