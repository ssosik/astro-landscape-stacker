//! A pan-and-zoom viewer of tile pyramids (`…/tiles/{layer}/…`): the coarsest level is always
//! drawn underneath, and the tiles of the level matching the zoom over the visible area.

use api::{LAYERS, MaskView, PyramidInfo};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api as http;

/// A finished gesture, in full-resolution image pixels.
#[derive(Clone, Debug, PartialEq)]
pub enum Gesture {
    Stroke(StrokeDone),
    Click([f32; 2]),
    Drag([f32; 2], [f32; 2]),
    Polyline(Vec<[f32; 2]>),
}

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

/// What dragging and clicking in the viewer do, besides panning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tool {
    /// Paint strokes (Shift+drag pans); `radius` in screen pixels, `color` of the preview.
    Paint { add: bool, radius: f64, color: &'static str },
    /// A click (a drag still pans).
    Click,
    /// A drag from one point to another (Shift+drag pans); `radial` previews a circle.
    Drag { radial: bool },
    /// A drag drawing a box (Shift+drag pans); finished as a `Gesture::Drag` of two corners.
    Box,
    /// Clicks add points to a polyline (a drag still pans); double-click or Enter finishes,
    /// Escape cancels.
    Polyline,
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
    /// When set, clicks and drags make gestures (see `Tool`), which go to `on_gesture`.
    #[prop(into)]
    tool: Signal<Option<Tool>>,
    on_gesture: Callback<Gesture>,
    /// The adjustments preview, drawn by the adjust panel; shown over the image when
    /// `preview` holds its size.
    canvas: NodeRef<html::Canvas>,
    #[prop(into)] preview: Signal<Option<(usize, usize)>>,
    /// With the preview shown: the query of server-rendered adjusted tiles, used for levels
    /// finer than the preview (`None` while edits are unsaved: the canvas shows them).
    #[prop(into)]
    adjusted: Signal<Option<String>>,
    /// The export's crop, as corners in image pixels: drawn as a frame, the outside darkened.
    #[prop(into)]
    crop_frame: Signal<Option<[[f32; 2]; 4]>>,
    /// Shown over the top of the image (a toolbar), outside the image's own pointer handling.
    #[prop(optional)]
    overlay: Option<web_sys::Element>,
    /// Where the layer choice (result, sky, ground, matte, frame count) and the view-only
    /// exposure go: a section of the side panel; without it, above the image.
    #[prop(optional)]
    controls: Option<web_sys::Element>,
) -> impl IntoView {
    let area = NodeRef::<leptos::html::Div>::new();
    if let Some(o) = overlay {
        area.on_load(move |a| {
            let _ = a.append_child(&o);
        });
    }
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
    let pointer_img = RwSignal::new(None::<[f32; 2]>);
    // where the pointer went down (screen), to tell clicks from pans
    let down = RwSignal::new(None::<(f64, f64)>);
    let drag_line = RwSignal::new(None::<([f32; 2], [f32; 2])>);
    let poly = RwSignal::new(Vec::<[f32; 2]>::new());
    let paint = move || match tool.get() {
        Some(Tool::Paint { add, radius, color }) => Some((add, radius, color)),
        _ => None,
    };
    // a new tool drops an unfinished polyline
    Effect::new(move |_| {
        tool.track();
        poly.set(Vec::new());
    });
    let finish_poly = move || {
        let mut pts = poly.get_untracked();
        pts.dedup_by(|a, b| (a[0] - b[0]).hypot(a[1] - b[1]) < 1.0);
        poly.set(Vec::new());
        if pts.len() >= 2 {
            on_gesture.run(Gesture::Polyline(pts));
        }
    };
    let keys = window_event_listener(leptos::ev::keydown, move |ev: leptos::ev::KeyboardEvent| {
        if poly.with_untracked(Vec::is_empty) {
            return;
        }
        match ev.key().as_str() {
            "Enter" => finish_poly(),
            "Escape" => poly.set(Vec::new()),
            _ => {}
        }
    });
    on_cleanup(move || keys.remove());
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
    // on a resize (window, or the side panel folding), an image that was fitted stays fitted
    let resize = window_event_listener(leptos::ev::resize, move |_| {
        let (old_w, old_h) = size.get_untracked();
        let was_fitted = match (info.get_untracked(), view.get_untracked()) {
            (Some(i), Some(v)) => {
                let fit_scale = (old_w / i.width as f64).min(old_h / i.height as f64);
                (v.scale - fit_scale).abs() < fit_scale * 1e-3
            }
            _ => false,
        };
        if was_fitted { fit() } else { measure() }
    });
    on_cleanup(move || resize.remove());

    // full screen: the image area fills the window (and the screen, where the browser allows
    // it); Esc or the button leaves; the image is refitted either way
    let full = RwSignal::new(false);
    let refit_soon = move || {
        request_animation_frame(fit);
    };
    let toggle_full = move || {
        let on = !full.get_untracked();
        full.set(on);
        if on {
            if let Some(a) = area.get_untracked() {
                let _ = a.request_fullscreen(); // not every webview allows it: the window then
            }
        } else if document().fullscreen_element().is_some() {
            document().exit_fullscreen();
        }
        refit_soon();
    };
    let keys = window_event_listener(leptos::ev::keydown, move |ev| {
        if ev.key() == "Escape" && full.get_untracked() {
            full.set(false);
            refit_soon();
        }
    });
    on_cleanup(move || keys.remove());
    // the browser left full screen by itself (its own Esc): follow
    let fs_change = {
        use wasm_bindgen::JsCast;
        let cb = wasm_bindgen::closure::Closure::<dyn Fn()>::new(move || {
            if document().fullscreen_element().is_none() && full.get_untracked() {
                full.set(false);
                refit_soon();
            }
        });
        let _ = document().add_event_listener_with_callback("fullscreenchange", cb.as_ref().unchecked_ref());
        StoredValue::new_local(cb)
    };
    on_cleanup(move || {
        use wasm_bindgen::JsCast;
        fs_change.with_value(|cb| {
            let _ = document()
                .remove_event_listener_with_callback("fullscreenchange", cb.as_ref().unchecked_ref());
        });
    });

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
        let shift = ev.shift_key();
        match (tool.get_untracked(), to_image(&ev)) {
            (Some(Tool::Paint { add, radius, .. }), Some((_, _, pt, scale))) if !shift => {
                stroke.set(Some(StrokeDone { add, radius: (radius / scale) as f32, points: vec![pt] }));
                return;
            }
            (Some(Tool::Drag { .. } | Tool::Box), Some((_, _, pt, _))) if !shift => {
                drag_line.set(Some((pt, pt)));
                return;
            }
            _ => {}
        }
        down.set(Some((ev.client_x() as f64, ev.client_y() as f64)));
        drag.set(Some((ev.client_x() as f64, ev.client_y() as f64)));
    };
    let on_move = move |ev: leptos::ev::PointerEvent| {
        pointer.set(to_image(&ev).map(|(sx, sy, _, _)| (sx, sy)));
        pointer_img.set(to_image(&ev).map(|(_, _, pt, _)| pt));
        if drag_line.with_untracked(Option::is_some) {
            if let Some((_, _, pt, _)) = to_image(&ev) {
                drag_line.update(|d| {
                    if let Some(d) = d {
                        d.1 = pt;
                    }
                });
            }
            return;
        }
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
    let on_up = move |ev: leptos::ev::PointerEvent| {
        drag.set(None);
        if let Some(s) = stroke.get_untracked() {
            stroke.set(None);
            pending.update(|p| p.push(s.clone()));
            on_gesture.run(Gesture::Stroke(s));
            return;
        }
        if let Some((a, b)) = drag_line.get_untracked() {
            drag_line.set(None);
            let scale = view.get_untracked().map_or(1.0, |v| v.scale);
            if ((b[0] - a[0]).hypot(b[1] - a[1]) as f64) * scale > 3.0 {
                on_gesture.run(Gesture::Drag(a, b));
            }
            return;
        }
        // a click: the pointer barely moved since it went down
        let Some((dx, dy)) = down.get_untracked() else { return };
        down.set(None);
        if (ev.client_x() as f64 - dx).hypot(ev.client_y() as f64 - dy) > 4.0 {
            return;
        }
        let Some((_, _, pt, _)) = to_image(&ev) else { return };
        match tool.get_untracked() {
            Some(Tool::Click) => on_gesture.run(Gesture::Click(pt)),
            Some(Tool::Polyline) => poly.update(|p| p.push(pt)),
            _ => {}
        }
    };
    // the drag line or circle, and the polyline being drawn (lines 2 screen px wide)
    let guides_svg = move || {
        let scale = view.get().map_or(1.0, |v| v.scale) as f32;
        let dot = 4.0 / scale;
        let line = drag_line.get().map(|(a, b)| {
            let radial = matches!(tool.get(), Some(Tool::Drag { radial: true }));
            let r = (b[0] - a[0]).hypot(b[1] - a[1]);
            if matches!(tool.get(), Some(Tool::Box)) {
                let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
                view! {
                    <g>
                        <rect x=x y=y width=(b[0] - a[0]).abs() height=(b[1] - a[1]).abs() class="guide"/>
                    </g>
                }
                .into_any()
            } else if radial {
                view! {
                    <g>
                        <circle cx=a[0] cy=a[1] r=r class="guide"/>
                        <circle cx=a[0] cy=a[1] r=r / 2.0 class="guide dashed"/>
                    </g>
                }
                .into_any()
            } else {
                view! {
                    <g>
                        <line x1=a[0] y1=a[1] x2=b[0] y2=b[1] class="guide"/>
                        <circle cx=a[0] cy=a[1] r=dot class="dot"/>
                    </g>
                }
                .into_any()
            }
        });
        let pl = poly.get();
        let polyline = (!pl.is_empty()).then(|| {
            let mut pts: String = pl.iter().map(|p| format!("{},{} ", p[0], p[1])).collect();
            if let Some(p) = pointer_img.get() {
                pts.push_str(&format!("{},{}", p[0], p[1]));
            }
            view! {
                <g>
                    <polyline points=pts class="guide"/>
                    {pl.iter().map(|p| view! { <circle cx=p[0] cy=p[1] r=dot class="dot"/> }).collect_view()}
                </g>
            }
        });
        (line, polyline)
    };
    // the crop frame: the outside darkened, the edges, and thirds
    let frame_svg = move || {
        let (c, i) = (crop_frame.get()?, info.get()?);
        let (w, h) = (i.width as f32, i.height as f32);
        let p = |k: usize| format!("{},{}", c[k][0], c[k][1]);
        let shade = format!("M0,0 H{w} V{h} H0 Z M{} L{} L{} L{} Z", p(0), p(1), p(2), p(3));
        let lerp = |a: [f32; 2], b: [f32; 2], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        let thirds: String = [1.0 / 3.0, 2.0 / 3.0]
            .iter()
            .flat_map(|&t| {
                [(lerp(c[0], c[1], t), lerp(c[3], c[2], t)), (lerp(c[0], c[3], t), lerp(c[1], c[2], t))]
            })
            .map(|(a, b)| format!("M{},{} L{},{} ", a[0], a[1], b[0], b[1]))
            .collect();
        Some(view! {
            <g>
                <path d=shade class="frame-shade" fill-rule="evenodd"/>
                <path d=thirds class="frame-thirds"/>
                <polygon points=format!("{} {} {} {}", p(0), p(1), p(2), p(3)) class="frame-edge"/>
            </g>
        })
    };
    // strokes as SVG in image coordinates (inside the transformed layer)
    let stroke_svg = move || {
        let color = paint().map_or("#ffffff", |p| p.2);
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
    // tiles of one overlay at the current level: fully opaque colour through the mask, each
    // overlapping its neighbours by a screen pixel (the group carries the opacity, so overlaps
    // don't show as seams)
    let pid_sv = StoredValue::new(pid.clone());
    let overlay_tiles = move |o: &Overlay| {
        let (Some(i), Some(v)) = (info.get(), view.get()) else { return Vec::new() };
        let (vw, vh) = size.get();
        let k = level(&i, v);
        let pad = 1.0 / v.scale;
        let base = format!("/api/projects/{}/regions/{}/tiles", pid_sv.get_value(), o.rid);
        tiles(&i, &base, "png", k, v, vw, vh, false)
            .into_iter()
            .map(|p| {
                let url = format!("{}?as={}&v={}", p.url, o.view.as_str(), o.version);
                let style = format!(
                    "left:{}px;top:{}px;width:{}px;height:{}px;background:{};\
                     mask-image:url({url});-webkit-mask-image:url({url})",
                    p.left,
                    p.top,
                    p.width + pad,
                    p.height + pad,
                    o.color
                );
                (url, style)
            })
            .collect::<Vec<_>>()
    };
    let base = move || format!("/api/projects/{pid}/tiles/{}", layer.get());
    // whether the current level is finer than the preview and adjusted tiles can show it
    let sharp_adjusted = move || {
        let (Some(i), Some(v), Some((pw, _)), Some(_)) =
            (info.get(), view.get(), preview.get(), adjusted.get())
        else {
            return false;
        };
        layer.with(|l| l == "result") && i.levels[level(&i, v)].width > pw
    };
    let adjusted_placed = move || {
        if !sharp_adjusted() {
            return Vec::new();
        }
        let (Some(i), Some(v), Some(q)) = (info.get(), view.get(), adjusted.get()) else { return Vec::new() };
        let (vw, vh) = size.get();
        let base = format!("/api/projects/{}/adjusted", pid_sv.get_value());
        let mut t = tiles(&i, &base, "jpg", level(&i, v), v, vw, vh, false);
        for p in &mut t {
            p.url = format!("{}?{q}", p.url);
        }
        t
    };
    let placed = move || {
        let (Some(i), Some(v)) = (info.get(), view.get()) else { return Vec::new() };
        let (vw, vh) = size.get();
        let last = i.levels.len() - 1;
        let k = level(&i, v);
        let b = base();
        let mut t = tiles(&i, &b, &i.format, last, v, vw, vh, true);
        if k != last && !sharp_adjusted() {
            t.extend(tiles(&i, &b, &i.format, k, v, vw, vh, false));
        }
        for p in &mut t {
            p.url = format!("{}?v={version}", p.url);
        }
        t
    };

    let bars = move || {
        view! {
            <div class="viewer-bar row">
                {LAYERS.iter().map(|&l| view! {
                    <button class:active=move || layer.get() == l on:click=move |_| layer.set(l.to_string())>
                        {layer_label(l)}
                    </button>
                }).collect_view()}
            </div>
            <div class="viewer-bar row small">
                <span class="muted">"View only:"</span>
                <label title="Brighten the display (not the image) to see into dark areas">
                    {move || format!("Exposure {:+.1} EV ", exposure.get())}
                    <input type="range" min="-2" max="5" step="0.1" prop:value=move || exposure.get().to_string()
                        on:input=move |ev| exposure.set(event_target_value(&ev).parse().unwrap_or(0.0))/><crate::fine::Steppers/>
                </label>
                <label title="Display contrast">
                    {move || format!("Contrast {:.1}× ", contrast.get())}
                    <input type="range" min="0.5" max="4" step="0.1" prop:value=move || contrast.get().to_string()
                        on:input=move |ev| contrast.set(event_target_value(&ev).parse().unwrap_or(1.0))/><crate::fine::Steppers/>
                </label>
                <button disabled=move || exposure.get() == 0.0 && contrast.get() == 1.0
                    on:click=move |_| { exposure.set(0.0); contrast.set(1.0); }>"Reset"</button>
            </div>
        }
    };
    let bars = match controls {
        Some(c) => view! { <leptos::portal::Portal mount=c><div class="stacked-controls">{bars()}</div></leptos::portal::Portal> }.into_any(),
        None => bars().into_any(),
    };
    view! {
        {bars}
        <div class="viewer-area" node_ref=area class:maximized=move || full.get()>
        // zoom, over the image's top right (beside, not inside, its pointer handling)
        <div class="viewer-zoom">
            <button on:click=move |_| fit() title="Fit the image to the view">"Fit"</button>
            <button on:click=move |_| { let (vw, vh) = size.get_untracked(); let s = view.get_untracked().map_or(1.0, |v| v.scale); zoom(1.0 / s, vw / 2.0, vh / 2.0) } title="One image pixel per screen pixel">"1:1"</button>
            <button on:click=move |_| { let (vw, vh) = size.get_untracked(); zoom(1.5, vw / 2.0, vh / 2.0) } title="Zoom in">"+"</button>
            <button on:click=move |_| { let (vw, vh) = size.get_untracked(); zoom(1.0 / 1.5, vw / 2.0, vh / 2.0) } title="Zoom out">"−"</button>
            <span class="small">{move || view.get().map(|v| format!("{:.0}%", v.scale * 100.0))}</span>
            <button class:active=move || full.get() on:click=move |_| toggle_full()
                title=move || if full.get() { "Leave full screen (Esc)" } else { "Full screen: the image alone, filling the window (Esc leaves)" }>
                {move || if full.get() { "⤡" } else { "⛶" }}
            </button>
        </div>
        <div class="viewer" node_ref=frame class:dragging=move || drag.get().is_some()
            class:painting=move || paint().is_some()
            class:picking=move || matches!(tool.get(), Some(Tool::Click | Tool::Drag { .. } | Tool::Box | Tool::Polyline))
            on:dblclick=move |_| if tool.get_untracked() == Some(Tool::Polyline) { finish_poly() }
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
                <div class="base" style=boost>
                    <canvas class="preview" node_ref=canvas style=move || match (preview.get(), info.get()) {
                        (Some(_), Some(i)) if layer.with(|l| l == "result") =>
                            format!("display:block;width:{}px;height:{}px", i.width, i.height),
                        _ => "display:none".to_string(),
                    }></canvas>
                    <For each=adjusted_placed key=|p| p.url.clone() let:p>
                        <img src=p.url.clone() draggable="false" alt=""
                            style=format!("left:{}px;top:{}px;width:{}px;height:{}px", p.left, p.top, p.width, p.height)/>
                    </For>
                </div>
                <For each=move || overlays.get()
                    key=|o| format!("{} {} {} {} {}", o.rid, o.color, o.opacity, o.view.as_str(), o.version) let:o>
                    <div class="overlay-group" style=format!("opacity:{}", o.opacity)>
                        <For each={let o = o.clone(); move || overlay_tiles(&o)} key=|t| t.0.clone() let:t>
                            <div class="overlay" style=t.1></div>
                        </For>
                    </div>
                </For>
                <svg class="strokes" width="1" height="1">{frame_svg}{stroke_svg}{guides_svg}</svg>
            </div>
            // the brush outline under the pointer
            {move || match (paint(), pointer.get()) {
                (Some((add, r, _)), Some((x, y))) => Some(view! {
                    <div class="brush" class:subtract=!add style=format!(
                        "left:{}px;top:{}px;width:{}px;height:{}px", x - r, y - r, 2.0 * r, 2.0 * r)></div>
                }),
                _ => None,
            }}
        </div>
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
