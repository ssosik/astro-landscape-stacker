//! Fine control of every slider: **Option + scroll** over a slider (its row, too) moves it one
//! step per notch (with **Shift**, ten), and the **▲ ▼** buttons beside it one step per click
//! (held: repeating). Both act like dragging it: an `input` event per step and a `change` when
//! done, so the slider's own handlers apply and save as usual. Plain scrolling still scrolls.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gloo_timers::callback::{Interval, Timeout};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{Element, HtmlInputElement};

/// Scroll distance (pixels) for one step: a mouse wheel's notch, or a short trackpad swipe.
const NOTCH_PX: f64 = 40.0;

/// ▲ ▼ beside a slider (placed right after its range input): one step per click, repeating
/// while held.
#[component]
pub fn Steppers() -> impl IntoView {
    let node = NodeRef::<leptos::html::Span>::new();
    let timers = StoredValue::new_local((None::<Timeout>, None::<Rc<Interval>>));
    let active = StoredValue::new_local(None::<HtmlInputElement>);
    let input = move || -> Option<HtmlInputElement> {
        let span = node.get_untracked()?;
        let mut e = span.previous_element_sibling();
        while let Some(x) = e {
            if let Ok(i) = x.clone().dyn_into::<HtmlInputElement>()
                && i.type_() == "range"
            {
                return Some(i);
            }
            e = x.previous_element_sibling();
        }
        None
    };
    let stop = move || {
        timers.set_value((None, None));
        if let Some(i) = active.get_value() {
            active.set_value(None);
            fire(&i, "change");
        }
    };
    let start = move |n: i32| {
        let Some(i) = input() else { return };
        if !nudge(&i, n) {
            return;
        }
        active.set_value(Some(i.clone()));
        // held: repeat after a moment, while it still moves
        let delay = Timeout::new(400, move || {
            let rep = Interval::new(60, move || {
                if !nudge(&i, n) {
                    timers.update_value(|t| t.1 = None);
                }
            });
            timers.update_value(|t| t.1 = Some(Rc::new(rep)));
        });
        timers.set_value((Some(delay), None));
    };
    let button = move |n: i32, label: &'static str, title: &'static str| {
        view! {
            <button type="button" tabindex="-1" title=title
                on:pointerdown=move |ev| { ev.prevent_default(); start(n) }
                on:pointerup=move |_| stop()
                on:pointerleave=move |_| stop()
                on:pointercancel=move |_| stop()
                on:click=move |ev| ev.prevent_default()>{label}</button>
        }
    };
    view! {
        <span class="steppers" node_ref=node>
            {button(1, "▲", "One step up (hold to repeat; Option + scroll over a slider for fine steps)")}
            {button(-1, "▼", "One step down (hold to repeat; Option + scroll over a slider for fine steps)")}
        </span>
    }
}

fn fire(i: &HtmlInputElement, kind: &str) {
    let init = web_sys::EventInit::new();
    init.set_bubbles(true);
    if let Ok(ev) = web_sys::Event::new_with_event_init_dict(kind, &init) {
        let _ = i.dispatch_event(&ev);
    }
}

/// Option + scroll over any slider on the page (installed once, at start).
pub fn install() {
    let rest = Rc::new(Cell::new(0.0f64));
    let last: Rc<RefCell<Option<HtmlInputElement>>> = Rc::default();
    let commit: Rc<RefCell<Option<Timeout>>> = Rc::default();
    let cb = Closure::<dyn FnMut(web_sys::WheelEvent)>::new(move |ev: web_sys::WheelEvent| {
        if !ev.alt_key() {
            return;
        }
        let Some(i) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()).and_then(slider_at) else {
            return;
        };
        ev.prevent_default();
        if last.borrow().as_ref() != Some(&i) {
            rest.set(0.0);
            *last.borrow_mut() = Some(i.clone());
        }
        // Shift turns a mouse wheel's scroll sideways on a Mac: take the larger axis
        let d = if ev.delta_y().abs() >= ev.delta_x().abs() { ev.delta_y() } else { ev.delta_x() };
        let px = match ev.delta_mode() {
            0 => d,
            1 => d * NOTCH_PX,
            _ => d * NOTCH_PX * 10.0,
        };
        let total = rest.get() + px;
        let notches = (total / NOTCH_PX).trunc();
        rest.set(total - notches * NOTCH_PX);
        // scrolling up (negative) raises the value
        let n = -(notches as i32) * if ev.shift_key() { 10 } else { 1 };
        if nudge(&i, n) {
            // one change (a save) once the scrolling stops
            let j = i.clone();
            *commit.borrow_mut() = Some(Timeout::new(300, move || fire(&j, "change")));
        }
    });
    let opts = web_sys::AddEventListenerOptions::new();
    opts.set_passive(false);
    opts.set_capture(true);
    let _ = document().add_event_listener_with_callback_and_add_event_listener_options(
        "wheel",
        cb.as_ref().unchecked_ref(),
        &opts,
    );
    cb.forget();
}

/// Moves a slider `n` steps (its own `step`, within its range); true if it moved.
fn nudge(i: &HtmlInputElement, n: i32) -> bool {
    if i.disabled() || n == 0 {
        return false;
    }
    let before = i.value();
    let num = |s: String, d: f64| s.parse::<f64>().ok().filter(|v| v.is_finite()).unwrap_or(d);
    let (lo, hi) = (num(i.min(), 0.0), num(i.max(), 100.0));
    // the slider's own step (1 when unset, as browsers do)
    let step = num(i.get_attribute("step").unwrap_or_default(), 1.0).max(1e-9);
    let v = num(i.value(), lo);
    // onto the step grid from the minimum, then n steps
    let k = ((v - lo) / step).round() + n as f64;
    let next = (lo + k * step).clamp(lo, hi);
    // as few digits as the step has, so 0.1 steps don't show 0.30000000000000004
    let digits = format!("{step}").split_once('.').map_or(0, |(_, f)| f.len());
    i.set_value(&format!("{next:.digits$}"));
    let moved = i.value() != before;
    if moved {
        fire(i, "input");
    }
    moved
}

/// The slider a pointer is over: the range input itself, or one in the same row (its label).
fn slider_at(target: Element) -> Option<HtmlInputElement> {
    if let Ok(i) = target.clone().dyn_into::<HtmlInputElement>()
        && i.type_() == "range"
    {
        return Some(i);
    }
    let row = target.closest("label, .slider").ok().flatten()?;
    row.query_selector("input[type=range]").ok().flatten()?.dyn_into().ok()
}
