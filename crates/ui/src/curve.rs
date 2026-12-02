//! A tone-curve editor: drag points, click the curve's box to add one (up to 8), double-click
//! a point to remove it. The curve is drawn with the engine's own interpolation.

use adjust::color::CurveLut;
use api::ToneCurve;

use leptos::prelude::*;

const SIZE: f64 = 200.0;

#[component]
pub fn CurveEditor(#[prop(into)] curve: Signal<ToneCurve>, set: Callback<ToneCurve>) -> impl IntoView {
    let svg = NodeRef::<leptos::svg::Svg>::new();
    let dragging = RwSignal::new(None::<usize>);
    // the points shown: the curve's, or the two ends of a straight line
    let points = move || {
        let c = curve.get();
        if c.n >= 2 { c.pts[..c.n as usize].to_vec() } else { vec![[0.0, 0.0], [1.0, 1.0]] }
    };
    let store = move |mut pts: Vec<[f32; 2]>| {
        pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
        let mut c = ToneCurve { n: pts.len().min(8) as u8, ..Default::default() };
        c.pts[..c.n as usize].copy_from_slice(&pts[..c.n as usize]);
        set.run(c);
    };
    // pointer position as curve coordinates (0..1, y up)
    let at = move |ev: &leptos::ev::PointerEvent| -> Option<[f32; 2]> {
        let r = svg.get_untracked()?.get_bounding_client_rect();
        let x = ((ev.client_x() as f64 - r.left()) / r.width()).clamp(0.0, 1.0);
        let y = (1.0 - (ev.client_y() as f64 - r.top()) / r.height()).clamp(0.0, 1.0);
        Some([x as f32, y as f32])
    };
    let path = move || {
        let pts = points();
        let mut c = ToneCurve { n: pts.len() as u8, ..Default::default() };
        c.pts[..pts.len()].copy_from_slice(&pts);
        let lut = CurveLut::new(&c);
        (0..=100)
            .map(|k| {
                let x = k as f32 / 100.0;
                let y = lut.as_ref().map_or(x, |l| l.at(x));
                format!(
                    "{}{:.1},{:.1}",
                    if k == 0 { "M" } else { " L" },
                    x as f64 * SIZE,
                    (1.0 - y as f64) * SIZE
                )
            })
            .collect::<String>()
    };
    let on_down = move |ev: leptos::ev::PointerEvent| {
        let Some(p) = at(&ev) else { return };
        if let Some(el) = svg.get_untracked() {
            let _ = el.set_pointer_capture(ev.pointer_id());
        }
        let pts = points();
        // grab the nearest point within reach, else add one
        let near = pts
            .iter()
            .enumerate()
            .map(|(i, q)| (i, (q[0] - p[0]).hypot(q[1] - p[1])))
            .filter(|(_, d)| *d < 0.06)
            .min_by(|a, b| a.1.total_cmp(&b.1));
        match near {
            Some((i, _)) => dragging.set(Some(i)),
            None if pts.len() < 8 => {
                let mut pts = pts;
                pts.push(p);
                pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
                let i = pts.iter().position(|q| *q == p).unwrap_or(0);
                store(pts);
                dragging.set(Some(i));
            }
            None => {}
        }
    };
    let on_move = move |ev: leptos::ev::PointerEvent| {
        let (Some(i), Some(p)) = (dragging.get_untracked(), at(&ev)) else { return };
        let mut pts = points();
        if i >= pts.len() {
            return;
        }
        // keep the order: a point stays between its neighbours
        let lo = if i > 0 { pts[i - 1][0] + 0.01 } else { 0.0 };
        let hi = if i + 1 < pts.len() { pts[i + 1][0] - 0.01 } else { 1.0 };
        pts[i] = [p[0].clamp(lo, hi.max(lo)), p[1]];
        store(pts);
    };
    let on_up = move |_| dragging.set(None);
    let on_dbl = move |ev: leptos::ev::MouseEvent| {
        let Some(el) = svg.get_untracked() else { return };
        let r = el.get_bounding_client_rect();
        let p = [
            ((ev.client_x() as f64 - r.left()) / r.width()) as f32,
            (1.0 - (ev.client_y() as f64 - r.top()) / r.height()) as f32,
        ];
        let mut pts = points();
        if let Some(i) = pts.iter().position(|q| (q[0] - p[0]).hypot(q[1] - p[1]) < 0.06)
            && pts.len() > 2
        {
            pts.remove(i);
            store(pts);
        }
    };
    view! {
        <svg class="curve" node_ref=svg viewBox=format!("0 0 {SIZE} {SIZE}")
            on:pointerdown=on_down on:pointermove=on_move on:pointerup=on_up on:pointercancel=on_up on:dblclick=on_dbl>
            <rect width=SIZE height=SIZE class="bg"/>
            {(1..4).map(|k| {
                let v = SIZE * k as f64 / 4.0;
                view! { <line x1=v y1="0" x2=v y2=SIZE class="grid"/><line x1="0" y1=v x2=SIZE y2=v class="grid"/> }
            }).collect_view()}
            <line x1="0" y1=SIZE x2=SIZE y2="0" class="diag"/>
            <path d=path class="line"/>
            {move || points().into_iter().map(|p| view! {
                <circle cx=p[0] as f64 * SIZE cy=(1.0 - p[1] as f64) * SIZE r="4.5" class="pt"/>
            }).collect_view()}
        </svg>
    }
}
