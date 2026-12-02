//! A pan-and-zoom viewer of tile pyramids (`…/tiles/{layer}/…`): the coarsest level is always
//! drawn underneath, and the tiles of the level matching the zoom over the visible area.

use api::{LAYERS, MaskView, PyramidInfo};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api as http;

/// A region drawn over the image: `color` at `opacity` through the region's mask tiles
/// rendered as `view`.
#[derive(Clone, Debug, PartialEq)]
pub struct Overlay {
    pub rid: String,
    pub color: String,
    pub opacity: f64,
    pub view: MaskView,
    /// The mask's version (cache key of its tiles).
    pub version: f64,
}

/// Painting with the brush: add or subtract, and the brush radius in screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paint {
    pub add: bool,
    pub radius: f64,
    /// Colour of the stroke preview.
    pub color: &'static str,
}

/// One tile to draw: its URL and rectangle in image pixels.
#[derive(Clone, Debug, PartialEq)]
struct Placed {
    url: String,
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

/// A finished stroke: points and radius in full-resolution image pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct StrokeDone {
    pub add: bool,
    pub radius: f32,
    pub points: Vec<[f32; 2]>,
}

/// The view: image coordinates of the viewport's top-left corner, and screen px per image px.
#[derive(Clone, Copy, Debug, PartialEq)]
struct View {
    x: f64,
    y: f64,
    scale: f64,
}

#[component]
pub fn Viewer(
    pid: String,
    version: f64,
    /// Regions to draw over the image, in order.
    #[prop(into)]
    overlays: Signal<Vec<Overlay>>,
    /// When set, dragging paints (Shift+drag still pans) and finished strokes go to `on_stroke`.
    #[prop(into)]
    paint: Signal<Option<Paint>>,
    on_stroke: Callback<StrokeDone>,
) -> impl IntoView {
    let layer = RwSignal::new("result".to_string());
    let info = RwSignal::new(None::<PyramidInfo>);
    let view = RwSignal::new(None::<View>);
    let size = RwSignal::new((800.0f64, 500.0f64));
    let drag = RwSignal::new(None::<(f64, f64)>);
    // display-only boost of the image (not the overlays): exposure in stops, contrast factor
    let exposure = RwSignal::new(0.0f64);
    let contrast = RwSignal::new(1.0f64);
    let boost = move || {
        let (e, c) = (exposure.get(), contrast.get());
        if e == 0.0 && c == 1.0 {
            String::new()
        } else {
            format!("filter: brightness({:.3}) contrast({c:.2})", 2f64.powf(e))
        }
    };
    let frame = NodeRef::<html::Div>::new();
    // the stroke being drawn, and finished ones shown until the region's tiles update
    let stroke = RwSignal::new(None::<StrokeDone>);
    let pending = RwSignal::new(Vec::<StrokeDone>::new());
    let pointer = RwSignal::new(None::<(f64, f64)>);
    Effect::new(move |prev: Option<()>| {
        overlays.track();
        if prev.is_some() {
            // the new tiles take a moment to arrive
            set_timeout(
                move || {
                    pending.try_set(Vec::new());
                },
                std::time::Duration::from_millis(800),
            );
        }
    });

    // the viewport size, measured when the element exists and when the window resizes
    let measure = move || {
        if let Some(el) = frame.get_untracked() {
            let r = el.get_bounding_client_rect();
            size.set((r.width().max(1.0), r.height().max(1.0)));
        }
    };
    Effect::new(move |_| {
        if frame.get().is_some() {
            measure();
        }
    });
    let resize = window_event_listener(leptos::ev::resize, move |_| measure());
    on_cleanup(move || resize.remove());

    let fit = move || {
        measure(); // the element may have been laid out since it was last measured
        let (Some(i), (vw, vh)) = (info.get_untracked(), size.get_untracked()) else { return };
        let scale = (vw / i.width as f64).min(vh / i.height as f64);
        view.set(Some(View {
            x: (i.width as f64 - vw / scale) / 2.0,
            y: (i.height as f64 - vh / scale) / 2.0,
            scale,
        }));
    };

    {
        let pid = pid.clone();
        Effect::new(move |_| {
            let l = layer.get();
            let url = format!("/api/projects/{pid}/tiles/{l}/info.json");
            spawn_local(async move {
                // the viewer may be gone by the time the answer arrives
                let Ok(i) = http::get::<PyramidInfo>(&url).await else { return };
                let Some(first) = info.try_with_untracked(Option::is_none) else { return };
                info.set(Some(i));
                if first {
                    fit();
                }
            });
        });
    }

    // zoom by `factor` keeping the image point under screen point (sx, sy) in place
    let zoom = move |factor: f64, sx: f64, sy: f64| {
        let Some(i) = info.get_untracked() else { return };
        view.update(|v| {
            if let Some(v) = v {
                let (vw, vh) = size.get_untracked();
                let fit = (vw / i.width as f64).min(vh / i.height as f64);
                let s = (v.scale * factor).clamp(fit * 0.5, 8.0);
                let (ix, iy) = (v.x + sx / v.scale, v.y + sy / v.scale);
                *v = View { x: ix - sx / s, y: iy - sy / s, scale: s };
            }
        });
    };
    let on_wheel = move |ev: leptos::ev::WheelEvent| {
        ev.prevent_default();
        let Some(el) = frame.get_untracked() else { return };
        let r = el.get_bounding_client_rect();
        zoom((-ev.delta_y() * 0.0015).exp(), ev.client_x() as f64 - r.left(), ev.client_y() as f64 - r.top());
    };
    // screen point (relative to the viewer) to image pixels
    let to_image = move |ev: &leptos::ev::PointerEvent| -> Option<(f64, f64, [f32; 2], f64)> {
        let (el, v) = (frame.get_untracked()?, view.get_untracked()?);
        let r = el.get_bounding_client_rect();
        let (sx, sy) = (ev.client_x() as f64 - r.left(), ev.client_y() as f64 - r.top());
        Some((sx, sy, [(v.x + sx / v.scale) as f32, (v.y + sy / v.scale) as f32], v.scale))
    };
    let on_down = move |ev: leptos::ev::PointerEvent| {
        if let Some(el) = frame.get_untracked() {
            let _ = el.set_pointer_capture(ev.pointer_id());
        }
        if let (Some(p), false) = (paint.get_untracked(), ev.shift_key())
            && let Some((_, _, pt, scale)) = to_image(&ev)
        {
            stroke.set(Some(StrokeDone { add: p.add, radius: (p.radius / scale) as f32, points: vec![pt] }));
            return;
        }
        drag.set(Some((ev.client_x() as f64, ev.client_y() as f64)));
    };
    let on_move = move |ev: leptos::ev::PointerEvent| {
        pointer.set(to_image(&ev).map(|(sx, sy, _, _)| (sx, sy)));
        if stroke.with_untracked(Option::is_some) {
            if let Some((_, _, pt, _)) = to_image(&ev) {
                stroke.update(|s| {
                    if let Some(s) = s {
                        let last = *s.points.last().unwrap();
                        // a point every quarter radius is plenty
                        if (pt[0] - last[0]).hypot(pt[1] - last[1]) >= (s.radius / 4.0).max(1.0) {
                            s.points.push(pt);
                        }
                    }
                });
            }
            return;
        }
        let Some((px, py)) = drag.get_untracked() else { return };
        let (cx, cy) = (ev.client_x() as f64, ev.client_y() as f64);
        view.update(|v| {
            if let Some(v) = v {
                v.x -= (cx - px) / v.scale;
                v.y -= (cy - py) / v.scale;
            }
        });
        drag.set(Some((cx, cy)));
    };
    let on_up = move |_| {
        drag.set(None);
        if let Some(s) = stroke.get_untracked() {
            stroke.set(None);
            pending.update(|p| p.push(s.clone()));
            on_stroke.run(s);
        }
    };
    // strokes as SVG in image coordinates (inside the transformed layer)
    let stroke_svg = move || {
        let color = paint.get().map_or("#ffffff", |p| p.color);
        let mut all = pending.get();
        all.extend(stroke.get());
        all.into_iter()
            .map(|s| {
                let pts: String = s.points.iter().map(|p| format!("{},{} ", p[0], p[1])).collect();
                let (pts, col) = if s.points.len() == 1 {
                    (format!("{pts}{},{}", s.points[0][0] + 0.01, s.points[0][1]), color)
                } else {
                    (pts, color)
                };
                let dash = if s.add { "none" } else { "6 4" };
                view! {
                    <polyline points=pts fill="none" stroke=col stroke-opacity="0.45"
                        stroke-width=2.0 * s.radius stroke-linecap="round" stroke-linejoin="round"
                        stroke-dasharray=dash/>
                }
            })
            .collect_view()
    };

    let level = move |i: &PyramidInfo, v: View| {
        // the level whose pixels are closest to (at least) one screen pixel
        ((1.0 / v.scale).log2().floor().max(0.0) as usize).min(i.levels.len() - 1)
    };
    // region tiles share the result's grid; only the current level is drawn
    let overlay_tiles = {
        let pid = pid.clone();
        move || {
            let (Some(i), Some(v)) = (info.get(), view.get()) else { return Vec::new() };
            let (vw, vh) = size.get();
            let k = level(&i, v);
            let mut out = Vec::new();
            for o in overlays.get() {
                let base = format!("/api/projects/{pid}/regions/{}/tiles", o.rid);
                for p in tiles(&i, &base, "png", k, v, vw, vh, false) {
                    let url = format!("{}?as={}&v={}", p.url, o.view.as_str(), o.version);
                    let style = format!(
                        "left:{}px;top:{}px;width:{}px;height:{}px;background:{};opacity:{};\
                         mask-image:url({url});-webkit-mask-image:url({url})",
                        p.left, p.top, p.width, p.height, o.color, o.opacity
                    );
                    out.push((format!("{url} {} {}", o.color, o.opacity), style));
                }
            }
            out
        }
    };
    let base = move || format!("/api/projects/{pid}/tiles/{}", layer.get());
    let placed = move || {
        let (Some(i), Some(v)) = (info.get(), view.get()) else { return Vec::new() };
        let (vw, vh) = size.get();
        let last = i.levels.len() - 1;
        let k = level(&i, v);
        let b = base();
        let mut t = tiles(&i, &b, &i.format, last, v, vw, vh, true);
        if k != last {
            t.extend(tiles(&i, &b, &i.format, k, v, vw, vh, false));
        }
        for p in &mut t {
            p.url = format!("{}?v={version}", p.url);
        }
        t
    };

    view! {
        <div class="viewer-bar row">
            {LAYERS.iter().map(|&l| view! {
                <button class:active=move || layer.get() == l on:click=move |_| layer.set(l.to_string())>
                    {layer_label(l)}
                </button>
            }).collect_view()}
            <span class="spacer"></span>
            <button on:click=move |_| fit() title="Fit the image to the view">"Fit"</button>
            <button on:click=move |_| { let (vw, vh) = size.get_untracked(); let s = view.get_untracked().map_or(1.0, |v| v.scale); zoom(1.0 / s, vw / 2.0, vh / 2.0) } title="One image pixel per screen pixel">"1:1"</button>
            <button on:click=move |_| { let (vw, vh) = size.get_untracked(); zoom(1.5, vw / 2.0, vh / 2.0) }>"+"</button>
            <button on:click=move |_| { let (vw, vh) = size.get_untracked(); zoom(1.0 / 1.5, vw / 2.0, vh / 2.0) }>"−"</button>
            <span class="muted small">{move || view.get().map(|v| format!("{:.0}%", v.scale * 100.0))}</span>
        </div>
        <div class="viewer-bar row small">
            <span class="muted">"View only:"</span>
            <label title="Brighten the display (not the image) to see into dark areas">
                {move || format!("Exposure {:+.1} EV ", exposure.get())}
                <input type="range" min="-2" max="5" step="0.1" prop:value=move || exposure.get().to_string()
                    on:input=move |ev| exposure.set(event_target_value(&ev).parse().unwrap_or(0.0))/>
            </label>
            <label title="Display contrast">
                {move || format!("Contrast {:.1}× ", contrast.get())}
                <input type="range" min="0.5" max="4" step="0.1" prop:value=move || contrast.get().to_string()
                    on:input=move |ev| contrast.set(event_target_value(&ev).parse().unwrap_or(1.0))/>
            </label>
            <button disabled=move || exposure.get() == 0.0 && contrast.get() == 1.0
                on:click=move |_| { exposure.set(0.0); contrast.set(1.0); }>"Reset"</button>
        </div>
        <div class="viewer" node_ref=frame class:dragging=move || drag.get().is_some()
            class:painting=move || paint.get().is_some()
            on:wheel=on_wheel on:pointerdown=on_down on:pointermove=on_move on:pointerup=on_up on:pointercancel=on_up
            on:pointerleave=move |_| pointer.set(None)>
            // tiles sit in image coordinates; panning and zooming only move this layer
            <div class="tiles" style=move || view.get().map_or(String::new(), |v| format!(
                "transform: translate({}px, {}px) scale({})", -v.x * v.scale, -v.y * v.scale, v.scale))>
                <div class="base" style=boost>
                    <For each=placed key=|p| p.url.clone() let:p>
                        <img src=p.url.clone() draggable="false" alt=""
                            style=format!("left:{}px;top:{}px;width:{}px;height:{}px", p.left, p.top, p.width, p.height)/>
                    </For>
                </div>
                <For each=overlay_tiles key=|t| t.0.clone() let:t>
                    <div class="overlay" style=t.1></div>
                </For>
                <svg class="strokes" width="1" height="1">{stroke_svg}</svg>
            </div>
            // the brush outline under the pointer
            {move || match (paint.get(), pointer.get()) {
                (Some(p), Some((x, y))) => Some(view! {
                    <div class="brush" class:subtract=!p.add style=format!(
                        "left:{}px;top:{}px;width:{}px;height:{}px", x - p.radius, y - p.radius, 2.0 * p.radius, 2.0 * p.radius)></div>
                }),
                _ => None,
            }}
        </div>
    }
}

fn layer_label(l: &str) -> &'static str {
    match l {
        "result" => "Result",
        "sky" => "Sky layer",
        "ground" => "Ground layer",
        "matte" => "Matte",
        "skycount" => "Sky frames",
        _ => "?",
    }
}

/// Tiles (`<base>/<k>/<col>_<row>.<ext>`) of level `k` covering the viewport, or all of them
/// with `all`.
#[allow(clippy::too_many_arguments)]
fn tiles(
    info: &PyramidInfo,
    base: &str,
    ext: &str,
    k: usize,
    v: View,
    vw: f64,
    vh: f64,
    all: bool,
) -> Vec<Placed> {
    let l = &info.levels[k];
    // image px per level px along each axis
    let (fx, fy) = (info.width as f64 / l.width as f64, info.height as f64 / l.height as f64);
    let t = info.tile as f64;
    let range = |lo: f64, hi: f64, f: f64, n: usize| -> (usize, usize) {
        if all {
            return (0, n);
        }
        let a = ((lo / f / t).floor().max(0.0)) as usize;
        let b = (((hi / f / t).ceil()) as usize).min(n);
        (a.min(n), b)
    };
    let (c0, c1) = range(v.x, v.x + vw / v.scale, fx, l.columns);
    let (r0, r1) = range(v.y, v.y + vh / v.scale, fy, l.rows);
    let mut out = Vec::new();
    for r in r0..r1 {
        for c in c0..c1 {
            let (lx0, ly0) = (c as f64 * t, r as f64 * t);
            let (lx1, ly1) = ((lx0 + t).min(l.width as f64), (ly0 + t).min(l.height as f64));
            out.push(Placed {
                url: format!("{base}/{k}/{c}_{r}.{ext}"),
                left: lx0 * fx,
                top: ly0 * fy,
                width: (lx1 - lx0) * fx,
                height: (ly1 - ly0) * fy,
            });
        }
    }
    out
}
