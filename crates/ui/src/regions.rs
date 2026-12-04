//! The regions of a stacked image (M3): list, create (from the sky matte, its inverse, empty or
//! the whole image), rename, recolour, delete, download the masks, and how they are drawn over
//! the viewer.

use std::collections::HashSet;

use api::{
    Edit, Fill, Gradient, Grow, GrowParams, Line, MaskView, Mode, NewRegion, Project, Push, RegionKind,
    RegionPatch, RegionRef, RegionSource, Shape, Stroke,
};
use leptos::portal::Portal;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api as http;
use crate::viewer::{Gesture, Overlay, Tool as ViewerTool};

/// The kinds the server finds by itself, in the order "Add all" adds them.
const AUTO_KINDS: [RegionKind; 5] =
    [RegionKind::Sky, RegionKind::Ground, RegionKind::Water, RegionKind::Horizon, RegionKind::Trees];

const GROW_SLIDERS: [GrowSlider; 6] = [
    (
        "Sensitivity",
        |g| &mut g.sensitivity,
        1.0,
        0.01,
        "How far the region reaches: higher takes in pixels less like the clicked spot",
    ),
    (
        "Brightness",
        |g| &mut g.brightness,
        1.0,
        0.05,
        "How much brightness counts (0: dark and bright water alike)",
    ),
    ("Colour", |g| &mut g.colour, 1.0, 0.05, "How much the colour counts, whatever its brightness"),
    ("Hue", |g| &mut g.hue, 1.0, 0.05, "How much the hue alone counts (only where there is colour)"),
    ("Texture", |g| &mut g.texture, 1.0, 0.05, "How much smooth vs textured counts (water vs leaves)"),
    ("Feather", |g| &mut g.feather, 40.0, 1.0, "Softness of the edge, in image pixels"),
];

/// The brush's and fill's default colour tolerance.
const TOLERANCE: f32 = 0.10;

/// How regions are drawn over the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Draw {
    Off,
    Tint,
    Outline,
    /// Only the selected region; everything else darkened.
    Solo,
}

impl Draw {
    pub const ALL: [Draw; 4] = [Draw::Tint, Draw::Outline, Draw::Solo, Draw::Off];

    pub fn label(self) -> &'static str {
        match self {
            Draw::Off => "Hidden",
            Draw::Tint => "Tint",
            Draw::Outline => "Outline",
            Draw::Solo => "Solo",
        }
    }
}

/// The grow tool's sliders: label, field, maximum, step, help.
type GrowSlider = (&'static str, fn(&mut GrowParams) -> &mut f32, f32, f32, &'static str);

/// Where a push applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PushArea {
    Everywhere,
    Box,
    Freehand,
}

/// What the pointer does in the viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    Pan,
    Add,
    Subtract,
    FillAdd,
    FillSubtract,
    GrowAdd,
    GrowSubtract,
    Push,
    Gradient,
    Line,
}

#[component]
pub fn RegionsPanel(
    pid: String,
    project: RwSignal<Option<Project>>,
    error: RwSignal<Option<String>>,
    overlays: RwSignal<Vec<Overlay>>,
    /// Set here when a tool is chosen; the viewer makes gestures with it.
    tool: RwSignal<Option<ViewerTool>>,
    /// Finished gestures from the viewer, applied here to the selected region.
    gestures: RwSignal<Option<Gesture>>,
    /// How regions are drawn over the image (chosen above the image).
    show: RwSignal<Draw>,
    /// Where the tools go: a toolbar over the image (the panel itself is in the side panel).
    toolbar: web_sys::Element,
    /// The region the tools edit (also chosen by picking its layer in Adjustments).
    selected: RwSignal<Option<String>>,
) -> impl IntoView {
    let hidden = RwSignal::new(HashSet::<String>::new());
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
                    // the selected region strongest, the others faint
                    opacity: match (mode == Draw::Tint, sel.as_ref() == Some(&r.id) || sel.is_none()) {
                        (true, true) => 0.45,
                        (true, false) => 0.15,
                        (false, true) => 1.0,
                        (false, false) => 0.35,
                    },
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
    let zip_url = format!("/api/projects/{pid}/regions.zip");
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
    let viewer_tool = tool;
    let tool = RwSignal::new(Tool::Pan);
    let size = RwSignal::new(30.0f64);
    let snap = RwSignal::new(true);
    let sample_start = RwSignal::new(false);
    let tolerance = RwSignal::new(TOLERANCE);
    let mode = RwSignal::new(Mode::Add);
    let shape = RwSignal::new(Shape::Linear);
    let grow = RwSignal::new(GrowParams::default());
    // advanced tools and settings show when asked for, or when in use
    let advanced = crate::project::advanced();
    let show_if = move |in_use: bool| if advanced.get() || in_use { "" } else { "none" };
    let push_amount = RwSignal::new(6.0f32);
    let push_feather = RwSignal::new(2.0f32);
    let push_into = RwSignal::new(None::<String>);
    let push_area = RwSignal::new(PushArea::Box);
    let above = RwSignal::new(600.0f32);
    let below = RwSignal::new(100.0f32);
    Effect::new(move |_| {
        let has = selected.with(Option::is_some);
        viewer_tool.set(match tool.get() {
            _ if !has => None,
            Tool::Pan => None,
            Tool::Add => Some(ViewerTool::Paint { add: true, radius: size.get(), color: "#ffffff" }),
            Tool::Subtract => Some(ViewerTool::Paint { add: false, radius: size.get(), color: "#ff6060" }),
            Tool::FillAdd | Tool::FillSubtract | Tool::GrowAdd | Tool::GrowSubtract => {
                Some(ViewerTool::Click)
            }
            Tool::Push => match push_area.get() {
                PushArea::Everywhere => None,
                PushArea::Box => Some(ViewerTool::Box),
                // a thin pen: the outline of the area
                PushArea::Freehand => Some(ViewerTool::Paint { add: true, radius: 1.5, color: "#ffd060" }),
            },
            Tool::Gradient => Some(ViewerTool::Drag { radial: shape.get() == Shape::Radial }),
            Tool::Line => Some(ViewerTool::Polyline),
        });
    });
    on_cleanup(move || {
        viewer_tool.try_set(None);
    });
    {
        let base = base.clone();
        Effect::new(move |_| {
            let Some(g) = gestures.get() else { return };
            gestures.set(None);
            let Some(rid) = selected.get_untracked() else { return };
            let tol = tolerance.get_untracked();
            let push = |area: Vec<[f32; 2]>| {
                Edit::Push(Push {
                    amount: push_amount.get_untracked(),
                    feather: push_feather.get_untracked(),
                    area,
                    into: push_into.get_untracked().into_iter().collect(),
                })
            };
            let req = match g {
                // the push tool's area: a freehand outline, or a box
                Gesture::Stroke(s) if tool.get_untracked() == Tool::Push => {
                    if s.points.len() < 3 {
                        return;
                    }
                    push(s.points)
                }
                Gesture::Drag(a, b) if tool.get_untracked() == Tool::Push => {
                    push(vec![a, [b[0], a[1]], b, [a[0], b[1]]])
                }
                Gesture::Stroke(s) => Edit::Stroke(Stroke {
                    add: s.add,
                    radius: s.radius,
                    snap: snap.get_untracked(),
                    tolerance: tol,
                    sample_start: sample_start.get_untracked(),
                    points: s.points,
                }),
                Gesture::Click(point) => match tool.get_untracked() {
                    t @ (Tool::GrowAdd | Tool::GrowSubtract) => {
                        Edit::Grow(Grow { add: t == Tool::GrowAdd, point, params: grow.get_untracked() })
                    }
                    t => Edit::Fill(Fill { add: t == Tool::FillAdd, point, tolerance: tol }),
                },
                Gesture::Drag(from, to) => Edit::Gradient(Gradient {
                    mode: mode.get_untracked(),
                    shape: shape.get_untracked(),
                    from,
                    to,
                }),
                Gesture::Polyline(points) => Edit::Line(Line {
                    mode: mode.get_untracked(),
                    points,
                    above: above.get_untracked(),
                    below: below.get_untracked(),
                }),
            };
            let url = format!("{base}/{rid}/edits");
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
    // combining the selected region with another
    let combine_with = RwSignal::new(None::<String>);
    let combine = {
        let base = base.clone();
        move |m: Mode| {
            let (Some(rid), Some(other)) = (selected.get_untracked(), combine_with.get_untracked()) else {
                return;
            };
            let url = format!("{base}/{rid}/edits");
            let req = Edit::Region(RegionRef { mode: m, region: other });
            combine_with.set(None);
            apply(Box::pin(async move { http::post_json::<_, Project>(&url, &req).await }));
        }
    };
    // a push over the whole outline (the other areas come from the viewer)
    let push_everywhere = {
        let base = StoredValue::new(base.clone());
        move || {
            let Some(rid) = selected.get_untracked() else { return };
            let url = format!("{}/{rid}/edits", base.get_value());
            let req = Edit::Push(Push {
                amount: push_amount.get_untracked(),
                feather: push_feather.get_untracked(),
                area: Vec::new(),
                into: push_into.get_untracked().into_iter().collect(),
            });
            apply(Box::pin(async move { http::post_json::<_, Project>(&url, &req).await }));
        }
    };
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
    let redo = {
        let base = base.clone();
        move |_: ()| {
            let Some(rid) = selected.get_untracked() else { return };
            let url = format!("{base}/{rid}/redo");
            apply(Box::pin(async move { http::post_empty::<Project>(&url).await }));
        }
    };

    // keys: Cmd/Ctrl+Z undoes, Cmd/Ctrl+Shift+Z (or Ctrl+Y) redoes, [ and ] change the brush
    // size (not while typing in a field)
    {
        let (undo, redo) = (undo.clone(), redo.clone());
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
                    if !busy.get_untracked() {
                        undo(());
                    }
                }
                "z" | "Z" if (ev.meta_key() || ev.ctrl_key()) && ev.shift_key() => {
                    ev.prevent_default();
                    if !busy.get_untracked() {
                        redo(());
                    }
                }
                "y" | "Y" if ev.ctrl_key() && !ev.meta_key() => {
                    ev.prevent_default();
                    if !busy.get_untracked() {
                        redo(());
                    }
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
    // one click per automatic kind: detect it, named after it
    let detected = move |k: RegionKind| {
        project.with(|p| p.as_ref().is_some_and(|p| p.regions.iter().any(|r| r.kind == k && r.auto)))
    };
    let detect_one = {
        let base = base.clone();
        move |k: RegionKind| {
            let req =
                NewRegion { name: k.label().to_string(), kind: k, color: None, from: RegionSource::Detect };
            let url = base.clone();
            apply(Box::pin(async move { http::post_json::<_, Project>(&url, &req).await }));
        }
    };
    // every automatic kind not yet detected, in order (Trees after Ground, so the trees come out
    // of the ground); a kind not found in this image is reported, the others still added
    let detect_all = {
        let base = base.clone();
        move || {
            let todo: Vec<RegionKind> = AUTO_KINDS.into_iter().filter(|k| !detected(*k)).collect();
            if todo.is_empty() {
                return;
            }
            let url = base.clone();
            busy.set(true);
            spawn_local(async move {
                let mut missing = Vec::new();
                for k in todo {
                    let req = NewRegion {
                        name: k.label().to_string(),
                        kind: k,
                        color: None,
                        from: RegionSource::Detect,
                    };
                    match http::post_json::<_, Project>(&url, &req).await {
                        Ok(p) => {
                            project.try_set(Some(p));
                        }
                        Err(e) => missing.push(format!("{}: {e}", k.label())),
                    }
                }
                if !missing.is_empty() {
                    error.try_set(Some(missing.join("; ")));
                }
                busy.try_set(false);
            });
        }
    };
    // choosing a kind suggests where it starts from
    let pick_kind = move |k: RegionKind| {
        kind.set(k);
        from.set(if k.detectable() { RegionSource::Detect } else { RegionSource::Empty });
    };

    let row_base = base.clone();
    view! {
        // the tools: a toolbar over the image
        <Portal mount=toolbar>
            <div class="regions-tools">
            <div class="row brush-tools">
                <span class="muted small">"Tool:"</span>
                {[(Tool::Pan, "Pan", "Drag moves the image"),
                  (Tool::Add, "Paint +", "Paint onto the selected region (Shift+drag pans)"),
                  (Tool::Subtract, "Paint −", "Paint away from the selected region (Shift+drag pans)"),
                  (Tool::FillAdd, "Fill +", "Click: add the connected area of similar colour (a drag pans)"),
                  (Tool::FillSubtract, "Fill −", "Click: remove the connected area of similar colour (a drag pans)"),
                  (Tool::GrowAdd, "Grow +", "Click: add the connected area like the clicked spot, by brightness, colour, hue and texture, with a soft edge (a drag pans)"),
                  (Tool::GrowSubtract, "Grow −", "Click: remove the connected area like the clicked spot (a drag pans)"),
                  (Tool::Push, "Push edge", "Move the selected region's edge out (or in) by a distance, everywhere or inside a box or a freehand outline you draw; another region can give up what it gains"),
                  (Tool::Gradient, "Gradient", "Drag from full strength to none (Shift+drag pans)"),
                  (Tool::Line, "Line", "Click points along a line, double-click or Enter to finish, Escape cancels; feathered above and below")]
                    .into_iter().map(|(t, l, title)| {
                        let basic = !matches!(t, Tool::FillAdd | Tool::FillSubtract | Tool::Gradient | Tool::Line);
                        view! {
                            <button class:active=move || tool.get() == t title=title on:click=move |_| tool.set(t)
                                style:display=move || show_if(basic || tool.get() == t)>{l}</button>
                        }
                    }).collect_view()}
                <button on:click={let undo = undo.clone(); move |_| undo(())} disabled=move || busy.get() || selected_region.with(|r| r.as_ref().is_none_or(|r| r.edits == 0))
                    title="Take back the selected region's last edit (Cmd/Ctrl+Z)">
                    {move || match selected_region.get() {
                        Some(r) if r.edits > 0 => format!("Undo ({})", r.edits),
                        _ => "Undo".to_string(),
                    }}
                </button>
                <button on:click={let redo = redo.clone(); move |_| redo(())} disabled=move || busy.get() || selected_region.with(|r| r.as_ref().is_none_or(|r| r.redo == 0))
                    title="Apply the selected region's last undone edit again (Cmd/Ctrl+Shift+Z); a new edit ends the redo">
                    {move || match selected_region.get() {
                        Some(r) if r.redo > 0 => format!("Redo ({})", r.redo),
                        _ => "Redo".to_string(),
                    }}
                </button>
                <span class="muted small">{move || match selected_region.get() {
                    Some(r) => format!("on {}", r.name),
                    None => "add or select a region to edit".to_string(),
                }}</span>
            </div>
            <div class="row brush-tools">
                <Show when=move || matches!(tool.get(), Tool::Add | Tool::Subtract)>
                <label class="small" title="Brush radius on screen ([ and ])">"Size "
                    <input type="range" min="4" max="150" prop:value=move || size.get().to_string()
                        on:input=move |ev| size.set(event_target_value(&ev).parse().unwrap_or(30.0))/>
                </label>
                <label class="small" title="Only take pixels like the ones under the brush's centre, and follow the image's edges">
                    <input type="checkbox" prop:checked=move || snap.get() on:change=move |ev| snap.set(event_target_checked(&ev))/>
                    " Snap to edges"
                </label>
                <label class="small" style:display=move || show_if(sample_start.get()) title="Compare with the colour where the stroke starts (start on a sky gap and paint over the canopy to add only the gaps), instead of the colour along the stroke">
                    <input type="checkbox" prop:checked=move || sample_start.get() disabled=move || !snap.get()
                        on:change=move |ev| sample_start.set(event_target_checked(&ev))/>
                    " Sample at start"
                </label>
                </Show>
                <Show when=move || matches!(tool.get(), Tool::Add | Tool::Subtract | Tool::FillAdd | Tool::FillSubtract)>
                <label class="small" style:display=move || show_if(matches!(tool.get(), Tool::FillAdd | Tool::FillSubtract) || (tolerance.get() - TOLERANCE).abs() > 1e-4)
                    title="How different a colour may be from the one under the brush's centre or the clicked point">"Tolerance "
                    <input type="range" min="2" max="40" prop:value=move || ((tolerance.get() * 100.0).round()).to_string()
                        disabled=move || matches!(tool.get(), Tool::Add | Tool::Subtract) && !snap.get()
                        on:input=move |ev| tolerance.set(event_target_value(&ev).parse::<f32>().unwrap_or(10.0) / 100.0)/>
                    {move || format!(" {:.2}", tolerance.get())}
                </label>
                <button class="small" style:display=move || show_if(matches!(tool.get(), Tool::FillAdd | Tool::FillSubtract) || (tolerance.get() - TOLERANCE).abs() > 1e-4)
                    title="Back to the default tolerance (0.10)"
                    disabled=move || (tolerance.get() - TOLERANCE).abs() < 1e-4
                    on:click=move |_| tolerance.set(TOLERANCE)>"Reset"</button>
                </Show>
                <Show when=move || tool.get() == Tool::Push>
                    <label class="small" title="How far the edge moves, in image pixels: positive grows the region, negative shrinks it">"Distance "
                        <input type="number" class="num" step="1" min="-200" max="200" prop:value=move || push_amount.get().to_string()
                            on:change=move |ev| push_amount.set(event_target_value(&ev).parse().unwrap_or(6.0))/>" px"
                    </label>
                    <label class="small" style:display=move || show_if(push_feather.get() != 2.0)
                        title="How gradually the new edge fades, in image pixels">"Feather "
                        <input type="number" class="num" step="1" min="0" max="50" prop:value=move || push_feather.get().to_string()
                            on:change=move |ev| push_feather.set(event_target_value(&ev).parse().unwrap_or(2.0))/>" px"
                    </label>
                    <label class="small" title="A region that gives up what this one gains (it gets a live Subtract of this one)">"Into "
                        <select on:change=move |ev| push_into.set(Some(event_target_value(&ev)).filter(|v| !v.is_empty()))
                            prop:value=move || push_into.get().unwrap_or_default()>
                            <option value="">"(none)"</option>
                            {move || {
                                let sel = selected.get();
                                regions.get().into_iter().filter(|r| Some(&r.id) != sel.as_ref()).map(|r| view! {
                                    <option value=r.id.clone()>{r.name.clone()}</option>
                                }).collect_view()
                            }}
                        </select>
                    </label>
                    <span class="muted small">"Where:"</span>
                    {[(PushArea::Box, "Box", "Drag a box over the image: the edge moves only inside it"),
                      (PushArea::Freehand, "Freehand", "Draw around the part to change: the edge moves only inside the outline"),
                      (PushArea::Everywhere, "Everywhere", "The whole outline: press Push")]
                        .into_iter().map(|(a, l, title)| view! {
                            <button class="small" class:active=move || push_area.get() == a title=title on:click=move |_| push_area.set(a)>{l}</button>
                        }).collect_view()}
                    <Show when=move || push_area.get() == PushArea::Everywhere>
                        <button class="small primary" disabled=move || busy.get() || selected.get().is_none()
                            on:click=move |_| push_everywhere()>"Push"</button>
                    </Show>
                </Show>
                <Show when=move || matches!(tool.get(), Tool::GrowAdd | Tool::GrowSubtract)>
                    {GROW_SLIDERS.into_iter().map(|(label, field, max, step, title)| {
                        let value = move || { let mut g = grow.get(); *field(&mut g) };
                        let default = { let mut g = GrowParams::default(); *field(&mut g) };
                        let basic = label == "Sensitivity";
                        view! {
                            <label class="small grow-slider" title=title style:display=move || show_if(basic || value() != default)>{label}" "
                                <input type="range" min="0" max=max step=step prop:value=move || value().to_string()
                                    on:input=move |ev| {
                                        let v: f32 = event_target_value(&ev).parse().unwrap_or(0.0);
                                        grow.update(|g| *field(g) = v);
                                    }/>
                                <span class="num">{move || if max > 1.0 { format!("{:.0}", value()) } else { format!("{:.2}", value()) }}</span>
                            </label>
                        }
                    }).collect_view()}
                    <button class="small" style:display=move || show_if(grow.get() != GrowParams::default())
                        title="Back to the default grow settings"
                        disabled=move || grow.get() == GrowParams::default()
                        on:click=move |_| grow.set(GrowParams::default())>"Reset"</button>
                </Show>
                <Show when=move || matches!(tool.get(), Tool::Gradient)>
                    {[(Shape::Linear, "Linear"), (Shape::Radial, "Radial")].into_iter().map(|(sh, l)| view! {
                        <button class:active=move || shape.get() == sh on:click=move |_| shape.set(sh)>{l}</button>
                    }).collect_view()}
                </Show>
                <Show when=move || matches!(tool.get(), Tool::Gradient | Tool::Line)>
                    <span class="muted small">"Combine:"</span>
                    {[(Mode::Add, "Add", "Add to the region"), (Mode::Subtract, "Subtract", "Take away from the region"),
                      (Mode::Intersect, "Intersect", "Keep only the part of the region where this is (e.g. the lower part of the sky)")]
                        .into_iter().map(|(m, l, title)| view! {
                            <button class:active=move || mode.get() == m title=title on:click=move |_| mode.set(m)>{l}</button>
                        }).collect_view()}
                </Show>
                <Show when=move || matches!(tool.get(), Tool::Line)>
                    <label class="small" title="Fades out over this many image pixels above the line">
                        {move || format!("Above {} px ", above.get())}
                        <input type="range" min="0" max="3000" step="10" prop:value=move || above.get().to_string()
                            on:input=move |ev| above.set(event_target_value(&ev).parse().unwrap_or(600.0))/>
                    </label>
                    <label class="small" title="Fades out over this many image pixels below the line">
                        {move || format!("Below {} px ", below.get())}
                        <input type="range" min="0" max="3000" step="10" prop:value=move || below.get().to_string()
                            on:input=move |ev| below.set(event_target_value(&ev).parse().unwrap_or(100.0))/>
                    </label>
                </Show>
            </div>
            </div>
        </Portal>
        <div class="regions">
            <div class="row small region-show">
                <span class="muted" title="How the regions are drawn over the image; the selected region is drawn strongest">"Show:"</span>
                {Draw::ALL.iter().map(|&m| view! {
                    <button class="small" class:active=move || show.get() == m on:click=move |_| show.set(m)>{m.label()}</button>
                }).collect_view()}
            </div>
            <div class="row brush-tools" style:display=move || show_if(combine_with.get().is_some())>
                <span class="muted small" title="Combine the selected region with another region's mask; kept up to date when that region changes">"Combine with"</span>
                <select on:change=move |ev| combine_with.set(Some(event_target_value(&ev)).filter(|v| !v.is_empty()))
                    prop:value=move || combine_with.get().unwrap_or_default()>
                    <option value="">"(region)"</option>
                    {move || {
                        let sel = selected.get();
                        regions.get().into_iter().filter(|r| Some(&r.id) != sel.as_ref()).map(|r| view! {
                            <option value=r.id.clone()>{r.name.clone()}</option>
                        }).collect_view()
                    }}
                </select>
                {[(Mode::Subtract, "Subtract", "Take the other region out of this one (e.g. ground minus water)"),
                  (Mode::Add, "Add", "Add the other region to this one"),
                  (Mode::Intersect, "Intersect", "Keep only the part of this region that is also in the other")]
                    .into_iter().map(|(m, l, title)| {
                        let combine = combine.clone();
                        view! {
                            <button title=title disabled=move || combine_with.get().is_none() || selected.get().is_none() || busy.get()
                                on:click=move |_| combine(m)>{l}</button>
                        }
                    }).collect_view()}
            </div>
            <div class="row">
                <h3>"Regions"</h3>
                <Show when=move || !regions.with(Vec::is_empty)>
                    <a class="small" href=zip_url.clone() download=""
                        title="Every region's full-resolution mask (PNG, 255 = inside) in one ZIP, named after the regions">"Download all masks"</a>
                </Show>
            </div>
            <Show when=move || regions.with(Vec::is_empty)>
                <p class="muted small">"No regions yet. Detect: adds sky, ground, water, the horizon band or trees in one click (Add all adds them all)."</p>
            </Show>
            <table class="regions-table">
                <Show when=move || !regions.with(Vec::is_empty)>
                    <tr class="head">
                        <td>
                            // ticked when every region shows, half-ticked when some do
                            <input type="checkbox" title="Show or hide every region"
                                prop:checked=move || hidden.with(HashSet::is_empty)
                                prop:indeterminate=move || {
                                    let n = hidden.with(HashSet::len);
                                    n > 0 && n < regions.with(Vec::len)
                                }
                                on:change=move |ev| {
                                    if event_target_checked(&ev) {
                                        hidden.set(HashSet::new());
                                    } else {
                                        hidden.set(regions.with_untracked(|rs| rs.iter().map(|r| r.id.clone()).collect()));
                                    }
                                }/>
                        </td>
                        <td colspan="5" class="muted small">"Show all"</td>
                    </tr>
                </Show>
                <For each=move || regions.get() key=|r| (r.id.clone(), r.name.clone(), r.color.clone(), r.uses.clone(), r.edits) let:r>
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
                                    {(r.edits > 0).then(|| view! {
                                        <span class="edited" title="Edited by hand on top of its starting mask (strokes, fills, gradients, lines, combines)">
                                            {format!(" · ✎ {} {}", r.edits, if r.edits == 1 { "edit" } else { "edits" })}
                                        </span>
                                    })}
                                    {(!r.uses.is_empty()).then(|| {
                                        let names: Vec<String> = r.uses.iter().map(|u| regions.with_untracked(|rs| {
                                            rs.iter().find(|x| &x.id == u).map_or("?".to_string(), |x| x.name.clone())
                                        })).collect();
                                        view! { <span title="Combined with these regions; kept up to date when they change">{format!(" · uses {}", names.join(", "))}</span> }
                                    })}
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
            <div class="row detect-row">
                <span class="muted small">"Detect:"</span>
                {AUTO_KINDS.into_iter().map(|k| {
                    let detect_one = detect_one.clone();
                    view! {
                        <button class="small detect" disabled=move || busy.get() || detected(k)
                            title=move || if detected(k) { format!("{} is already detected (remove it to detect again)", k.label()) }
                                else { format!("Add a {} region found in the image", k.label().to_lowercase()) }
                            on:click=move |_| detect_one(k)>
                            <span class="dot" style=format!("background: {}", k.color())></span>
                            {k.label()}
                        </button>
                    }
                }).collect_view()}
                <button class="small primary" disabled=move || busy.get() || AUTO_KINDS.into_iter().all(detected)
                    title="Detect every kind not yet added, in order (trees come out of the ground)"
                    on:click={let detect_all = detect_all.clone(); move |_| detect_all()}>"Add all"</button>
            </div>
            <form class="row" on:submit=add style:display=move || show_if(false)>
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
