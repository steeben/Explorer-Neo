//! The Backdrop lab (Stephen's patch, Settings > Developer): a window of the backdrop's values, applied live. For Acrylic: how much
//! each part's own colour lies over it, and how dark the whole window is. For Glass: the engine's values (frost, tint, refraction,
//! saturation, the surface wash) for the window, and a wash for each part. The values are copied or saved as JSON, to be handed over.

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::settings::{self, BackdropPref, Settings};
use crate::settings_view::{SliderSpec, hg_focus, slider_dragged, slider_for};
use crate::theme::{self, Palette};

/// The parts of the window that can have a wash of their own: (key in `Settings::glass_areas`, name).
pub const AREAS: [(&str, &str); 7] = [
    ("list", "File list"),
    ("sidebar", "Sidebar"),
    ("tabs", "Tab strip"),
    ("address", "Address bar"),
    ("commandbar", "Command bar"),
    ("bars", "Status bar, panes and bars"),
    ("window", "Window behind everything"),
];

/// The engine's values: (name, read, write).
type Get = fn(&Settings) -> u8;
type Set = fn(&mut Settings, u8);
const ENGINE: [(&str, Get, Set); 5] = [
    ("Frost (blur)", |s| s.hg_frost, |s, v| s.hg_frost = v),
    ("Tint", |s| s.hg_tint, |s, v| s.hg_tint = v),
    ("Refraction (edges)", |s| s.hg_refraction, |s, v| s.hg_refraction = v),
    ("Saturation", |s| s.hg_saturation, |s, v| s.hg_saturation = v),
    ("Surface wash (automatic parts)", |s| s.hg_surface, |s, v| s.hg_surface = v),
];

/// Slider ids of the lab (apart from the Settings page's own sliders).
const ENGINE_ID: usize = 300;
const AREA_ID: usize = 320;

/// The per-part values of the backdrop in use: Acrylic's or Glass's.
type Map = std::collections::BTreeMap<String, u8>;
fn areas_of(s: &Settings, acrylic: bool) -> &Map {
    if acrylic { &s.acrylic_areas } else { &s.glass_areas }
}
fn areas_mut(s: &mut Settings, acrylic: bool) -> &mut Map {
    if acrylic { &mut s.acrylic_areas } else { &mut s.glass_areas }
}

struct Open(Option<AnyWindowHandle>);
impl Global for Open {}

/// Opens the lab, or brings it to the front.
pub fn open(cx: &mut App) {
    if let Some(Some(h)) = cx.try_global::<Open>().map(|o| o.0) {
        if h.update(cx, |_, w, _| w.activate_window()).is_ok() {
            return;
        }
    }
    let bounds = Bounds::centered(None, size(px(560.), px(780.)), cx);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions { title: Some("Backdrop lab".into()), ..Default::default() }),
        window_min_size: Some(size(px(420.), px(400.))),
        ..Default::default()
    };
    match cx.open_window(opts, |w, cx| cx.new(|cx| Lab::new(w, cx))) {
        Ok(h) => cx.set_global(Open(Some(h.into()))),
        Err(e) => log::warn!("glass lab: {e:#}"),
    }
}

struct Lab {
    scroll: ScrollHandle,
    note: Option<String>,
}

impl Lab {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.on_window_should_close(cx, |_, cx| {
            cx.set_global(Open(None));
            true
        });
        Self { scroll: ScrollHandle::new(), note: None }
    }
}

/// The values as JSON, to hand over.
pub fn export(s: &Settings) -> String {
    let areas: serde_json::Map<String, serde_json::Value> = AREAS
        .iter()
        .map(|(k, _)| (k.to_string(), s.glass_areas.get(*k).map_or(serde_json::Value::String("auto".into()), |v| serde_json::json!(v))))
        .collect();
    let acrylic: serde_json::Map<String, serde_json::Value> = AREAS
        .iter()
        .map(|(k, _)| (k.to_string(), s.acrylic_areas.get(*k).map_or(serde_json::Value::String("theme".into()), |v| serde_json::json!(v))))
        .collect();
    let v = serde_json::json!({
        "backdrop": format!("{:?}", s.backdrop),
        "theme": format!("{:?}", s.theme),
        "acrylic_areas": acrylic,
        "engine": {
            "frost": s.hg_frost,
            "tint": s.hg_tint,
            "refraction": s.hg_refraction,
            "saturation": s.hg_saturation,
            "surface": s.hg_surface,
            "freeze_behind": s.hg_freeze_behind,
        },
        "areas": areas,
    });
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

fn small_button(id: &'static str, p: &Palette, label: &str, run: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
    div()
        .id(id)
        .px_3()
        .h(px(30.))
        .flex()
        .items_center()
        .rounded(theme::RADIUS_SM)
        .border_1()
        .border_color(p.border)
        .bg(p.card_bg)
        .text_sm()
        .hover(|s| s.bg(p.hover))
        .child(label.to_string())
        .on_click(move |_, w, cx| run(w, cx))
        .into_any_element()
}

fn heading(p: &Palette, text: &str) -> AnyElement {
    div().pt_4().pb_1().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(text.to_string()).into_any_element()
}

impl Render for Lab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window).matte();
        let s = cx.global::<Settings>().clone();
        let glass = s.backdrop == BackdropPref::Glass;
        let acrylic = s.backdrop == BackdropPref::Acrylic;
        let mut body = v_flex().w_full().px_5().pb_5().gap_1();

        // the backdrop
        body = body.child(heading(&p, "Backdrop of the main windows"));
        let choice = |id: &'static str, label: &'static str, b: BackdropPref| {
            let on = s.backdrop == b;
            div()
                .id(id)
                .px_3()
                .h(px(30.))
                .flex()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .border_1()
                .border_color(if on { p.accent } else { p.border })
                .when(on, |d| d.bg(p.selection))
                .text_sm()
                .hover(|st| st.bg(p.hover))
                .child(label)
                .on_click(move |_, _, cx| settings::update(cx, move |s| s.backdrop = b))
        };
        body = body.child(
            h_flex()
                .gap_2()
                .child(choice("lab-b-mica", "Mica", BackdropPref::Mica))
                .child(choice("lab-b-acrylic", "Acrylic", BackdropPref::Acrylic))
                .child(choice("lab-b-glass", "Glass", BackdropPref::Glass))
                .child(choice("lab-b-solid", "Solid", BackdropPref::Solid)),
        );
        if !glass && !acrylic {
            body = body.child(div().pt_2().text_sm().text_color(p.text_secondary).child("Choose Acrylic or Glass to adjust it here."));
        }

        // the engine (Glass only)
        if glass {
        body = body.child(heading(&p, "Glass (the whole window)"));
        for (i, (name, get, set)) in ENGINE.into_iter().enumerate() {
            let id = ENGINE_ID + i;
            let value = get(&s).min(100);
            let spec = SliderSpec {
                id,
                max: 100,
                big: 10,
                get: std::rc::Rc::new(move |cx| get(cx.global::<Settings>()).min(100)),
                apply: std::rc::Rc::new(move |v, cx| {
                    if get(cx.global::<Settings>()) != v {
                        settings::update_live(cx, |s| set(s, v));
                    }
                }),
                release: None,
            };
            let focus = hg_focus(cx, id);
            let dragging = slider_dragged(cx, id);
            body = body.child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .h(px(36.))
                    .child(div().w(px(200.)).text_sm().child(name))
                    .child(slider_for(spec, &p, value, focus, dragging))
                    .child(div().w(px(36.)).text_sm().text_color(p.text_secondary).child(value.to_string())),
            );
        }
        }

        // the parts
        if glass || acrylic {
        body = body.child(heading(
            &p,
            if acrylic { "Each part (how much of its own colour covers the Acrylic: 0 is clear)" } else { "Each part (how much of it lies over the glass: 0 is clear)" },
        ));
        for (i, (key, name)) in AREAS.into_iter().enumerate() {
            let id = AREA_ID + i;
            let name = if acrylic && key == "window" { "Darkness (whole window)" } else { name };
            let set_value = areas_of(&s, acrylic).get(key).copied();
            let shown = set_value.unwrap_or(50).min(100);
            let spec = SliderSpec {
                id,
                max: 100,
                big: 10,
                get: std::rc::Rc::new(move |cx| areas_of(cx.global::<Settings>(), acrylic).get(key).copied().unwrap_or(50).min(100)),
                apply: std::rc::Rc::new(move |v, cx| {
                    if areas_of(cx.global::<Settings>(), acrylic).get(key) != Some(&v) {
                        settings::update_live(cx, |s| {
                            areas_mut(s, acrylic).insert(key.to_string(), v);
                        });
                    }
                }),
                release: None,
            };
            let focus = hg_focus(cx, id);
            let dragging = slider_dragged(cx, id);
            let auto = div()
                .id(("lab-auto", i))
                .w(px(52.))
                .text_xs()
                .text_color(if set_value.is_none() { p.accent } else { p.text_secondary })
                .hover(|s| s.text_color(p.text))
                .child(match set_value {
                    Some(v) => format!("{v}  ↺"),
                    None => "auto".to_string(),
                })
                .when(set_value.is_some(), |d| {
                    d.on_click(move |_, _, cx| {
                        settings::update_live(cx, |s| {
                            areas_mut(s, acrylic).remove(key);
                        })
                    })
                });
            body = body.child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .h(px(36.))
                    .child(div().w(px(200.)).text_sm().child(name))
                    .child(slider_for(spec, &p, shown, focus, dragging))
                    .child(auto),
            );
        }

        // presets
        body = body.child(heading(&p, "Presets"));
        body = body.child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(small_button("lab-clear", &p, "Everything transparent", move |_, cx| {
                    settings::update(cx, move |s| {
                        for (k, _) in AREAS {
                            areas_mut(s, acrylic).insert(k.to_string(), 0);
                        }
                    })
                }))
                .child(small_button("lab-list", &p, "Main section clearest", move |_, cx| {
                    settings::update(cx, move |s| {
                        let m = areas_mut(s, acrylic);
                        for (k, v) in [("window", 70u8), ("list", 40), ("sidebar", 75), ("tabs", 75), ("address", 75), ("commandbar", 75), ("bars", 75)] {
                            m.insert(k.to_string(), v);
                        }
                    })
                }))
                .child(small_button("lab-auto-all", &p, "All parts automatic", move |_, cx| settings::update(cx, move |s| areas_mut(s, acrylic).clear())))
                .when(glass, |d| d.child(small_button("lab-engine", &p, "Glass values to default", |_, cx| settings::update(cx, |s| s.reset_hyperglass())))),
        );
        }

        // export
        body = body.child(heading(&p, "Export"));
        let me = cx.entity().downgrade();
        let me2 = me.clone();
        body = body.child(
            h_flex()
                .gap_2()
                .items_center()
                .child(small_button("lab-copy", &p, "Copy values", move |_, cx| {
                    let text = export(cx.global::<Settings>());
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    let _ = me.update(cx, |l, cx| {
                        l.note = Some("Copied to the clipboard.".into());
                        cx.notify();
                    });
                }))
                .child(small_button("lab-save", &p, "Save to a file", move |_, cx| {
                    let text = export(cx.global::<Settings>());
                    let note = match crate::settings::app_dir().map(|d| d.join("glass-values.json")) {
                        Some(path) => match std::fs::write(&path, text) {
                            Ok(()) => {
                                let _ = std::process::Command::new("explorer.exe").arg(format!("/select,{}", path.display())).spawn();
                                format!("Saved to {}", path.display())
                            }
                            Err(e) => format!("Not saved: {e}"),
                        },
                        None => "No settings folder".to_string(),
                    };
                    let _ = me2.update(cx, |l, cx| {
                        l.note = Some(note);
                        cx.notify();
                    });
                }))
                .children(self.note.clone().map(|n| div().text_xs().text_color(p.text_secondary).child(n))),
        );
        body = body.child(div().pt_2().text_xs().text_color(p.text_tertiary).child(
            "The backdrop lies behind the whole window; each part decides how much of it shows. Changes apply at once and are kept.",
        ));

        div()
            .id("glass-lab")
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(h_flex().px_5().pt_4().gap_2().items_center().child(Icon::new(L::Sparkles).size(px(18.)).text_color(p.accent)).child(
                div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Backdrop lab"),
            ))
            .child(body)
    }
}
