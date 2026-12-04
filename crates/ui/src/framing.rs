//! Straighten and crop (applied last by the export): an angle, set with a slider or by drawing
//! along the horizon, and a crop drawn in the viewer with an optional aspect ratio. The viewer
//! shows the result as a frame over the (unturned) image.

use adjust::framing::{self, Framing, MAX_ANGLE};
use api::Project;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api as http;
use crate::viewer::{Gesture, Tool};

/// Aspect ratios offered for the crop: label and width / height (`None`: free; 0: the image's).
const ASPECTS: [(&str, Option<f32>); 8] = [
    ("Free", None),
    ("Original", Some(0.0)),
    ("3:2", Some(1.5)),
    ("2:3", Some(2.0 / 3.0)),
    ("16:9", Some(16.0 / 9.0)),
    ("4:5", Some(0.8)),
    ("5:4", Some(1.25)),
    ("1:1", Some(1.0)),
];

/// What a drag in the viewer does while this panel has the viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Straighten,
    Crop,
}

#[component]
pub fn FramingPanel(
    pid: String,
    project: RwSignal<Option<Project>>,
    error: RwSignal<Option<String>>,
    /// The viewer's tool while straightening or cropping (else `None`: the regions panel's).
    tool: RwSignal<Option<Tool>>,
    /// Gestures made with that tool.
    gestures: RwSignal<Option<Gesture>>,
    /// The crop's corners in image pixels, drawn by the viewer.
    frame: RwSignal<Option<[[f32; 2]; 4]>>,
) -> impl IntoView {
    let framing =
        RwSignal::new(project.with_untracked(|p| p.as_ref().map(|p| p.framing).unwrap_or_default()));
    let size = RwSignal::new(None::<(usize, usize)>);
    let mode = RwSignal::new(None::<Mode>);
    let aspect = RwSignal::new(None::<f32>);
    let show = RwSignal::new(true);
    let saving = RwSignal::new(false);

    {
        let url = format!("/api/projects/{pid}/tiles/result/info.json");
        spawn_local(async move {
            if let Ok(i) = http::get::<api::PyramidInfo>(&url).await {
                size.try_set(Some((i.width, i.height)));
            }
        });
    }
    // the frame drawn over the image
    Effect::new(move |_| {
        let f = framing.get();
        let shown = show.get() && (!f.is_identity() || mode.get().is_some());
        frame.set(match size.get() {
            Some((w, h)) if shown => Some(f.corners(w, h)),
            _ => None,
        });
    });
    on_cleanup(move || {
        frame.try_set(None);
        tool.try_set(None);
    });
    // the tool follows the mode; another tool chosen elsewhere ends the mode
    Effect::new(move |_| {
        tool.set(mode.get().map(|_| Tool::Drag { radial: false }));
    });
    Effect::new(move |_| {
        if tool.get().is_none() && mode.get_untracked().is_some() {
            mode.set(None);
        }
    });

    let url = StoredValue::new(format!("/api/projects/{pid}/framing"));
    // set and save; a crop is pulled inside the turned image first
    let save = move |mut f: Framing| {
        if let (Some(c), Some((w, h))) = (f.crop, size.get_untracked()) {
            f.crop = Some(framing::fit(w, h, f.angle, c));
        }
        framing.set(f);
        saving.set(true);
        let url = url.get_value();
        spawn_local(async move {
            match http::put_json::<_, Project>(&url, &f).await {
                Ok(p) => {
                    project.try_set(Some(p));
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
            saving.try_set(false);
        });
    };
    // the aspect (width / height in pixels) chosen, if any
    let ratio = move || {
        let (w, h) = size.get_untracked()?;
        aspect.get_untracked().map(|a| if a == 0.0 { w as f32 / h as f32 } else { a })
    };
    // a crop given by two canvas points (pixels), shaped to the aspect, anchored at `a`
    let crop_from = move |a: [f32; 2], b: [f32; 2]| -> Option<[f32; 4]> {
        let (w, h) = size.get_untracked()?;
        let (mut dx, mut dy) = (b[0] - a[0], b[1] - a[1]);
        if let Some(r) = ratio() {
            // the largest rectangle of the aspect within the drag
            if dx.abs() > dy.abs() * r {
                dx = dx.signum() * dy.abs() * r;
            } else {
                dy = dy.signum() * dx.abs() / r;
            }
        }
        let (x0, x1) = (a[0].min(a[0] + dx), a[0].max(a[0] + dx));
        let (y0, y1) = (a[1].min(a[1] + dy), a[1].max(a[1] + dy));
        let (fw, fh) = (w as f32, h as f32);
        let c = [x0 / fw, y0 / fh, x1 / fw, y1 / fh];
        (c[2] - c[0] >= framing::MIN_SIDE && c[3] - c[1] >= framing::MIN_SIDE).then_some(c)
    };
    // the current crop reshaped to the aspect about its centre, keeping its area
    let reshape = move || {
        let (Some((w, h)), Some(r)) = (size.get_untracked(), ratio()) else { return };
        let mut f = framing.get_untracked();
        let c = f.crop_for(w, h);
        let (fw, fh) = (w as f32, h as f32);
        let (cw, ch) = ((c[2] - c[0]) * fw, (c[3] - c[1]) * fh);
        let area = cw * ch;
        let (nw, nh) = ((area * r).sqrt(), (area / r).sqrt());
        let (mx, my) = ((c[0] + c[2]) / 2.0 * fw, (c[1] + c[3]) / 2.0 * fh);
        let n = [(mx - nw / 2.0) / fw, (my - nh / 2.0) / fh, (mx + nw / 2.0) / fw, (my + nh / 2.0) / fh];
        // shrink toward the centre (keeping the aspect) while it falls off the image
        let mut k = 1.0f32;
        let at = |k: f32| {
            [
                mx / fw - (mx / fw - n[0]) * k,
                my / fh - (my / fh - n[1]) * k,
                mx / fw + (n[2] - mx / fw) * k,
                my / fh + (n[3] - my / fh) * k,
            ]
        };
        while k > 0.02 && !framing::fits(w, h, f.angle, at(k)) {
            k *= 0.98;
        }
        f.crop = Some(at(k));
        save(f);
    };
    // gestures from the viewer
    Effect::new(move |_| {
        let Some(g) = gestures.get() else { return };
        gestures.set(None);
        let (Some(m), Gesture::Drag(a, b), Some((w, h))) = (mode.get_untracked(), g, size.get_untracked())
        else {
            return;
        };
        let mut f = framing.get_untracked();
        match m {
            Mode::Straighten => {
                f.angle = framing::level(a, b).clamp(-MAX_ANGLE, MAX_ANGLE);
                save(f);
                mode.set(None);
            }
            Mode::Crop => {
                let (pa, pb) = (framing::to_frame(w, h, f.angle, a), framing::to_frame(w, h, f.angle, b));
                if let Some(c) = crop_from(pa, pb) {
                    f.crop = Some(c);
                    save(f);
                }
            }
        }
    });

    let angle_input = move |v: String, commit: bool| {
        let Ok(a) = v.parse::<f32>() else { return };
        let mut f = framing.get_untracked();
        f.angle = a.clamp(-MAX_ANGLE, MAX_ANGLE);
        if commit { save(f) } else { framing.set(f) }
    };
    let mode_button = move |m: Mode, label: &'static str, title: &'static str| {
        view! {
            <button class:active=move || mode.get() == Some(m) title=title
                on:click=move |_| mode.update(|x| *x = if *x == Some(m) { None } else { Some(m) })>{label}</button>
        }
    };

    view! {
        <details class="framing">
            <summary><h3 class="inline">"Straighten & crop"</h3>
                <span class="muted small">{move || {
                    let f = framing.get();
                    match size.get() {
                        Some((w, h)) if !f.is_identity() => {
                            let (_, _, ow, oh) = f.output_rect(w, h);
                            format!(" {:+.2}° · {ow} × {oh} px", f.angle)
                        }
                        _ => " none".to_string(),
                    }
                }}</span>
            </summary>
            <div class="row small">
                <label class="angle" title="Turn the image (degrees, positive is clockwise)">"Angle "
                    <input type="range" min="-10" max="10" step="0.05" prop:value=move || framing.get().angle.to_string()
                        on:input=move |ev| angle_input(event_target_value(&ev), false)
                        on:change=move |ev| angle_input(event_target_value(&ev), true)/><crate::fine::Steppers/>
                    <input type="number" class="num" min=-MAX_ANGLE max=MAX_ANGLE step="0.01"
                        prop:value=move || format!("{:.2}", framing.get().angle)
                        on:change=move |ev| angle_input(event_target_value(&ev), true)/>
                    "°"
                </label>
                {mode_button(Mode::Straighten, "Straighten", "Drag along the horizon (or something plumb) in the image; it is made level")}
            </div>
            <div class="row small">
                {mode_button(Mode::Crop, "Draw crop", "Drag a rectangle in the image (in the straightened picture); drag again to replace it")}
                <select title="Aspect ratio of the crop" on:change=move |ev| {
                    let v = event_target_value(&ev);
                    aspect.set(ASPECTS.iter().find(|(l, _)| *l == v).and_then(|(_, a)| *a));
                    reshape();
                }>
                    {ASPECTS.iter().map(|(l, _)| view! { <option value=*l>{*l}</option> }).collect_view()}
                </select>
                <label title="Show the crop over the image">
                    <input type="checkbox" prop:checked=move || show.get() on:change=move |ev| show.set(event_target_checked(&ev))/>
                    " Frame"
                </label>
                <span class="spacer"></span>
                <button disabled=move || framing.with(|f| f.crop.is_none())
                    title="The largest crop of the image's shape inside the straightened picture"
                    on:click=move |_| { let mut f = framing.get_untracked(); f.crop = None; save(f); }>"Full crop"</button>
                <button disabled=move || framing.with(Framing::is_identity)
                    title="No straighten, no crop" on:click=move |_| { mode.set(None); save(Framing::default()); }>"Reset"</button>
            </div>
            <p class="muted small">
                {move || match mode.get() {
                    Some(Mode::Straighten) => "Drag along the horizon in the image.",
                    Some(Mode::Crop) => "Drag a rectangle in the image; it is kept inside the straightened picture.",
                    None => "Applied by the export; the viewer shows it as a frame.",
                }}
                {move || saving.get().then_some(" Saving…")}
            </p>
        </details>
    }
}
