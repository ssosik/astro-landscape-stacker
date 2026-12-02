//! Adjustment layers (M4): per-region settings with a live preview. The preview renders a
//! reduced copy of the stack (`…/proxy`) and of the region masks with the same `adjust` code
//! as the export, into a canvas the viewer shows over the image.

use std::collections::HashMap;

use api::{AdjustLayer, Curve, Params, Project, ProxyInfo, Tone};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::{Clamped, JsCast};

use crate::api as http;

const FIELDS: [Field; 8] = [
    ("Exposure", |p| &mut p.exposure, -3.0, 3.0, 0.05, "Stops"),
    ("Black point", |p| &mut p.black, 0.0, 0.3, 0.005, "Fraction of the reference white set to black"),
    ("Temperature", |p| &mut p.temperature, -2.0, 2.0, 0.02, "Blue (−) to amber (+), in stops"),
    ("Tint", |p| &mut p.tint, -2.0, 2.0, 0.02, "Green (−) to magenta (+), in stops"),
    ("Contrast", |p| &mut p.contrast, -0.9, 1.5, 0.01, "Around the pivot, in log space"),
    ("Pivot", |p| &mut p.pivot, 0.0, 1.0, 0.01, "Contrast pivot (fraction of white; 0 = 0.18)"),
    ("Saturation", |p| &mut p.saturation, -1.0, 1.0, 0.01, ""),
    ("Vibrance", |p| &mut p.vibrance, -1.0, 1.0, 0.01, "Saturation that favours dull colours"),
];

/// The settings shown as sliders: label, getter/setter, range, step, help.
type Field = (&'static str, fn(&mut Params) -> &mut f32, f32, f32, f32, &'static str);

/// The proxy: its header and linear RGB (interleaved).
struct Proxy {
    info: ProxyInfo,
    rgb: Vec<f32>,
}

#[component]
pub fn AdjustPanel(
    pid: String,
    project: RwSignal<Option<Project>>,
    error: RwSignal<Option<String>>,
    /// The viewer's preview canvas, drawn here.
    canvas: NodeRef<html::Canvas>,
    /// The preview's size when it is shown (the viewer shows the canvas then).
    preview: RwSignal<Option<(usize, usize)>>,
    /// The query for server-rendered adjusted tiles, when the saved layers match what's shown.
    adjusted: RwSignal<Option<String>>,
) -> impl IntoView {
    let layers =
        RwSignal::new(project.with_untracked(|p| p.as_ref().map(|p| p.adjust.clone()).unwrap_or_default()));
    let tone = RwSignal::new(project.with_untracked(|p| p.as_ref().map(|p| p.tone).unwrap_or_default()));
    let saved_tone = RwSignal::new(true);
    let show = RwSignal::new(true);
    // a layer shown on its own (not saved)
    let solo = RwSignal::new(None::<String>);
    let proxy = StoredValue::new_local(None::<Proxy>);
    let masks = StoredValue::new_local(HashMap::<String, (f64, Vec<u8>)>::new());
    // bumped when the proxy or a mask arrives, so the preview renders again
    let loaded = RwSignal::new(0u32);
    let saved = RwSignal::new(true);

    // the proxy, once
    {
        let url = format!("/api/projects/{pid}/proxy");
        spawn_local(async move {
            match http::get_bytes(&url).await {
                Ok(b) if b.len() > 4 => {
                    let n = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
                    let Ok(info) = serde_json::from_slice::<ProxyInfo>(&b[4..4 + n]) else { return };
                    let rgb: Vec<f32> = b[4 + n..]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| half::f16::from_le_bytes(*c).to_f32())
                        .collect();
                    if proxy.try_set_value(Some(Proxy { info, rgb })).is_none() {
                        loaded.try_update(|n| *n += 1);
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
        });
    }

    // fetch masks the layers need, when missing or out of date
    {
        let pid = pid.clone();
        Effect::new(move |_| {
            let want: Vec<(String, f64)> = layers.with(|ls| {
                project.with(|p| {
                    let regions = p.as_ref().map(|p| p.regions.as_slice()).unwrap_or(&[]);
                    ls.iter()
                        .filter_map(|l| l.region.as_ref())
                        .filter_map(|rid| {
                            regions.iter().find(|r| &r.id == rid).map(|r| (r.id.clone(), r.version))
                        })
                        .collect()
                })
            });
            for (rid, version) in want {
                if masks.with_value(|m| m.get(&rid).is_some_and(|(v, _)| *v == version)) {
                    continue;
                }
                let url = format!("/api/projects/{pid}/regions/{rid}/proxy?v={version}");
                spawn_local(async move {
                    if let Ok(b) = http::get_bytes(&url).await
                        && masks.try_update_value(|m| m.insert(rid, (version, b))).is_some()
                    {
                        loaded.try_update(|n| *n += 1);
                    }
                });
            }
        });
    }

    // render the preview, at most once per animation frame
    let scheduled = StoredValue::new(false);
    let draw = move || {
        scheduled.set_value(false);
        let Some(c) = canvas.get_untracked() else { return };
        proxy.with_value(|px| {
            let Some(px) = px else { return };
            let (w, h) = (px.info.width, px.info.height);
            let only = solo.get_untracked();
            let ls: Vec<AdjustLayer> = layers
                .get_untracked()
                .into_iter()
                .filter(|l| only.as_ref().is_none_or(|o| *o == l.id))
                .collect();
            masks.with_value(|ms| {
                let mut ok = true;
                let parts: Vec<adjust::Layer> = ls
                    .iter()
                    .filter(|l| l.enabled)
                    .map(|l| adjust::Layer {
                        params: l.params,
                        mask: l.region.as_ref().and_then(|r| {
                            let m = ms.get(r).map(|(_, m)| m.as_slice()).filter(|m| m.len() == w * h);
                            ok &= m.is_some();
                            m
                        }),
                    })
                    .collect();
                if !ok {
                    return; // a mask is still on its way
                }
                let mut out = vec![0f32; w * h * 3];
                adjust::render(&px.rgb, 0, &px.info.stretch, &tone.get_untracked(), &parts, &mut out);
                let mut rgba = vec![255u8; w * h * 4];
                for (o, p) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(out.as_chunks::<3>().0) {
                    for k in 0..3 {
                        o[k] = (p[k] * 255.0 + 0.5) as u8;
                    }
                }
                c.set_width(w as u32);
                c.set_height(h as u32);
                let ctx = c
                    .get_context("2d")
                    .ok()
                    .flatten()
                    .and_then(|x| x.dyn_into::<web_sys::CanvasRenderingContext2d>().ok());
                if let (Some(ctx), Ok(img)) = (
                    ctx,
                    web_sys::ImageData::new_with_u8_clamped_array_and_sh(Clamped(&rgba), w as u32, h as u32),
                ) {
                    let _ = ctx.put_image_data(&img, 0.0, 0.0);
                }
            });
        });
    };
    Effect::new(move |_| {
        layers.track();
        tone.track();
        loaded.track();
        solo.track();
        let on = show.get() && proxy.with_value(Option::is_some);
        preview.set(if on {
            proxy.with_value(|p| p.as_ref().map(|p| (p.info.width, p.info.height)))
        } else {
            None
        });
        if on && !scheduled.get_value() {
            scheduled.set_value(true);
            request_animation_frame(draw);
        }
    });
    on_cleanup(move || {
        preview.try_set(None);
        adjusted.try_set(None);
    });
    // the adjusted tiles' query: a hash of what they show (layers, solo, mask versions)
    Effect::new(move |_| {
        let key = (saved.get() && saved_tone.get() && show.get()).then(|| {
            let ls = layers.get();
            let versions: Vec<f64> = project.with(|p| {
                let rs = p.as_ref().map(|p| p.regions.as_slice()).unwrap_or(&[]);
                ls.iter()
                    .filter_map(|l| l.region.as_ref())
                    .filter_map(|r| rs.iter().find(|x| &x.id == r).map(|x| x.version))
                    .collect()
            });
            let only = solo.get();
            let text = format!(
                "{}{}{versions:?}{only:?}",
                serde_json::to_string(&ls).unwrap_or_default(),
                serde_json::to_string(&tone.get()).unwrap_or_default()
            );
            // FNV-1a
            let h =
                text.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
            match only {
                Some(o) => format!("h={h:x}&only={o}"),
                None => format!("h={h:x}"),
            }
        });
        adjusted.set(key);
    });

    // save the layers half a second after the last change
    let save_gen = StoredValue::new(0u64);
    {
        let pid = pid.clone();
        Effect::new(move |prev: Option<()>| {
            let ls = layers.get();
            if prev.is_none() {
                return; // the initial value came from the server
            }
            saved.set(false);
            save_gen.update_value(|g| *g += 1);
            let generation = save_gen.get_value();
            let url = format!("/api/projects/{pid}/adjust");
            spawn_local(async move {
                gloo_timers::future::TimeoutFuture::new(500).await;
                if save_gen.try_get_value() != Some(generation) {
                    return; // a newer change will save
                }
                match http::put_json::<_, Project>(&url, &ls).await {
                    Ok(p) => {
                        // keep the project's copy current without resetting the sliders
                        project.try_update(|x| {
                            if let Some(x) = x {
                                x.adjust = p.adjust;
                            }
                        });
                        saved.try_set(true);
                    }
                    Err(e) => {
                        error.try_set(Some(e));
                    }
                }
            });
        });
    }

    // save the stretch the same way
    let tone_gen = StoredValue::new(0u64);
    {
        let pid = pid.clone();
        Effect::new(move |prev: Option<()>| {
            let t = tone.get();
            if prev.is_none() {
                return;
            }
            saved_tone.set(false);
            tone_gen.update_value(|g| *g += 1);
            let generation = tone_gen.get_value();
            let url = format!("/api/projects/{pid}/tone");
            spawn_local(async move {
                gloo_timers::future::TimeoutFuture::new(500).await;
                if tone_gen.try_get_value() != Some(generation) {
                    return;
                }
                match http::put_json::<_, Project>(&url, &t).await {
                    Ok(p) => {
                        project.try_update(|x| {
                            if let Some(x) = x {
                                x.tone = p.tone;
                            }
                        });
                        saved_tone.try_set(true);
                    }
                    Err(e) => {
                        error.try_set(Some(e));
                    }
                }
            });
        });
    }

    let regions =
        Memo::new(move |_| project.with(|p| p.as_ref().map(|p| p.regions.clone()).unwrap_or_default()));
    let pid_export = pid.clone();
    // one slider of the stretch: label, getter/setter, range, step, default, help
    let tone_slider = move |label: &'static str,
                            field: fn(&mut Tone) -> &mut f32,
                            (lo, hi, step, default): (f32, f32, f32, f32),
                            help: &'static str| {
        let value = move || {
            let mut t = tone.get();
            *field(&mut t)
        };
        let list = format!("tone-default-{}", label.to_lowercase().replace(' ', "-"));
        view! {
            <label class="slider" title=format!("{help} (double-click to reset)")>
                <span>{label}</span>
                <input type="range" min=lo max=hi step=step list=list.clone() prop:value=move || value().to_string()
                    on:input=move |ev| { let v: f32 = event_target_value(&ev).parse().unwrap_or(default); tone.update(|t| *field(t) = v) }
                    on:dblclick=move |_| tone.update(|t| *field(t) = default)/>
                <span class="num">{move || format!("{:.3}", value())}</span>
                <datalist id=list><option value=default.to_string()></option></datalist>
            </label>
        }
    };
    let curve_is = move |c: Curve| tone.with(|t| t.curve == c);
    let new_region = RwSignal::new(String::new());
    let add = move |_| {
        let region = Some(new_region.get_untracked()).filter(|r| !r.is_empty());
        let id = format!("{:x}", (js_sys::Math::random() * 1e12) as u64);
        layers.update(|ls| ls.push(AdjustLayer { id, region, enabled: true, params: Params::default() }));
    };
    let region_name = move |rid: &Option<String>| match rid {
        None => "Whole image".to_string(),
        Some(r) => regions
            .with(|rs| rs.iter().find(|x| &x.id == r).map_or("(missing region)".into(), |x| x.name.clone())),
    };

    view! {
        <div class="adjust">
            // a tick on every slider's track at its default (0 for all settings)
            <datalist id="adjust-default"><option value="0"></option></datalist>
            <div class="row">
                <h3>"Adjustments"</h3>
                <label class="small" title="Before / after">
                    <input type="checkbox" prop:checked=move || show.get() on:change=move |ev| show.set(event_target_checked(&ev))/>
                    " Show edits"
                </label>
                <span class="muted small">{move || if proxy.with_value(Option::is_none) && loaded.get() == 0 { "loading the preview…" } else if saved.get() && saved_tone.get() { "" } else { "saving…" }}</span>
                <span class="spacer"></span>
                <select on:change=move |ev| new_region.set(event_target_value(&ev))>
                    <option value="">"Whole image"</option>
                    {move || regions.get().into_iter().map(|r| view! { <option value=r.id.clone()>{r.name.clone()}</option> }).collect_view()}
                </select>
                <button class="primary" on:click=add>"Add layer"</button>
                <span class="muted small">"Export:"</span>
                <a class="button small" class:disabled=move || !(saved.get() && saved_tone.get()) href=format!("/api/projects/{pid_export}/export/export.jpg") download=""
                    title="Full resolution with the saved adjustments, as JPEG">"JPEG"</a>
                <a class="button small" class:disabled=move || !(saved.get() && saved_tone.get()) href=format!("/api/projects/{pid_export}/export/export.tif") download=""
                    title="Full resolution with the saved adjustments, as a 16-bit TIFF">"16-bit TIFF"</a>
            </div>
            <div class="layer stretch">
                <div class="row">
                    <strong title="From linear light to display values, after the layers">"Stretch"</strong>
                    <button class="small" class:active=move || curve_is(Curve::Asinh) on:click=move |_| tone.update(|t| t.curve = Curve::Asinh)
                        title="Arcsinh: lifts faint light, compresses bright; one strength">"Asinh"</button>
                    <button class="small" class:active=move || curve_is(Curve::Ghs) on:click=move |_| tone.update(|t| t.curve = Curve::Ghs)
                        title="Generalized Hyperbolic Stretch: puts contrast where you choose (SP), with shadow and highlight protection">"GHS"</button>
                    <label class="small" title="Stretch the brightness and keep each pixel's colour ratios (no washed-out colours)">
                        <input type="checkbox" prop:checked=move || tone.with(|t| t.preserve_color)
                            on:change=move |ev| { let on = event_target_checked(&ev); tone.update(|t| t.preserve_color = on) }/>
                        " Preserve colour"
                    </label>
                    <span class="spacer"></span>
                    <button class="small" on:click=move |_| tone.set(Tone::default()) title="Back to the default stretch">"Reset"</button>
                </div>
                <div class="sliders">
                    {tone_slider("Black point", |t| &mut t.black, (0.0, 0.5, 0.002, 0.0), "Set to black (fraction of the reference white)")}
                    {tone_slider("White point", |t| &mut t.white, (0.2, 3.0, 0.01, 1.0), "Set to white (1 = the 99.8th percentile)")}
                    <Show when=move || curve_is(Curve::Asinh)>
                        <label class="slider" title="Stretch strength k (logarithmic slider; double-click to reset to 8)">
                            <span>"Strength"</span>
                            <input type="range" min="-0.7" max="6.2" step="0.01" list="tone-default-strength"
                                prop:value=move || tone.with(|t| t.factor.ln()).to_string()
                                on:input=move |ev| { let v: f32 = event_target_value(&ev).parse().unwrap_or(8f32.ln()); tone.update(|t| t.factor = v.exp()) }
                                on:dblclick=move |_| tone.update(|t| t.factor = 8.0)/>
                            <span class="num">{move || format!("{:.1}", tone.with(|t| t.factor))}</span>
                            <datalist id="tone-default-strength"><option value=8f32.ln().to_string()></option></datalist>
                        </label>
                    </Show>
                    <Show when=move || curve_is(Curve::Ghs)>
                        {tone_slider("Stretch D", |t| &mut t.ghs.d, (0.0, 10.0, 0.05, 0.0), "Stretch factor ln(D + 1); 0 = none")}
                        {tone_slider("Intensity b", |t| &mut t.ghs.b, (-5.0, 15.0, 0.1, 0.0), "Local intensity: how tightly contrast concentrates at SP")}
                        {tone_slider("Symmetry SP", |t| &mut t.ghs.sp, (0.0, 1.0, 0.001, 0.0), "The level that gets the most contrast (put it in the histogram peak)")}
                        {tone_slider("Shadows LP", |t| &mut t.ghs.lp, (0.0, 1.0, 0.001, 0.0), "Shadow protection: linear below (≤ SP)")}
                        {tone_slider("Highlights HP", |t| &mut t.ghs.hp, (0.0, 1.0, 0.001, 1.0), "Highlight protection: linear above (≥ SP)")}
                    </Show>
                </div>
            </div>
            <Show when=move || layers.with(Vec::is_empty)>
                <p class="muted small">"No adjustments yet. Add a layer for the whole image or for a region; layers apply in order, top first."</p>
            </Show>
            <For each=move || layers.get() key=|l| l.id.clone() let:l>
                {
                    let id = l.id.clone();
                    let with = move |f: &dyn Fn(&mut AdjustLayer)| {
                        let id = id.clone();
                        layers.update(|ls| {
                            if let Some(x) = ls.iter_mut().find(|x| x.id == id) {
                                f(x)
                            }
                        })
                    };
                    let get = {
                        let id = l.id.clone();
                        move || layers.with(|ls| ls.iter().find(|x| x.id == id).cloned())
                    };
                    let (w1, w2, w3) = (with.clone(), with.clone(), with.clone());
                    let (g1, g2) = (get.clone(), get.clone());
                    let rm = l.id.clone();
                    view! {
                        <div class="layer">
                            <div class="row">
                                <input type="checkbox" title="On / off" prop:checked=move || g1().is_some_and(|x| x.enabled)
                                    on:change=move |ev| { let on = event_target_checked(&ev); w1(&|x| x.enabled = on) }/>
                                <strong>{move || region_name(&g2().and_then(|x| x.region))}</strong>
                                <span class="spacer"></span>
                                <button class="small" title="Move up (applied earlier)" on:click={let id = l.id.clone(); move |_| layers.update(|ls| {
                                    if let Some(i) = ls.iter().position(|x| x.id == id) && i > 0 { ls.swap(i, i - 1) }
                                })}>"↑"</button>
                                <button class="small" title="Move down (applied later)" on:click={let id = l.id.clone(); move |_| layers.update(|ls| {
                                    if let Some(i) = ls.iter().position(|x| x.id == id) && i + 1 < ls.len() { ls.swap(i, i + 1) }
                                })}>"↓"</button>
                                <button class="small" class:active={let id = l.id.clone(); move || solo.get().as_ref() == Some(&id)}
                                    title="Show only this layer's effect"
                                    on:click={let id = l.id.clone(); move |_| solo.update(|s| *s = if s.as_ref() == Some(&id) { None } else { Some(id.clone()) })}>"Solo"</button>
                                <button class="small" title="Reset every setting" on:click=move |_| w2(&|x| x.params = Params::default())>"Reset"</button>
                                <button class="small" on:click=move |_| layers.update(|ls| ls.retain(|x| x.id != rm))>"Remove"</button>
                            </div>
                            <div class="sliders">
                                {FIELDS.iter().map(|&(label, field, lo, hi, step, help)| {
                                    let (w, g) = (w3.clone(), get.clone());
                                    let value = move || g().map_or(0.0, |mut x| *field(&mut x.params));
                                    let value2 = value.clone();
                                    let wreset = w.clone();
                                    view! {
                                        <label class="slider" title=format!("{help} (double-click to reset)")>
                                            <span>{label}</span>
                                            <input type="range" min=lo max=hi step=step list="adjust-default" prop:value=move || value().to_string()
                                                on:input=move |ev| { let v: f32 = event_target_value(&ev).parse().unwrap_or(0.0); w(&|x| *field(&mut x.params) = v) }
                                                on:dblclick=move |_| wreset(&|x| *field(&mut x.params) = 0.0)/>
                                            <span class="num">{move || format!("{:+.2}", value2())}</span>
                                        </label>
                                    }
                                }).collect_view()}
                            </div>
                        </div>
                    }
                }
            </For>
        </div>
    }
}
