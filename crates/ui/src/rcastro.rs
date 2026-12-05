//! RC Astro's tools on the stack, when the app can call them (the user's own installed and
//! licensed copy; see the server's `rcastro`): BlurXTerminator, NoiseXTerminator and
//! StarXTerminator, each with its controls as the tool itself describes them.

use std::collections::BTreeMap;

use api::{
    Project, RcAstroInfo, RcAstroParam, RcAstroProduct, RcAstroRun, RcAstroStep, rc_astro_condition,
    rc_astro_truthy,
};
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::Value;

use crate::api as http;

/// One tool's choices on the page.
#[derive(Clone, Debug, Default, PartialEq)]
struct Choice {
    on: bool,
    values: BTreeMap<String, Value>,
    mode: Option<String>,
}

impl Choice {
    /// A setting greyed out: fixed by the mode, or by a condition on the others.
    fn fixed_by(&self, p: &RcAstroProduct, q: &RcAstroParam) -> Option<Value> {
        if let Some(m) = self.mode.as_ref().and_then(|m| p.modes.iter().find(|x| &x.name == m))
            && let Some(v) = m.pins.get(&q.name)
        {
            return Some(v.clone());
        }
        self.holds(p, q.disabled_if.as_deref()).then(|| q.disabled_value.clone().unwrap_or(q.default.clone()))
    }

    fn holds(&self, p: &RcAstroProduct, expr: Option<&str>) -> bool {
        expr.is_some_and(|e| rc_astro_condition(e, &|n| rc_astro_truthy(&self.value(p, n))))
    }

    /// A setting's value now: fixed by the mode, chosen, or the tool's default.
    fn value(&self, p: &RcAstroProduct, name: &str) -> Value {
        let mode = self.mode.as_ref().and_then(|m| p.modes.iter().find(|x| &x.name == m));
        mode.and_then(|m| m.pins.get(name))
            .or_else(|| self.values.get(name))
            .or_else(|| p.parameters.iter().find(|q| q.name == name).map(|q| &q.default))
            .cloned()
            .unwrap_or(Value::Null)
    }
}

#[component]
pub fn RcAstroPanel(
    pid: String,
    project: RwSignal<Option<Project>>,
    error: RwSignal<Option<String>>,
    /// The star settings (Adjustments → Stars), for StarXTerminator's Reduce.
    stars: RwSignal<api::Stars>,
) -> impl IntoView {
    let info = RwSignal::new(None::<RcAstroInfo>);
    spawn_local(async move {
        if let Ok(i) = http::get::<RcAstroInfo>("/api/rc-astro").await {
            info.set(Some(i));
        }
    });
    let choices = RwSignal::new(BTreeMap::<String, Choice>::new());
    // start from what ran last (else each tool's defaults, all off)
    Effect::new(move |_| {
        let Some(i) = info.get() else { return };
        let applied =
            project.with_untracked(|p| p.as_ref().map(|p| p.rc_astro.applied.clone()).unwrap_or_default());
        choices.set(
            i.products
                .iter()
                .map(|p| {
                    let a = applied.iter().find(|s| s.product == p.key);
                    let c = Choice {
                        on: a.is_some(),
                        values: a.map(|s| s.values.clone()).unwrap_or_default(),
                        mode: a.and_then(|s| s.mode.clone()),
                    };
                    (p.key.clone(), c)
                })
                .collect(),
        );
    });
    let state =
        Memo::new(move |_| project.with(|p| p.as_ref().map(|p| p.rc_astro.clone()).unwrap_or_default()));
    let running = Signal::derive(move || state.with(|s| s.running));
    let names = move |keys: Vec<String>| -> String {
        info.with(|i| {
            keys.iter()
                .map(|k| {
                    i.as_ref()
                        .and_then(|i| i.products.iter().find(|p| &p.key == k))
                        .map_or(k.clone(), |p| p.display_name.clone())
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
    };

    // follow a run: the project every second until it ends
    let pid = StoredValue::new(pid);
    let follow = move || {
        let pid = pid.get_value();
        spawn_local(async move {
            loop {
                gloo_timers::future::TimeoutFuture::new(1000).await;
                match http::get::<Project>(&format!("/api/projects/{pid}")).await {
                    Ok(p) => {
                        let done = !p.rc_astro.running;
                        if done && let Some(e) = &p.rc_astro.error {
                            error.set(Some(format!("RC Astro: {e}")));
                        }
                        project.set(Some(p));
                        if done {
                            break;
                        }
                    }
                    Err(e) => {
                        error.set(Some(e));
                        break;
                    }
                }
            }
        });
    };
    if state.with_untracked(|s| s.running) {
        follow();
    }
    let started = move |stage: &str| {
        let stage = stage.to_string();
        project.update(|p| {
            if let Some(p) = p {
                p.rc_astro.running = true;
                p.rc_astro.progress = 0.0;
                p.rc_astro.stage = stage;
                p.rc_astro.error = None;
            }
        });
        follow();
    };
    let run = move |_| {
        let steps: Vec<RcAstroStep> = choices.with(|c| {
            c.iter()
                .filter(|(_, c)| c.on)
                .map(|(k, c)| RcAstroStep {
                    product: k.clone(),
                    values: c.values.clone(),
                    mode: c.mode.clone(),
                })
                .collect()
        });
        let url = format!("/api/projects/{}/rc-astro", pid.get_value());
        spawn_local(async move {
            match http::post_json_accepted(&url, &RcAstroRun { steps }).await {
                Ok(()) => started("Starting"),
                Err(e) => error.set(Some(e)),
            }
        });
    };
    let revert = move |_| {
        let url = format!("/api/projects/{}/rc-astro", pid.get_value());
        spawn_local(async move {
            match http::delete(&url).await {
                Ok(()) => started("Going back to the stack as made"),
                Err(e) => error.set(Some(e)),
            }
        });
    };
    // stop a run (the image stays as it was; too late once the result is being written)
    let cancel = move |_| {
        let url = format!("/api/projects/{}/rc-astro/cancel", pid.get_value());
        spawn_local(async move {
            if let Err(e) = http::post_json_accepted(&url, &()).await {
                error.set(Some(e));
            }
        });
    };
    let any_on = move || choices.with(|c| c.values().any(|c| c.on));
    let applied = move || state.with(|s| s.applied.iter().map(|s| s.product.clone()).collect::<Vec<_>>());

    view! {
        <Show when=move || info.with(|i| i.as_ref().is_some_and(|i| i.available))>
            <details class="rc-astro">
                <summary><h3 class="inline">"RC Astro"</h3>
                    <span class="muted small">{move || {
                        let s = state.get();
                        if s.running {
                            format!(" {} {:.0} %", s.stage, s.progress * 100.0)
                        } else if s.applied.is_empty() {
                            " not used".to_string()
                        } else {
                            format!(" {}", names(applied()))
                        }
                    }}</span>
                </summary>
                <p class="muted small">"Your RC Astro tools, run on the stack (about a minute). The result replaces the image every edit works from; the stack itself is kept, to go back to."</p>
                {move || info.get().map(|i| i.products.into_iter().map(|p| product(p, choices, running)).collect_view())}
                // StarXTerminator's stars, once applied: their size here too (the same setting as
                // Adjustments → Stars → Reduce; moving it separates the stars)
                <Show when=move || state.with(|s| s.applied.iter().any(|a| a.product == "sxt"))>
                    <div class="rc-stars">
                        <div class="muted small rc-group-label">"StarXTerminator's stars"</div>
                        {[("Reduce", 0.0f32, 1.0f32, "Shrinks the stars: narrower, peaks kept (as Adjustments → Stars → Reduce)", true),
                          ("Brightness", -2.0, 2.0, "The stars' brightness in stops (as Adjustments → Stars → Brightness)", false)]
                            .into_iter().map(|(label, lo, hi, help, reduce)| {
                                let value = move || stars.with(|s| if reduce { s.reduce } else { s.brightness });
                                let set = move |v: f32| stars.update(|s| {
                                    s.separate = true;
                                    if reduce { s.reduce = v } else { s.brightness = v }
                                });
                                view! {
                                    <label class="slider" title=format!("{help} (double-click to reset)")>
                                        <span>{label}</span>
                                        <input type="range" min=lo max=hi step="0.01" prop:value=move || value().to_string()
                                            on:input=move |ev| set(event_target_value(&ev).parse().unwrap_or(0.0))
                                            on:dblclick=move |_| set(0.0)/><crate::fine::Steppers/>
                                        <span class="num">{move || format!("{:.2}", value())}</span>
                                    </label>
                                }
                            }).collect_view()}
                    </div>
                </Show>
                <div class="row small">
                    <button class="primary" disabled=move || running.get() || !any_on() on:click=run
                        title="Run the chosen tools on the stack, in RC Astro's order (BlurXTerminator, NoiseXTerminator, then StarXTerminator)">
                        {move || if applied().is_empty() { "Run" } else { "Run again" }}
                    </button>
                    <Show when=move || !applied().is_empty()>
                        <button disabled=move || running.get() on:click=revert
                            title="Back to the image as stacked, without RC Astro's tools">"Use the stack as made"</button>
                    </Show>
                </div>
                <Show when=move || running.get()>
                    <div class="row small">
                        <progress max="1" prop:value=move || state.with(|s| s.progress)></progress>
                        <button class="small" on:click=cancel
                            disabled=move || state.with(|s| s.stage == "Updating the image" || s.stage == "Cancelling")
                            title="Stop RC Astro; the image stays as it was">"Cancel"</button>
                    </div>
                </Show>
            </details>
        </Show>
    }
}

fn choice_signal(choices: RwSignal<BTreeMap<String, Choice>>, key: &str) -> Signal<Choice> {
    let key = key.to_string();
    Signal::derive(move || choices.with(|c| c.get(&key).cloned().unwrap_or_default()))
}

/// Settings the app fixes itself (StarXTerminator's star image must be a plain difference).
fn fixed(key: &str, name: &str) -> bool {
    key == "sxt" && matches!(name, "stars" | "unscreen")
}

/// One tool: on/off, what it does, and its settings (the tool's own groups; in the basic view
/// only the ones that shape the result, with any that were changed).
fn product(
    p: RcAstroProduct,
    choices: RwSignal<BTreeMap<String, Choice>>,
    running: Signal<bool>,
) -> impl IntoView {
    let key = p.key.clone();
    let licensed = p.licensed;
    let note = (!licensed).then(|| format!("Not licensed on this computer: {}", p.license_message));
    let p = StoredValue::new(p);
    let choice = choice_signal(choices, &key);
    let k = key.clone();
    let set = move |f: &dyn Fn(&mut Choice)| choices.update(|c| f(c.entry(k.clone()).or_default()));
    let set = StoredValue::new_local(set);
    let groups = p.with_value(|p| {
        let mut gs = p.groups.clone();
        if gs.is_empty() {
            gs.push(api::RcAstroGroup {
                label: "Settings".into(),
                params: p.parameters.iter().map(|q| q.name.clone()).collect(),
                ..Default::default()
            });
        }
        gs
    });
    view! {
        <div class="rc-tool">
            <label class="rc-tool-name" title=note.clone().unwrap_or_else(|| purpose(&key).to_string())>
                <input type="checkbox" disabled=move || !licensed || running.get()
                    prop:checked=move || choice.get().on
                    on:change=move |ev| { let on = event_target_checked(&ev); set.with_value(|s| s(&|c| c.on = on)) }/>
                <strong>{p.with_value(|p| p.display_name.clone())}</strong>
                <span class="muted small">{note.clone().unwrap_or_else(|| purpose(&key).to_string())}</span>
            </label>
            <div class="rc-settings" style:display=move || if choice.get().on { "block" } else { "none" }>
                {groups.into_iter().map(|g| {
                    let key = key.clone();
                    let params: Vec<RcAstroParam> = p.with_value(|p| {
                        g.params.iter().filter_map(|n| p.parameters.iter().find(|q| &q.name == n).cloned())
                            .filter(|q| !fixed(&key, &q.name)).collect()
                    });
                    let modes: Vec<api::RcAstroMode> = p.with_value(|p| {
                        g.modes.iter().filter_map(|n| p.modes.iter().find(|m| &m.name == n).cloned()).collect()
                    });
                    if params.is_empty() && modes.is_empty() {
                        return ().into_any();
                    }
                    let gvis = g.visible_if.clone();
                    let shown = move || {
                        let c = choice.get();
                        gvis.is_none() || p.with_value(|p| c.holds(p, gvis.as_deref()))
                    };
                    view! {
                        <div class="rc-group" style:display=move || if shown() { "block" } else { "none" }>
                            <div class="muted small rc-group-label" title=g.description.clone().unwrap_or_default()>{g.label.clone()}</div>
                            {params.into_iter().map(|q| setting(p, q, choice, set, running)).collect_view()}
                            {modes.into_iter().map(|m| {
                                let name = m.name.clone();
                                let n2 = name.clone();
                                let k = key.clone();
                                view! {
                                    <label class="small rc-mode" title=m.description.clone()>
                                        <input type="checkbox" disabled=move || running.get()
                                            prop:checked=move || choices.with(|c| c.get(&k).and_then(|c| c.mode.clone()) == Some(n2.clone()))
                                            on:change=move |ev| {
                                                let on = event_target_checked(&ev);
                                                let name = name.clone();
                                                set.with_value(|s| s(&|c| c.mode = on.then(|| name.clone())))
                                            }/>
                                        " " {m.label.clone()}
                                    </label>
                                }
                            }).collect_view()}
                        </div>
                    }.into_any()
                }).collect_view()}
            </div>
        </div>
    }
}

/// What each tool does here, in the app's words.
fn purpose(key: &str) -> &'static str {
    match key {
        "bxt" => "Sharpens: smaller, rounder stars and finer detail (deconvolution, on the linear stack).",
        "nxt" => "Reduces noise.",
        "sxt" => "Separates the stars: its star layer replaces the app's own under Adjustments → Stars.",
        _ => "",
    }
}

/// One setting, by its kind: a slider (numbers), a checkbox, or a list of choices.
fn setting(
    p: StoredValue<RcAstroProduct>,
    q: RcAstroParam,
    choice: Signal<Choice>,
    set: StoredValue<impl Fn(&dyn Fn(&mut Choice)) + 'static, LocalStorage>,
    running: Signal<bool>,
) -> impl IntoView {
    let name = StoredValue::new(q.name.clone());
    let help = if q.description.is_empty() { q.label.clone() } else { q.description.clone() };
    let vis = q.visible_if.clone();
    let q = StoredValue::new(q);
    let shown = move || vis.is_none() || p.with_value(|p| choice.get().holds(p, vis.as_deref()));
    let current = move || p.with_value(|p| choice.get().value(p, &name.get_value()));
    let fixed = move || q.with_value(|q| p.with_value(|p| choice.get().fixed_by(p, q)));
    let disabled = move || running.get() || fixed().is_some();
    let put = move |v: Value| {
        let n = name.get_value();
        set.with_value(|s| {
            s(&|c| {
                c.values.insert(n.clone(), v.clone());
            })
        })
    };
    let reset = move || {
        let n = name.get_value();
        set.with_value(|s| {
            s(&|c| {
                c.values.remove(&n);
            })
        })
    };
    let shown_css = move || if shown() { "" } else { "none" };
    q.with_value(|q| match q.kind.as_str() {
        "float" | "int" => {
            let int = q.kind == "int";
            let digits = if int { 0 } else { q.precision.unwrap_or(2) as usize };
            let step = if int { 1.0 } else { 10f64.powi(-(digits as i32)) };
            let unit = q.unit.clone().map(|u| format!(" {u}")).unwrap_or_default();
            let (lo, hi) = (q.min.unwrap_or(0.0), q.max.unwrap_or(1.0));
            let shown_value = move || fixed().unwrap_or_else(current).as_f64().unwrap_or(0.0);
            view! {
                <label class="slider" title=format!("{help} (double-click to reset)") style:display=shown_css>
                    <span>{q.label.clone()}</span>
                    <input type="range" min=lo max=hi step=step disabled=disabled
                        prop:value=move || shown_value().to_string()
                        on:input=move |ev| {
                            let v: f64 = event_target_value(&ev).parse().unwrap_or(0.0);
                            put(if int { Value::from(v.round() as i64) } else { Value::from(v) })
                        }
                        on:dblclick=move |_| reset()/><crate::fine::Steppers/>
                    <span class="num">{move || format!("{:.*}{unit}", digits, shown_value())}</span>
                </label>
            }
            .into_any()
        }
        "bool" => view! {
            <label class="small rc-bool" title=help style:display=shown_css>
                <input type="checkbox" disabled=disabled
                    prop:checked=move || rc_astro_truthy(&fixed().unwrap_or_else(current))
                    on:change=move |ev| put(Value::Bool(event_target_checked(&ev)))/>
                " " {q.label.clone()}
            </label>
        }
        .into_any(),
        "enum" => {
            let options = q.options.clone();
            let opts2 = options.clone();
            view! {
                <label class="small rc-enum" title=help style:display=shown_css>
                    {q.label.clone()} " "
                    <select disabled=disabled on:change=move |ev| {
                        let i: usize = event_target_value(&ev).parse().unwrap_or(0);
                        if let Some(o) = opts2.get(i) { put(o.value.clone()) }
                    }>
                        {options.into_iter().enumerate().map(|(i, o)| {
                            let v = o.value.clone();
                            view! { <option value=i.to_string() selected=move || fixed().unwrap_or_else(current) == v>{o.label}</option> }
                        }).collect_view()}
                    </select>
                </label>
            }
            .into_any()
        }
        _ => ().into_any(),
    })
}
