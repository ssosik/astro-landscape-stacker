//! The regions of a stacked image (M3): list, create (from the sky matte, its inverse, empty or
//! the whole image), rename, recolour, delete, and how they are drawn over the viewer.

use std::collections::HashSet;

use api::{MaskView, NewRegion, Project, RegionKind, RegionPatch, RegionSource};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api as http;
use crate::viewer::Overlay;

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

#[component]
pub fn RegionsPanel(
    pid: String,
    project: RwSignal<Option<Project>>,
    error: RwSignal<Option<String>>,
    overlays: RwSignal<Vec<Overlay>>,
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
