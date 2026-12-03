//! Stretch controls (black and white points, Asinh or GHS, keep colour, colour boost), for
//! the project's stretch and for a layer's own.

use api::{Curve, Tone};
use leptos::prelude::*;

const COMMON: [Slider; 2] = [
    (
        "Black point",
        |t| &mut t.black,
        (0.0, 0.5, 0.002, 0.0),
        "Set to black (fraction of the reference white)",
    ),
    ("White point", |t| &mut t.white, (0.2, 3.0, 0.01, 1.0), "Set to white (1 = the 99.8th percentile)"),
];

const GHS: [Slider; 5] = [
    ("Stretch D", |t| &mut t.ghs.d, (0.0, 10.0, 0.05, 0.0), "Stretch factor ln(D + 1); 0 = none"),
    (
        "Intensity b",
        |t| &mut t.ghs.b,
        (-5.0, 15.0, 0.1, 0.0),
        "Local intensity: how tightly contrast concentrates at SP",
    ),
    (
        "Symmetry SP",
        |t| &mut t.ghs.sp,
        (0.0, 1.0, 0.001, 0.0),
        "The level that gets the most contrast (put it at the sky background)",
    ),
    ("Shadows LP", |t| &mut t.ghs.lp, (0.0, 1.0, 0.001, 0.0), "Shadow protection: linear below (≤ SP)"),
    ("Highlights HP", |t| &mut t.ghs.hp, (0.0, 1.0, 0.001, 1.0), "Highlight protection: linear above (≥ SP)"),
];

const SATURATION: Slider = (
    "Colour boost",
    |t| &mut t.saturation,
    (-1.0, 2.0, 0.01, 0.0),
    "Colour of the stretched mid-tones (the Milky Way, airglow); the dark background, the highlights and separated stars are spared",
);

/// One slider: label, field, (min, max, step, default), help.
type Slider = (&'static str, fn(&mut Tone) -> &mut f32, (f32, f32, f32, f32), &'static str);

#[component]
pub fn StretchControls(
    #[prop(into)] tone: Signal<Tone>,
    set: Callback<Tone>,
    /// Measures the sky background's colour (for the colour boost to work about).
    sky_hue: Callback<(), Option<[f32; 3]>>,
    /// Unique per instance (the sliders' default-tick lists are named after it).
    key: String,
    title: &'static str,
    help: &'static str,
) -> impl IntoView {
    let update = move |f: &dyn Fn(&mut Tone)| {
        let mut t = tone.get_untracked();
        f(&mut t);
        set.run(t);
    };
    let curve_is = move |c: Curve| tone.with(|t| t.curve == c);
    // advanced settings show when asked for, or when set away from their defaults
    let advanced = crate::project::advanced();
    let show_if = move |in_use: bool| if advanced.get() || in_use { "" } else { "none" };
    let slider = {
        let key = key.clone();
        move |(label, field, (lo, hi, step, default), help): Slider| {
            let value = move || {
                let mut t = tone.get();
                *field(&mut t)
            };
            let list = format!("{key}-{}", label.to_lowercase().replace(' ', "-"));
            // the black and white points are advanced (unless moved)
            let basic = !matches!(label, "Black point" | "White point");
            view! {
                <label class="slider" title=format!("{help} (double-click to reset)")
                    style:display=move || show_if(basic || value() != default)>
                    <span>{label}</span>
                    <input type="range" min=lo max=hi step=step list=list.clone() prop:value=move || value().to_string()
                        on:input=move |ev| { let v: f32 = event_target_value(&ev).parse().unwrap_or(default); update(&|t| *field(t) = v) }
                        on:dblclick=move |_| update(&|t| *field(t) = default)/>
                    <span class="num">{move || format!("{:.3}", value())}</span>
                    <datalist id=list><option value=default.to_string()></option></datalist>
                </label>
            }
        }
    };
    let strength_list = format!("{key}-strength");
    let keep_list = format!("{key}-keep-colour");
    let ghs_slider = slider.clone();
    let sat_slider = slider.clone();
    view! {
        <div class="row">
            <strong title=help>{title}</strong>
            <span class="curve-choice" style:display=move || show_if(!curve_is(Curve::Asinh))>
            <button class="small" class:active=move || curve_is(Curve::Asinh) on:click=move |_| update(&|t| t.curve = Curve::Asinh)
                title="Arcsinh: lifts faint light, compresses bright; one strength">"Asinh"</button>
            <button class="small" class:active=move || curve_is(Curve::Ghs) on:click=move |_| update(&|t| t.curve = Curve::Ghs)
                title="Generalized Hyperbolic Stretch: puts contrast where you choose (SP), with shadow and highlight protection">"GHS"</button>
            </span>
            <span class="spacer"></span>
            <button class="small" on:click=move |_| set.run(Tone::default()) title="Back to the default stretch">"Reset"</button>
        </div>
        <div class="sliders">
            {COMMON.into_iter().map(slider).collect_view()}
            <Show when=move || curve_is(Curve::Asinh)>
                <label class="slider" title="Stretch strength k (logarithmic slider; double-click to reset to 8)">
                    <span>"Strength"</span>
                    <input type="range" min="-0.7" max="6.2" step="0.01" list=strength_list.clone()
                        prop:value=move || tone.with(|t| t.factor.ln()).to_string()
                        on:input=move |ev| { let v: f32 = event_target_value(&ev).parse().unwrap_or(8f32.ln()); update(&|t| t.factor = v.exp()) }
                        on:dblclick=move |_| update(&|t| t.factor = 8.0)/>
                    <span class="num">{move || format!("{:.1}", tone.with(|t| t.factor))}</span>
                    <datalist id=strength_list.clone()><option value=8f32.ln().to_string()></option></datalist>
                </label>
            </Show>
            <Show when=move || curve_is(Curve::Ghs)>
                {GHS.into_iter().map(ghs_slider.clone()).collect_view()}
            </Show>
            <label class="slider" title="0: stretch each channel (colours wash out as they brighten); 1: stretch the brightness and keep each pixel's colour ratios (double-click to reset)">
                <span>"Keep colour"</span>
                <input type="range" min="0" max="1" step="0.01" list=keep_list.clone()
                    prop:value=move || tone.with(|t| t.keep()).to_string()
                    on:input=move |ev| { let v: f32 = event_target_value(&ev).parse().unwrap_or(0.0); update(&|t| { t.keep_color = v; t.preserve_color = false; }) }
                    on:dblclick=move |_| update(&|t| { t.keep_color = 0.0; t.preserve_color = false; })/>
                <span class="num">{move || format!("{:.2}", tone.with(|t| t.keep()))}</span>
                <datalist id=keep_list.clone()><option value="0"></option></datalist>
            </label>
            {sat_slider(SATURATION)}
            <div class="row small" title="What the colour boost pushes colours away from: grey, or the sky background's colour (then a blue twilight sky stays as it is and only what differs from it, the Milky Way and airglow, gains colour)">
                <span class="muted">"Boost about"</span>
                <button class="small" class:active=move || tone.with(|t| t.sat_about.is_none())
                    on:click=move |_| update(&|t| t.sat_about = None)>"Grey"</button>
                <button class="small" class:active=move || tone.with(|t| t.sat_about.is_some())
                    title="Measure the sky background's colour in the preview (click again to measure again)"
                    on:click=move |_| if let Some(h) = sky_hue.run(()) { update(&|t| t.sat_about = Some(h)) }>"Sky"</button>
                {move || tone.with(|t| t.sat_about).map(|a| {
                    let k = 0.35;
                    let c = a.map(|v| ((v * k).clamp(0.0, 1.0) * 255.0) as u8);
                    view! { <span class="swatch" title="The measured sky colour"
                        style=format!("background: rgb({}, {}, {})", c[0], c[1], c[2])></span> }
                })}
            </div>
        </div>
    }
}
