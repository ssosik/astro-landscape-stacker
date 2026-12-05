//! Adjustment layers (M4): per-region settings with a live preview. The preview renders a
//! reduced copy of the stack (`…/proxy`) and of the region masks with the same `adjust` code
//! as the export, into a canvas the viewer shows over the image.

use std::collections::HashMap;

use api::{AdjustLayer, Params, Project, ProxyInfo, RegionKind, Tone};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::{Clamped, JsCast};

use crate::api as http;
use crate::curve::CurveEditor;
use crate::stretch::StretchControls;

const FIELDS: [Field; 8] = [
    ("Exposure", |p| &mut p.exposure, -3.0, 3.0, 0.05, "Stops"),
    (
        "Black point",
        |p| &mut p.black,
        -0.1,
        0.3,
        0.005,
        "Fraction of the reference white set to black; below 0 lifts the shadows (detail darker than the sky's background)",
    ),
    ("Temperature", |p| &mut p.temperature, -2.0, 2.0, 0.02, "Blue (−) to amber (+), in stops"),
    ("Tint", |p| &mut p.tint, -2.0, 2.0, 0.02, "Green (−) to magenta (+), in stops"),
    ("Contrast", |p| &mut p.contrast, -0.9, 1.5, 0.01, "Around the pivot, in log space"),
    ("Pivot", |p| &mut p.pivot, 0.0, 1.0, 0.01, "Contrast pivot (fraction of white; 0 = 0.18)"),
    ("Saturation", |p| &mut p.saturation, -1.0, 1.0, 0.01, ""),
    ("Vibrance", |p| &mut p.vibrance, -1.0, 1.0, 0.01, "Saturation that favours dull colours"),
];

/// The tab id of the star settings.
const STARS_TAB: &str = "#stars";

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
    /// The region the region tools edit: picking a layer of a region selects it.
    selected_region: RwSignal<Option<String>>,
    /// The star settings (shared with the RC Astro section's Reduce), saved from here.
    stars: RwSignal<api::Stars>,
) -> impl IntoView {
    let layers =
        RwSignal::new(project.with_untracked(|p| p.as_ref().map(|p| p.adjust.clone()).unwrap_or_default()));
    let tone = RwSignal::new(project.with_untracked(|p| p.as_ref().map(|p| p.tone).unwrap_or_default()));
    let saved_tone = RwSignal::new(true);
    let saved_stars = RwSignal::new(true);
    // the star layer at the proxy's size, fetched when separation is first on
    let star_proxy = StoredValue::new_local(None::<Vec<f32>>);
    // the fully reduced star layer at the same size (Reduce blends towards it), once Reduce is used
    let reduced_proxy = StoredValue::new_local(None::<Vec<f32>>);
    let reduced_loading = RwSignal::new(false);
    // the preview's neighbourhood fields (for detail settings), keyed by star separation
    let fields = StoredValue::new_local(None::<(bool, adjust::Fields)>);
    // the full image's width (the fields' radii are in its pixels)
    let image_width = RwSignal::new(0usize);
    let star_loading = RwSignal::new(false);
    let show = RwSignal::new(true);
    // a layer shown on its own (not saved)
    let solo = RwSignal::new(None::<String>);
    let proxy = StoredValue::new_local(None::<Proxy>);
    let masks = StoredValue::new_local(HashMap::<String, (f64, Vec<u8>)>::new());
    // bumped when the proxy or a mask arrives, so the preview renders again
    let loaded = RwSignal::new(0u32);
    let saved = RwSignal::new(true);

    {
        let url = format!("/api/projects/{pid}/tiles/result/info.json");
        spawn_local(async move {
            if let Ok(i) = http::get::<api::PyramidInfo>(&url).await {
                image_width.try_set(i.width);
            }
        });
    }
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

    // the proxy rendered with the current settings: display values, `w x h`. `measure`: every
    // layer (no solo) and no colour boost, to measure the sky's own colour in
    let render_proxy = move |measure: bool| -> Option<(usize, usize, Vec<f32>)> {
        proxy.with_value(|px| {
            let px = px.as_ref()?;
            let (w, h) = (px.info.width, px.info.height);
            let only = if measure { None } else { solo.get_untracked() };
            let unboosted = |t: Tone| if measure { Tone { saturation: 0.0, ..t } } else { t };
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
                        tone: l.tone.map(unboosted),
                        params: l.params,
                        mask: l.region.as_ref().and_then(|r| {
                            let m = ms.get(r).map(|(_, m)| m.as_slice()).filter(|m| m.len() == w * h);
                            ok &= m.is_some();
                            m
                        }),
                    })
                    .collect();
                if !ok {
                    return None; // a mask is still on its way
                }
                let mut out = vec![0f32; w * h * 3];
                star_proxy.with_value(|sp| {
                    let star_layer = sp.as_deref().filter(|s| s.len() == w * h * 3);
                    let st = stars.get_untracked();
                    // neighbourhood fields (detail settings): cached per star separation
                    if adjust::needs_fields(&parts) {
                        let key = st.separate && star_layer.is_some();
                        if fields.with_value(|f| f.as_ref().map(|(k, _)| *k) != Some(key)) {
                            let scale = image_width.get_untracked().max(w) as f32 / w as f32;
                            let sep = star_layer.filter(|_| key);
                            // the proxy is the whole image: its coarse base is the server's
                            let c = adjust::coarse_fields(&px.rgb, sep, &px.info.stretch, w, h, scale);
                            let grid = adjust::Grid::image(w, h, 0);
                            let f = adjust::block_fields(&px.rgb, sep, &px.info.stretch, h, scale, &c, &grid);
                            fields.set_value(Some((key, f)));
                        }
                    }
                    fields.with_value(|f| {
                        reduced_proxy.with_value(|rp| {
                            let look = adjust::Look {
                                stretch: px.info.stretch,
                                tone: unboosted(tone.get_untracked()),
                                layers: &parts,
                                stars: star_layer.map(|s| (s, st)),
                                stars_reduced: rp.as_deref().filter(|r| r.len() == w * h * 3),
                                fields: f.as_ref().map(|(_, f)| f).filter(|_| adjust::needs_fields(&parts)),
                            };
                            adjust::render(&look, &px.rgb, 0, &adjust::Grid::image(w, h, 0), &mut out);
                        });
                    });
                });
                Some((w, h, out))
            })
        })
    };
    // render the preview, at most once per animation frame
    let scheduled = StoredValue::new(false);
    let draw = move || {
        scheduled.set_value(false);
        let Some(c) = canvas.get_untracked() else { return };
        let Some((w, h, out)) = render_proxy(false) else { return };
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
        if let (Some(ctx), Ok(img)) =
            (ctx, web_sys::ImageData::new_with_u8_clamped_array_and_sh(Clamped(&rgba), w as u32, h as u32))
        {
            let _ = ctx.put_image_data(&img, 0.0, 0.0);
        }
    };
    Effect::new(move |_| {
        layers.track();
        tone.track();
        stars.track();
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
        // a star view other than "all" is the canvas's alone (the tiles show the saved settings)
        let star_view_all = stars.with(|s| s.view == api::StarView::All);
        let key = (saved.get() && saved_tone.get() && saved_stars.get() && show.get() && star_view_all).then(
            || {
                let ls = layers.get();
                let versions: Vec<f64> = project.with(|p| {
                    let rs = p.as_ref().map(|p| p.regions.as_slice()).unwrap_or(&[]);
                    ls.iter()
                        .filter_map(|l| l.region.as_ref())
                        .filter_map(|r| rs.iter().find(|x| &x.id == r).map(|x| x.version))
                        .collect()
                });
                let only = solo.get();
                // the image itself changes when RC Astro's tools run on it
                let source = project.with(|p| p.as_ref().map_or(0.0, |p| p.rc_astro.version));
                let text = format!(
                    "{}{}{}{versions:?}{only:?}{source}",
                    serde_json::to_string(&ls).unwrap_or_default(),
                    serde_json::to_string(&tone.get()).unwrap_or_default(),
                    serde_json::to_string(&stars.get()).unwrap_or_default()
                );
                // FNV-1a
                let h = text
                    .bytes()
                    .fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
                match only {
                    Some(o) => format!("h={h:x}&only={o}"),
                    None => format!("h={h:x}"),
                }
            },
        );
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

    // the star layer, the first time separation is on
    {
        let pid = pid.clone();
        Effect::new(move |_| {
            if !stars.with(|s| s.separate)
                || star_proxy.with_value(Option::is_some)
                || star_loading.get_untracked()
            {
                return;
            }
            star_loading.set(true);
            let url = format!("/api/projects/{pid}/stars-proxy");
            spawn_local(async move {
                match http::get_bytes(&url).await {
                    Ok(b) if b.len() > 16 => {
                        let v: Vec<f32> = b[16..]
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|c| half::f16::from_le_bytes(*c).to_f32())
                            .collect();
                        if star_proxy.try_set_value(Some(v)).is_none() {
                            loaded.try_update(|n| *n += 1);
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        error.try_set(Some(e));
                    }
                }
                star_loading.try_set(false);
            });
        });
    }
    // the fully reduced star layer, the first time Reduce is used
    {
        let pid = pid.clone();
        Effect::new(move |_| {
            if !stars.with(|s| s.separate && s.reduce > 0.0)
                || reduced_proxy.with_value(Option::is_some)
                || reduced_loading.get_untracked()
            {
                return;
            }
            reduced_loading.set(true);
            let url = format!("/api/projects/{pid}/stars-reduced-proxy");
            spawn_local(async move {
                match http::get_bytes(&url).await {
                    Ok(b) if b.len() > 16 => {
                        let v: Vec<f32> = b[16..]
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|c| half::f16::from_le_bytes(*c).to_f32())
                            .collect();
                        if reduced_proxy.try_set_value(Some(v)).is_none() {
                            loaded.try_update(|n| *n += 1);
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        error.try_set(Some(e));
                    }
                }
                reduced_loading.try_set(false);
            });
        });
    }
    // save the star settings (not the view) half a second after the last change
    let stars_gen = StoredValue::new(0u64);
    {
        let pid = pid.clone();
        Effect::new(move |prev: Option<()>| {
            let st = stars.get();
            if prev.is_none() {
                return;
            }
            saved_stars.set(false);
            stars_gen.update_value(|g| *g += 1);
            let generation = stars_gen.get_value();
            let url = format!("/api/projects/{pid}/stars");
            spawn_local(async move {
                gloo_timers::future::TimeoutFuture::new(500).await;
                if stars_gen.try_get_value() != Some(generation) {
                    return;
                }
                match http::put_json::<_, Project>(&url, &st).await {
                    Ok(p) => {
                        project.try_update(|x| {
                            if let Some(x) = x {
                                x.stars = p.stars;
                            }
                        });
                        saved_stars.try_set(true);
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
    // the sky background's colour in the preview, inside a layer's region (the project's
    // stretch: the first Sky region), for the colour boost to work about
    let sky_hue = move |region: Option<String>| -> Option<[f32; 3]> {
        let region = region.or_else(|| {
            project.with_untracked(|p| {
                p.as_ref()?.regions.iter().find(|r| r.kind == RegionKind::Sky).map(|r| r.id.clone())
            })
        });
        let mask: Option<Vec<u8>> =
            region.as_ref().and_then(|r| masks.with_value(|m| m.get(r).map(|(_, v)| v.clone())));
        if region.is_some() && mask.is_none() {
            error.set(Some("the region's mask is still loading; try again in a moment".into()));
            return None;
        }
        // measured without any colour boost: the sky's own colour
        let hue = render_proxy(true).and_then(|(w, h, out)| {
            let mask = mask.as_deref().filter(|m| m.len() == w * h);
            adjust::tone::background_hue(&out, mask)
        });
        if hue.is_none() {
            error.set(Some("the preview is still loading, or there is too little sky to measure".into()));
        }
        hue
    };
    let pid_export = StoredValue::new(pid.clone());
    // the export's colour space, and the stack's source profile (if it has a usable one)
    let space = RwSignal::new(api::ExportSpace::Srgb);
    let source_profile = RwSignal::new(None::<String>);
    {
        let url = format!("/api/projects/{pid}/color");
        spawn_local(async move {
            if let Ok(c) = http::get::<api::ColorInfo>(&url).await {
                source_profile.try_set(c.source);
            }
        });
    }
    // building a full-resolution export takes a few seconds before the download starts: say so
    let export_note = RwSignal::new(None::<String>);
    let export_gen = StoredValue::new(0u32);
    let exporting = move |what: &'static str| {
        export_gen.update_value(|g| *g += 1);
        let generation = export_gen.get_value();
        export_note.set(Some(format!(
            "Preparing the {what} export (a few seconds); it is saved to your Downloads folder."
        )));
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(12_000).await;
            if export_gen.try_get_value() == Some(generation) {
                export_note.try_set(None);
            }
        });
    };
    let export_url = move |file: &str| {
        let q = match space.get() {
            api::ExportSpace::Srgb => "srgb",
            api::ExportSpace::DisplayP3 => "display-p3",
            api::ExportSpace::Source => "source",
        };
        format!("/api/projects/{}/export/{file}?space={q}", pid_export.get_value())
    };
    let new_region = RwSignal::new(String::new());
    // the open tab: a layer's id, or `None` for the stretch
    let tab = RwSignal::new(None::<String>);
    // the open tab's region becomes the one the region tools edit (and is drawn strongest)
    Effect::new(move |_| {
        let Some(id) = tab.get() else { return };
        let region =
            layers.with_untracked(|ls| ls.iter().find(|l| l.id == id).and_then(|l| l.region.clone()));
        if let Some(r) = region {
            selected_region.set(Some(r));
        }
    });
    // a removed region takes its layers with it (the server drops them too); show the stretch
    // if the open tab was one of them
    Effect::new(move |_| {
        let ids: Option<Vec<String>> =
            project.with(|p| p.as_ref().map(|p| p.regions.iter().map(|r| r.id.clone()).collect()));
        let Some(ids) = ids else { return };
        let gone = |l: &AdjustLayer| l.region.as_ref().is_some_and(|r| !ids.contains(r));
        if layers.with_untracked(|ls| ls.iter().any(gone)) {
            let open_gone = layers.with_untracked(|ls| {
                ls.iter().any(|l| gone(l) && tab.get_untracked().as_ref() == Some(&l.id))
            });
            layers.update(|ls| ls.retain(|l| !gone(l)));
            if open_gone {
                tab.set(None);
            }
        }
    });
    let add_layer = move |region: Option<String>| {
        let id = format!("{:x}", (js_sys::Math::random() * 1e12) as u64);
        // trees against the sky start with the sky's settings: their soft, wind-blurred edges
        // then darken with the sky instead of standing out as a pale band
        let kind_of = |rid: &String| {
            project.with_untracked(|p| {
                p.as_ref().and_then(|p| p.regions.iter().find(|r| &r.id == rid).map(|r| r.kind))
            })
        };
        let start = match region.as_ref().and_then(kind_of) {
            Some(RegionKind::Trees) => layers.with_untracked(|ls| {
                ls.iter()
                    .find(|l| l.region.as_ref().and_then(kind_of) == Some(RegionKind::Sky))
                    .map(|l| (l.params, l.tone))
            }),
            _ => None,
        };
        let (params, tone) = start.unwrap_or_default();
        tab.set(Some(id.clone()));
        layers.update(|ls| ls.push(AdjustLayer { id, region, enabled: true, params, tone }));
    };
    let add = move |_| add_layer(Some(new_region.get_untracked()).filter(|r| !r.is_empty()));
    // a new region gets an adjustment layer (a tab) at once; a removed one takes its layers
    // with it (above). Trees start from the sky's settings (`add_layer`)
    let known =
        StoredValue::new(project.with_untracked(|p| {
            p.as_ref().map(|p| p.regions.iter().map(|r| r.id.clone()).collect::<Vec<_>>())
        }));
    Effect::new(move |_| {
        let regions: Option<Vec<String>> =
            project.with(|p| p.as_ref().map(|p| p.regions.iter().map(|r| r.id.clone()).collect()));
        let Some(regions) = regions else { return };
        let before = known.get_value();
        known.set_value(Some(regions.clone()));
        let Some(before) = before else { return }; // the first list: nothing is new
        for rid in regions.iter().filter(|r| !before.contains(r)) {
            if !layers.with_untracked(|ls| ls.iter().any(|l| l.region.as_ref() == Some(rid))) {
                add_layer(Some(rid.clone()));
            }
        }
    });
    // fit a layer's sky background on the proxy, inside its region (keeps strength and neutral)
    let fit_background = move |id: String, degree: u8| {
        let Some(layer) = layers.with_untracked(|ls| ls.iter().find(|l| l.id == id).cloned()) else { return };
        let mask: Option<Vec<u8>> =
            layer.region.as_ref().and_then(|r| masks.with_value(|m| m.get(r).map(|(_, v)| v.clone())));
        if layer.region.is_some() && mask.is_none() {
            error.set(Some("the region's mask is still loading; try again in a moment".into()));
            return;
        }
        let fitted = proxy.with_value(|px| {
            let px = px.as_ref()?;
            let (w, h, st) = (px.info.width, px.info.height, px.info.stretch);
            let off = st.bg.map(|b| b * 0.9);
            let inv = 1.0 / st.top.max(1e-12);
            let norm: Vec<f32> = px
                .rgb
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| [0, 1, 2].map(|c| (p[c] - off[c]).max(0.0) * inv))
                .collect();
            adjust::background::fit(&norm, w, h, mask.as_deref(), degree)
        });
        match fitted {
            Some(mut bg) => {
                if let Some(old) = layer.params.background {
                    (bg.strength, bg.neutral) = (old.strength, old.neutral);
                }
                layers.update(|ls| {
                    if let Some(l) = ls.iter_mut().find(|l| l.id == id) {
                        l.params.background = Some(bg);
                    }
                });
            }
            None => error.set(Some(
                "not enough of the region to sample a background (or the preview is loading)".into(),
            )),
        }
    };
    let region_name = move |rid: &Option<String>| match rid {
        None => "Whole image".to_string(),
        Some(r) => regions
            .with(|rs| rs.iter().find(|x| &x.id == r).map_or("(missing region)".into(), |x| x.name.clone())),
    };

    view! {
        <details class="adjust" open>
            // a tick on every slider's track at its default (0 for all settings)
            <datalist id="adjust-default"><option value="0"></option></datalist>
            <datalist id="background-default"><option value="1"></option></datalist>
            <summary><h3 class="inline">"Adjustments"</h3>
                <span class="muted small">{move || if proxy.with_value(Option::is_none) && loaded.get() == 0 { "loading the preview…" } else if saved.get() && saved_tone.get() && saved_stars.get() { "" } else { "saving…" }}</span>
            </summary>
            <div class="row small">
                <label class="small" title="Before / after">
                    <input type="checkbox" prop:checked=move || show.get() on:change=move |ev| show.set(event_target_checked(&ev))/>
                    " Show edits"
                </label>
            </div>
            // one tab for the stretch and one per layer (in the order they apply)
            <div class="tabs">
                <button class:active=move || tab.get().is_none() on:click=move |_| tab.set(None)
                    title="The stretch to display values, for the whole image">"Stretch"</button>
                <button class:active=move || tab.get().as_deref() == Some(STARS_TAB) on:click=move |_| tab.set(Some(STARS_TAB.to_string()))
                    title="Stars on their own: sky edits without them, and star reduction">"Stars"</button>
                <For each=move || layers.get() key=|l| (l.id.clone(), l.region.clone(), l.enabled) let:l>
                    {
                        let id = l.id.clone();
                        let id2 = id.clone();
                        view! {
                            <button class:active=move || tab.get().as_ref() == Some(&id) class:off=!l.enabled
                                on:click=move |_| tab.set(Some(id2.clone()))>{region_name(&l.region)}</button>
                        }
                    }
                </For>
            </div>
            <div class="row small add-layer">
                <select on:change=move |ev| new_region.set(event_target_value(&ev)) title="The region the new layer adjusts">
                    <option value="">"Whole image"</option>
                    {move || regions.get().into_iter().map(|r| view! { <option value=r.id.clone()>{r.name.clone()}</option> }).collect_view()}
                </select>
                <button class="primary small" on:click=add>"+ Layer"</button>
            </div>
            <div class="layer stars" style:display=move || if tab.get().as_deref() == Some(STARS_TAB) { "block" } else { "none" }>
                <div class="row">
                    <label title="Take the stars out before the layers (so sky edits leave them alone) and add them back after">
                        <input type="checkbox" prop:checked=move || stars.with(|s| s.separate)
                            on:change=move |ev| { let on = event_target_checked(&ev); stars.update(|s| s.separate = on) }/>
                        " Separate stars"
                    </label>
                    <span class="muted small">{move || if star_loading.get() { "finding the stars…" } else { "" }}</span>
                    <span class="spacer"></span>
                    <button class="small" title="Back to the defaults (separation stays as it is)"
                        on:click=move |_| stars.update(|s| *s = api::Stars { separate: s.separate, ..Default::default() })>"Reset"</button>
                </div>
                <div class="row small">
                    <span class="muted">"View:"</span>
                    {[(api::StarView::All, "Both", "The image"), (api::StarView::Starless, "Starless", "The image without its stars"),
                      (api::StarView::Stars, "Stars only", "Just the stars")]
                        .into_iter().map(|(v, l, title)| view! {
                            <button class="small" class:active=move || stars.with(|s| s.view == v) title=title
                                disabled=move || !stars.with(|s| s.separate)
                                on:click=move |_| stars.update(|s| s.view = v)>{l}</button>
                        }).collect_view()}
                </div>
                <div class="sliders">
                    {[("Reduce", (|s| &mut s.reduce) as fn(&mut api::Stars) -> &mut f32, 0.0f32, 1.0f32, 0.01f32,
                        "Shrink the stars: their dim halos fade much more than their cores"),
                      ("Brightness", |s| &mut s.brightness, -2.0, 2.0, 0.05, "The stars' brightness, in stops"),
                      ("Colour", |s| &mut s.saturation, -1.0, 1.0, 0.01, "The stars' colour saturation")]
                        .into_iter().map(|(label, field, lo, hi, step, help)| {
                            let value = move || { let mut s = stars.get(); *field(&mut s) };
                            view! {
                                <label class="slider" title=format!("{help} (double-click to reset)")
                                   >
                                    <span>{label}</span>
                                    <input type="range" min=lo max=hi step=step list="adjust-default"
                                        disabled=move || !stars.with(|s| s.separate)
                                        prop:value=move || value().to_string()
                                        on:input=move |ev| { let v: f32 = event_target_value(&ev).parse().unwrap_or(0.0); stars.update(|s| *field(s) = v) }
                                        on:dblclick=move |_| stars.update(|s| *field(s) = 0.0)/><crate::fine::Steppers/>
                                    <span class="num">{move || format!("{:+.2}", value())}</span>
                                </label>
                            }
                        }).collect_view()}
                </div>
                <p class="muted small">{move || if project.with(|p| p.as_ref().is_some_and(|p| p.rc_astro.applied.iter().any(|s| s.product == "sxt"))) {
                    "The stars come from StarXTerminator (in the sky only); everything else stays in the starless image."
                } else {
                    "The stars come from the stack itself (small bright points in the sky); everything else, the Milky Way and the treeline included, stays in the starless image."
                }}</p>
            </div>
            <div class="layer stretch" style:display=move || if tab.get().is_none() { "block" } else { "none" }>
                <StretchControls tone=tone set=Callback::new(move |t| tone.set(t)) key="global".to_string()
                    sky_hue=Callback::new(move |()| sky_hue(None))
                    title="Stretch" help="From linear light to display values, after the layers; a layer can have its own"/>
                <Show when=move || layers.with(Vec::is_empty)>
                    <p class="muted small">"No layers yet. Add one for the whole image or for a region; layers apply in order, first tab first."</p>
                </Show>
            </div>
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
                    let shown = {
                        let id = l.id.clone();
                        move || if tab.get().as_ref() == Some(&id) { "block" } else { "none" }
                    };
                    view! {
                        <div class="layer" style:display=shown>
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
                                <button class="small" on:click=move |_| { layers.update(|ls| ls.retain(|x| x.id != rm)); tab.set(None) }>"Remove"</button>
                            </div>
                            <div class="sliders">
                                {FIELDS.iter().map(|&(label, field, lo, hi, step, help)| {
                                    let (w, g) = (w3.clone(), get.clone());
                                    let value = move || g().map_or(0.0, |mut x| *field(&mut x.params));
                                    let value2 = value.clone();
                                    let wreset = w.clone();
                                    view! {
                                        <label class="slider" title=format!("{help} (double-click to reset)")
                                           >
                                            <span>{label}</span>
                                            <input type="range" min=lo max=hi step=step list="adjust-default" prop:value=move || value().to_string()
                                                on:input=move |ev| { let v: f32 = event_target_value(&ev).parse().unwrap_or(0.0); w(&|x| *field(&mut x.params) = v) }
                                                on:dblclick=move |_| wreset(&|x| *field(&mut x.params) = 0.0)/><crate::fine::Steppers/>
                                            <span class="num">{move || format!("{:+.2}", value2())}</span>
                                        </label>
                                    }
                                }).collect_view()}
                            </div>
                            {
                                let (g, w) = (get.clone(), w3.clone());
                                let curve = Signal::derive({let g = g.clone(); move || g().map(|x| x.params.curve).unwrap_or_default()});
                                let set_curve = Callback::new({let w = w.clone(); move |c: api::ToneCurve| w(&|x| x.params.curve = c)});
                                let hsl_mode = RwSignal::new(1usize); // 0 hue, 1 saturation, 2 luminance
                                let (w_r, w_h, w_s) = (w.clone(), w.clone(), w.clone());
                                let (g_h, g_s) = (g.clone(), g.clone());
                                let (w_d, g_d) = (w.clone(), g.clone());
                                view! {
                                    <details class="sub" open=move || false
                                       >
                                        <summary title="A curve on the brightness (colours kept): drag points, click to add, double-click to remove">"Tone curve"</summary>
                                        <CurveEditor curve set=set_curve/>
                                        <button class="small" on:click=move |_| w_r(&|x| x.params.curve = Default::default())>"Straight"</button>
                                    </details>
                                    <details class="sub"
                                       >
                                        <summary title="Hue, saturation and luminance per colour band">"Colour by hue"</summary>
                                        <div class="row small">
                                            {["Hue", "Saturation", "Luminance"].into_iter().enumerate().map(|(k, l)| view! {
                                                <button class="small" class:active=move || hsl_mode.get() == k on:click=move |_| hsl_mode.set(k)>{l}</button>
                                            }).collect_view()}
                                        </div>
                                        <div class="sliders">
                                            {adjust::color::BAND_NAMES.iter().enumerate().map(|(b, name)| {
                                                let (w, g) = (w_h.clone(), g_h.clone());
                                                let value = move || g().map_or(0.0, |x| x.params.hsl.bands[b][hsl_mode.get()]);
                                                let value2 = value.clone();
                                                let wr = w.clone();
                                                view! {
                                                    <label class="slider" title="Double-click to reset">
                                                        <span class=format!("band band-{b}")>{*name}</span>
                                                        <input type="range" min="-1" max="1" step="0.01" list="adjust-default"
                                                            prop:value=move || value().to_string()
                                                            on:input=move |ev| { let v: f32 = event_target_value(&ev).parse().unwrap_or(0.0); let k = hsl_mode.get_untracked(); w(&|x| x.params.hsl.bands[b][k] = v) }
                                                            on:dblclick=move |_| { let k = hsl_mode.get_untracked(); wr(&|x| x.params.hsl.bands[b][k] = 0.0) }/><crate::fine::Steppers/>
                                                        <span class="num">{move || format!("{:+.2}", value2())}</span>
                                                    </label>
                                                }
                                            }).collect_view()}
                                        </div>
                                    </details>
                                    <details class="sub">
                                        <summary title="Noise reduction, sharpening and local contrast (fine effects show when zoomed in)">"Detail"</summary>
                                        <div class="sliders">
                                            {[("Noise", (|d| &mut d.denoise) as fn(&mut api::Detail) -> &mut f32, 0.0f32, 1.0f32,
                                                "Smooth fine grain in the brightness (stars and edges kept)"),
                                              ("Colour noise", |d| &mut d.color_denoise, 0.0, 1.0, "Smooth colour blotches (brightness kept)"),
                                              ("Sharpen", |d| &mut d.sharpen, -1.0, 2.0, "Fine-scale sharpening (1 px); below 0 softens instead (−1: the fine detail blurred away); see it at 1:1"),
                                              ("Soften", |d| &mut d.soften, 0.0, 1.0, "Blur the region (about 4 px, brightness and colour): fuzz it; separated stars stay sharp"),
                                              ("Local contrast", |d| &mut d.clarity, -1.0, 3.0, "Large-scale contrast (25 px): structure in the Milky Way; above 1 for a strongly processed look")]
                                                .into_iter().map(|(label, field, lo, hi, help)| {
                                                    let (w, g) = (w_d.clone(), g_d.clone());
                                                    let value = move || g().map_or(0.0, |mut x| *field(&mut x.params.detail));
                                                    let value2 = value.clone();
                                                    let wr = w.clone();
                                                    view! {
                                                        <label class="slider" title=format!("{help} (double-click to reset)")
                                                           >
                                                            <span>{label}</span>
                                                            <input type="range" min=lo max=hi step="0.01" list="adjust-default"
                                                                prop:value=move || value().to_string()
                                                                on:input=move |ev| { let v: f32 = event_target_value(&ev).parse().unwrap_or(0.0); w(&|x| *field(&mut x.params.detail) = v) }
                                                                on:dblclick=move |_| wr(&|x| *field(&mut x.params.detail) = 0.0)/><crate::fine::Steppers/>
                                                            <span class="num">{move || format!("{:+.2}", value2())}</span>
                                                        </label>
                                                    }
                                                }).collect_view()}
                                        </div>
                                    </details>
                                    <label class="slider" title="Green-cast removal (SCNR, average neutral): green capped at the mean of red and blue (double-click to reset)"
                                       >
                                        <span>"Remove green"</span>
                                        <input type="range" min="0" max="1" step="0.01" list="adjust-default"
                                            prop:value={let g = g_s.clone(); move || g().map_or(0.0, |x| x.params.scnr).to_string()}
                                            on:input={let w = w_s.clone(); move |ev| { let v: f32 = event_target_value(&ev).parse().unwrap_or(0.0); w(&|x| x.params.scnr = v) }}
                                            on:dblclick={let w = w_s.clone(); move |_| w(&|x| x.params.scnr = 0.0)}/><crate::fine::Steppers/>
                                        <span class="num">{let g = g_s.clone(); move || format!("{:.2}", g().map_or(0.0, |x| x.params.scnr))}</span>
                                    </label>
                                }
                            }
                            {
                                let (g, w) = (get.clone(), w3.clone());
                                let id = l.id.clone();
                                let degree = RwSignal::new(get().and_then(|x| x.params.background).map_or(2, |b| b.degree));
                                let has = {let g = g.clone(); move || g().is_some_and(|x| x.params.background.is_some())};
                                let bg = {let g = g.clone(); move || g().and_then(|x| x.params.background)};
                                let bg2 = bg.clone();
                                let (w_s, w_n, w_c) = (w.clone(), w.clone(), w.clone());
                                let id2 = id.clone();
                                view! {
                                    <div class="row small background">
                                        <span title="A smooth surface fitted to this layer's region (stars and the Milky Way core ignored) and taken out: light pollution, gradients">"Sky background:"</span>
                                        <button class="small" title="Fit the background in this layer's region (best on the sky)"
                                            on:click=move |_| fit_background(id.clone(), degree.get_untracked())>
                                            {let has = has.clone(); move || if has() { "Refit" } else { "Fit" }}
                                        </button>
                                        <select title="Smoothness: 1 = a tilt, 2 = a bowl (default), 3–4 = more shapes (they also take more of the Milky Way)"
                                            on:change=move |ev| {
                                                degree.set(event_target_value(&ev).parse().unwrap_or(2));
                                                if has() { fit_background(id2.clone(), degree.get_untracked()) }
                                            }>
                                            {[1u8, 2, 3, 4].into_iter().map(|d| view! {
                                                <option value=d.to_string() selected=move || degree.get() == d>{format!("degree {d}")}</option>
                                            }).collect_view()}
                                        </select>
                                        <Show when={let bg = bg.clone(); move || bg().is_some()} fallback=|| view! { <span class="muted">"not fitted"</span> }>
                                            <label class="slider inline" title="How much of the gradient to take out (less keeps some twilight glow); double-click for all">
                                                <span>"Strength"</span>
                                                <input type="range" min="0" max="1" step="0.01" list="background-default"
                                                    prop:value={let bg = bg2.clone(); move || bg().map_or(1.0, |b| b.strength).to_string()}
                                                    on:input={let w = w_s.clone(); move |ev| { let v: f32 = event_target_value(&ev).parse().unwrap_or(1.0); w(&|x| if let Some(b) = &mut x.params.background { b.strength = v }) }}
                                                    on:dblclick={let w = w_s.clone(); move |_| w(&|x| if let Some(b) = &mut x.params.background { b.strength = 1.0 })}/><crate::fine::Steppers/>
                                                <span class="num">{let bg = bg2.clone(); move || format!("{:.2}", bg().map_or(1.0, |b| b.strength))}</span>
                                            </label>
                                            <label title="Also make the background grey (equal channels)">
                                                <input type="checkbox" prop:checked={let bg = bg2.clone(); move || bg().is_some_and(|b| b.neutral)}
                                                    on:change={let w = w_n.clone(); move |ev| { let on = event_target_checked(&ev); w(&|x| if let Some(b) = &mut x.params.background { b.neutral = on }) }}/>
                                                " Neutral"
                                            </label>
                                            <button class="small" title="Remove the background correction" on:click={let w = w_c.clone(); move |_| w(&|x| x.params.background = None)}>"Clear"</button>
                                        </Show>
                                    </div>
                                }
                            }
                            <label class="small own-stretch" title="Give this layer's region its own stretch, replacing the global one there (blended at soft edges)"
                               >
                                <input type="checkbox" prop:checked={let g = get.clone(); move || g().is_some_and(|x| x.tone.is_some())}
                                    on:change={let w = w3.clone(); move |ev| {
                                        let on = event_target_checked(&ev);
                                        // starts as a copy of the global stretch: no visible change until edited
                                        let global = tone.get_untracked();
                                        w(&|x| x.tone = on.then_some(x.tone.unwrap_or(global)))
                                    }}/>
                                " Own stretch"
                            </label>
                            <Show when={let g = get.clone(); move || g().is_some_and(|x| x.tone.is_some())}>
                                {
                                    let (g, w) = (get.clone(), w3.clone());
                                    view! {
                                        <div class="own">
                                            <StretchControls
                                                tone=Signal::derive(move || g().and_then(|x| x.tone).unwrap_or_default())
                                                set=Callback::new({let w = w.clone(); move |t: Tone| w(&|x| x.tone = Some(t))})
                                                key=format!("layer-{}", l.id) title="Own stretch"
                                                sky_hue=Callback::new({let r = l.region.clone(); move |()| sky_hue(r.clone())})
                                                help="This region's stretch, instead of the global one"/>
                                        </div>
                                    }
                                }
                            </Show>
                        </div>
                    }
                }
            </For>
        </details>
        // the export, last in the panel: the image with every edit above
        <details class="export-box">
            <summary><h3 class="inline">"Export"</h3>
                <span class="muted small">" full resolution, with the saved edits"</span></summary>
                <div class="row small">
                                    <a class="button small" class:disabled=move || !(saved.get() && saved_tone.get() && saved_stars.get()) href=move || export_url("export.jpg") download=""
                        on:click=move |_| exporting("JPEG")
                        title="Full resolution with the saved adjustments, as JPEG">"JPEG"</a>
                    <a class="button small" class:disabled=move || !(saved.get() && saved_tone.get() && saved_stars.get()) href=move || export_url("export.tif") download=""
                        on:click=move |_| exporting("16-bit TIFF")
                        title="Full resolution with the saved adjustments, as a 16-bit TIFF">"16-bit TIFF"</a>
                    <select title="The export's colour space (its ICC profile is embedded)" on:change=move |ev| {
                        space.set(match event_target_value(&ev).as_str() {
                            "display-p3" => api::ExportSpace::DisplayP3,
                            "source" => api::ExportSpace::Source,
                            _ => api::ExportSpace::Srgb,
                        });
                    }>
                        <option value="srgb" selected=move || space.get() == api::ExportSpace::Srgb>"sRGB"</option>
                        <option value="display-p3" selected=move || space.get() == api::ExportSpace::DisplayP3>"Display P3"</option>
                        {move || source_profile.get().map(|name| view! {
                            <option value="source" selected=move || space.get() == api::ExportSpace::Source>{format!("Source: {name}")}</option>
                        })}
                    </select>
                </div>
                {move || export_note.get().map(|t| view! { <p class="muted small export-note">{t}</p> })}
        </details>
    }
}
