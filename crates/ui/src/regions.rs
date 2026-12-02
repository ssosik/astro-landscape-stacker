//! The regions of a stacked image (M3): list, create (from the sky matte, its inverse, empty or
//! the whole image), rename, recolour, delete, and how they are drawn over the viewer.

use std::collections::HashSet;

use api::{MaskView, NewRegion, Project, RegionKind, RegionPatch, RegionSource, Stroke};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api as http;
use crate::viewer::{Overlay, Paint, StrokeDone};

/// How regions are drawn over the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Draw {
    Off,
    Tint,
    Outline,
    /// Only the selected region; everything else darkened.
    Solo,
}

impl Draw {
    const ALL: [Draw; 4] = [Draw::Tint, Draw::Outline, Draw::Solo, Draw::Off];

    fn label(self) -> &'static str {
        match self {
            Draw::Off => "Hidden",
            Draw::Tint => "Tint",
            Draw::Outline => "Outline",
            Draw::Solo => "Solo",
        }
    }
}

/// What dragging in the viewer does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    Pan,
    Add,
    Subtract,
}

#[component]
pub fn RegionsPanel(
    pid: String,
    project: RwSignal<Option<Project>>,
    error: RwSignal<Option<String>>,
    overlays: RwSignal<Vec<Overlay>>,
    /// Set here when a brush tool is chosen; the viewer paints with it.
    paint: RwSignal<Option<Paint>>,
    /// Finished strokes from the viewer, applied here to the selected region.
    strokes: RwSignal<Option<StrokeDone>>,
) -> impl IntoView {
    let show = RwSignal::new(Draw::Tint);
    let hidden = RwSignal::new(HashSet::<String>::new());
    let selected = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let regions =
        Memo::new(move |_| project.with(|p| p.as_ref().map(|p| p.regions.clone()).unwrap_or_default()));

    // what the viewer draws
    Effect::new(move |_| {
        let rs = regions.get();
        let (mode, hid, sel) = (show.get(), hidden.get(), selected.get());
        let o: Vec<Overlay> = match mode {
            Draw::Off => Vec::new(),
            Draw::Solo => rs
                .iter()
                .filter(|r| Some(&r.id) == sel.as_ref())
                .map(|r| Overlay {
                    rid: r.id.clone(),
                    color: "#000000".into(),
                    opacity: 0.8,
                    view: MaskView::Outside,
                    version: r.version,
                })
                .collect(),
            Draw::Tint | Draw::Outline => rs
                .iter()
                .filter(|r| !hid.contains(&r.id))
                .map(|r| Overlay {
                    rid: r.id.clone(),
                    color: r.color.clone(),
                    opacity: if mode == Draw::Tint { 0.45 } else { 1.0 },
                    view: if mode == Draw::Tint { MaskView::Inside } else { MaskView::Edge },
                    version: r.version,
                })
                .collect(),
        };
        overlays.set(o);
    });
    // keep a valid selection: the first region when none (or a deleted one) is selected
    Effect::new(move |_| {
        let rs = regions.get();
        let sel = selected.get_untracked();
        if sel.as_ref().is_none_or(|s| !rs.iter().any(|r| &r.id == s)) {
            selected.set(rs.first().map(|r| r.id.clone()));
        }
    });

    let base = format!("/api/projects/{pid}/regions");
    // run a request that answers with the project
    let apply = move |fut: std::pin::Pin<Box<dyn std::future::Future<Output = http::Res<Project>>>>| {
        busy.set(true);
        spawn_local(async move {
            match fut.await {
                Ok(p) => {
                    project.try_set(Some(p));
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
            busy.try_set(false);
        });
    };

    // the brush: paints on the selected region
    let tool = RwSignal::new(Tool::Pan);
    let size = RwSignal::new(30.0f64);
    let snap = RwSignal::new(true);
    let tolerance = RwSignal::new(0.10f32);
    Effect::new(move |_| {
        let has = selected.with(Option::is_some);
        paint.set(match tool.get() {
            Tool::Add if has => Some(Paint { add: true, radius: size.get(), color: "#ffffff" }),
            Tool::Subtract if has => Some(Paint { add: false, radius: size.get(), color: "#ff6060" }),
            _ => None,
        });
    });
    on_cleanup(move || {
        paint.try_set(None);
    });
    {
        let base = base.clone();
        Effect::new(move |_| {
            let Some(s) = strokes.get() else { return };
            strokes.set(None);
            let Some(rid) = selected.get_untracked() else { return };
            let req = Stroke {
                add: s.add,
                radius: s.radius,
                snap: snap.get_untracked(),
                tolerance: tolerance.get_untracked(),
                points: s.points,
            };
            let url = format!("{base}/{rid}/strokes");
            spawn_local(async move {
                match http::post_json::<_, Project>(&url, &req).await {
                    Ok(p) => {
                        project.try_set(Some(p));
                    }
                    Err(e) => {
                        error.try_set(Some(e));
                    }
                }
            });
        });
    }
    let selected_region = Memo::new(move |_| {
        let sel = selected.get();
        regions.with(|rs| rs.iter().find(|r| Some(&r.id) == sel.as_ref()).cloned())
    });
    let undo = {
        let base = base.clone();
        move |_: ()| {
            let Some(rid) = selected.get_untracked() else { return };
            let url = format!("{base}/{rid}/undo");
            apply(Box::pin(async move { http::post_empty::<Project>(&url).await }));
        }
    };

    // keys: Cmd/Ctrl+Z undoes, [ and ] change the brush size (not while typing in a field)
    {
        let undo = undo.clone();
        let keys = window_event_listener(leptos::ev::keydown, move |ev: leptos::ev::KeyboardEvent| {
            let typing = ev
                .target()
                .and_then(|t| wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlInputElement>(t).ok())
                .is_some_and(|i| i.type_() == "text");
            if typing {
                return;
            }
            match ev.key().as_str() {
                "z" | "Z" if (ev.meta_key() || ev.ctrl_key()) && !ev.shift_key() => {
                    ev.prevent_default();
                    undo(());
                }
                "[" => size.update(|s| *s = (*s / 1.25).max(4.0)),
                "]" => size.update(|s| *s = (*s * 1.25).min(150.0)),
                _ => {}
            }
        });
        on_cleanup(move || keys.remove());
    }

    // the new-region form
    let name = RwSignal::new(String::new());
    let kind = RwSignal::new(RegionKind::Sky);
    let from = RwSignal::new(RegionSource::Detect);
    let add = {
        let base = base.clone();
        move |ev: leptos::ev::SubmitEvent| {
            ev.prevent_default();
            let k = kind.get_untracked();
            let n = name.get_untracked();
            let req = NewRegion {
                name: if n.trim().is_empty() { k.label().to_string() } else { n },
                kind: k,
                color: None,
                from: from.get_untracked(),
            };
            let url = base.clone();
            name.set(String::new());
            apply(Box::pin(async move { http::post_json::<_, Project>(&url, &req).await }));
        }
    };
    // choosing a kind suggests where it starts from
    let pick_kind = move |k: RegionKind| {
        kind.set(k);
        from.set(if k.detectable() { RegionSource::Detect } else { RegionSource::Empty });
    };

    let row_base = base.clone();
    view! {
        <div class="regions">
            <div class="row brush-tools">
                <span class="muted small">"Brush:"</span>
                {[(Tool::Pan, "Pan", "Drag moves the image"), (Tool::Add, "Paint +", "Add to the selected region (Shift+drag pans)"),
                  (Tool::Subtract, "Paint −", "Remove from the selected region (Shift+drag pans)")]
                    .into_iter().map(|(t, l, title)| view! {
                        <button class:active=move || tool.get() == t title=title on:click=move |_| tool.set(t)>{l}</button>
                    }).collect_view()}
                <label class="small" title="Brush radius on screen">"Size "
                    <input type="range" min="4" max="150" prop:value=move || size.get().to_string()
                        on:input=move |ev| size.set(event_target_value(&ev).parse().unwrap_or(30.0))/>
                </label>
                <label class="small" title="Only take pixels like the ones under the brush's centre, and follow the image's edges">
                    <input type="checkbox" prop:checked=move || snap.get() on:change=move |ev| snap.set(event_target_checked(&ev))/>
                    " Snap to edges"
                </label>
                <label class="small" title="How different a colour may be from the one under the brush's centre">"Tolerance "
                    <input type="range" min="2" max="40" prop:value=move || ((tolerance.get() * 100.0).round()).to_string()
                        disabled=move || !snap.get()
                        on:input=move |ev| tolerance.set(event_target_value(&ev).parse::<f32>().unwrap_or(10.0) / 100.0)/>
                </label>
                <button on:click={let undo = undo.clone(); move |_| undo(())} disabled=move || busy.get() || selected_region.with(|r| r.as_ref().is_none_or(|r| r.strokes == 0))
                    title="Take back the selected region's last stroke">
                    {move || match selected_region.get() {
                        Some(r) if r.strokes > 0 => format!("Undo ({})", r.strokes),
                        _ => "Undo".to_string(),
                    }}
                </button>
                <span class="muted small">{move || selected_region.get().map(|r| format!("on {}", r.name))}</span>
            </div>
            <div class="row">
                <h3>"Regions"</h3>
                <span class="spacer"></span>
                <span class="muted small">"Show:"</span>
                {Draw::ALL.iter().map(|&m| view! {
                    <button class:active=move || show.get() == m on:click=move |_| show.set(m)>{m.label()}</button>
                }).collect_view()}
            </div>
            <Show when=move || regions.with(Vec::is_empty)>
                <p class="muted small">"No regions yet. Sky, ground, water and the horizon band can be detected."</p>
            </Show>
            <table class="regions-table">
                <For each=move || regions.get() key=|r| (r.id.clone(), r.name.clone(), r.color.clone()) let:r>
                    {
                        let rid = r.id.clone();
                        let url = format!("{row_base}/{rid}");
                        let (r1, r2, r3, r4) = (rid.clone(), rid.clone(), rid.clone(), rid.clone());
                        let (u1, u2, u3) = (url.clone(), url.clone(), url.clone());
                        view! {
                            <tr class:selected=move || selected.get().as_ref() == Some(&r1)
                                on:click=move |_| selected.set(Some(r2.clone()))>
                                <td>
                                    <input type="checkbox" title="Show this region"
                                        prop:checked=move || !hidden.with(|h| h.contains(&r3))
                                        on:click=|ev| ev.stop_propagation()
                                        on:change=move |ev| {
                                            let on = event_target_checked(&ev);
                                            hidden.update(|h| { if on { h.remove(&r4); } else { h.insert(r4.clone()); } });
                                        }/>
                                </td>
                                <td>
                                    <input type="color" prop:value=r.color.clone() title="Overlay colour"
                                        on:change=move |ev| {
                                            let patch = RegionPatch { color: Some(event_target_value(&ev)), ..Default::default() };
                                            let u = u1.clone();
                                            apply(Box::pin(async move { http::patch_json::<_, Project>(&u, &patch).await }));
                                        }/>
                                </td>
                                <td>
                                    <input type="text" class="name" prop:value=r.name.clone()
                                        on:change=move |ev| {
                                            let patch = RegionPatch { name: Some(event_target_value(&ev)), ..Default::default() };
                                            let u = u2.clone();
                                            apply(Box::pin(async move { http::patch_json::<_, Project>(&u, &patch).await }));
                                        }/>
                                </td>
                                <td class="muted small">
                                    {r.kind.label()}
                                    {r.auto.then(|| view! { <span title="Detected; detected again after every new stack">" · detected"</span> })}
                                </td>
                                <td><a class="small" href=format!("{url}/mask.png") download=format!("{}-mask.png", r.name)>"Mask"</a></td>
                                <td>
                                    <button on:click=move |ev| {
                                        ev.stop_propagation();
                                        let u = u3.clone();
                                        apply(Box::pin(async move { http::delete_json::<Project>(&u).await }));
                                    }>"Remove"</button>
                                </td>
                            </tr>
                        }
                    }
                </For>
            </table>
            <form class="row" on:submit=add>
                <select title="Kind of region" on:change=move |ev| {
                    let v = event_target_value(&ev);
                    if let Some(k) = RegionKind::ALL.iter().find(|k| format!("{k:?}") == v) { pick_kind(*k); }
                }>
                    {RegionKind::ALL.iter().map(|k| view! {
                        <option value=format!("{k:?}") selected=move || kind.get() == *k>
                            {if k.detectable() || *k == RegionKind::Custom { k.label().to_string() } else { format!("{} (not detected yet)", k.label()) }}
                        </option>
                    }).collect_view()}
                </select>
                <input type="text" placeholder=move || kind.get().label() prop:value=move || name.get()
                    on:input=move |ev| name.set(event_target_value(&ev))/>
                <span class="muted small">"from"</span>
                <select title="What the new region's mask starts as" on:change=move |ev| {
                    from.set(match event_target_value(&ev).as_str() {
                        "detect" => RegionSource::Detect,
                        "full" => RegionSource::Full,
                        _ => RegionSource::Empty,
                    })
                }>
                    {[(RegionSource::Detect, "detect", "detection"), (RegionSource::Empty, "empty", "nothing (empty)"),
                      (RegionSource::Full, "full", "the whole image")]
                        .into_iter().map(|(s, v, l)| view! {
                            <option value=v selected=move || from.get() == s
                                disabled=move || s == RegionSource::Detect && !kind.get().detectable()>{l}</option>
                        }).collect_view()}
                </select>
                <button type="submit" class="primary" disabled=move || busy.get()>"Add region"</button>
            </form>
        </div>
    }
}
