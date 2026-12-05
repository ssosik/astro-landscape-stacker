//! The project list: create a project (one per batch of frames), open one.

use api::{JobState, Project};
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::use_navigate;

use crate::{api as http, fmt};

#[component]
pub fn ProjectsPage() -> impl IntoView {
    let projects = RwSignal::new(None::<Vec<Project>>);
    let error = RwSignal::new(None::<String>);
    let name = RwSignal::new(String::new());
    let navigate = use_navigate();

    let load = move || {
        spawn_local(async move {
            match http::get::<Vec<Project>>("/api/projects").await {
                Ok(v) => projects.set(Some(v)),
                Err(e) => error.set(Some(e)),
            }
        })
    };
    load();
    // the desktop app can open a folder of frames in place
    let local = RwSignal::new(false);
    spawn_local(async move {
        if let Ok(l) = http::get::<api::LocalInfo>("/api/local").await {
            local.try_set(l.folders);
        }
    });
    // pick a folder, make a project named after it that reads its frames in place, open it
    let open_folder = {
        let navigate = navigate.clone();
        move |_| {
            let navigate = navigate.clone();
            spawn_local(async move {
                let path = match http::post_empty::<api::FolderPath>("/api/local/pick").await {
                    Ok(api::FolderPath { path: Some(p) }) => p,
                    Ok(_) => return,
                    Err(e) => return error.set(Some(e)),
                };
                let name = folder_name(&path);
                let p = match http::post_json::<_, Project>(
                    "/api/projects",
                    &serde_json::json!({ "name": name }),
                )
                .await
                {
                    Ok(p) => p,
                    Err(e) => return error.set(Some(e)),
                };
                let url = format!("/api/projects/{}/source", p.id);
                match http::put_json::<_, Project>(&url, &api::FolderPath { path: Some(path) }).await {
                    Ok(_) => navigate(&format!("/p/{}", p.id), Default::default()),
                    Err(e) => error.set(Some(e)),
                }
            });
        }
    };

    let create = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let n = name.get_untracked();
        if n.trim().is_empty() {
            return;
        }
        let navigate = navigate.clone();
        spawn_local(async move {
            match http::post_json::<_, Project>("/api/projects", &serde_json::json!({ "name": n })).await {
                Ok(p) => navigate(&format!("/p/{}", p.id), Default::default()),
                Err(e) => error.set(Some(e)),
            }
        });
    };

    view! {
        <section class="card">
            <h1>"Projects"</h1>
            <p class="muted">
                "One project per batch: upload its frames, stack them, inspect the result and its layers."
            </p>
            <form class="row" on:submit=create>
                <input
                    type="text"
                    placeholder="Name, e.g. Lake, 11 Sep, batch 3"
                    prop:value=move || name.get()
                    on:input=move |ev| name.set(event_target_value(&ev))
                />
                <button type="submit" class="primary">"New project"</button>
                <Show when=move || local.get()>
                    <span class="muted small">"or"</span>
                    <button type="button" on:click=open_folder.clone()
                        title="A project for a folder of frames on this computer, stacked where they are (nothing is copied)">"Open a folder…"</button>
                </Show>
            </form>
            <Show when=move || error.get().is_some()>
                <p class="error">{move || error.get()}</p>
            </Show>
        </section>
        <section class="card">
            {move || match projects.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                Some(v) if v.is_empty() => view! { <p class="muted">"No projects yet."</p> }.into_any(),
                Some(v) => view! {
                    <ul class="projects">
                        {v.into_iter().map(|p| {
                            let (cls, label) = job_label(&p);
                            view! {
                                <li>
                                    <a href=format!("/p/{}", p.id)>{p.name.clone()}</a>
                                    <span class=format!("badge {cls}")>{label}</span>
                                    <span class="muted small">{format!("created {}", fmt::when(p.created))}</span>
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                }.into_any(),
            }}
        </section>
    }
}

/// A project name for a folder: its own name, with its parent's when that alone says little
/// ("batch05a/export", not "export").
fn folder_name(path: &str) -> String {
    const GENERIC: [&str; 14] = [
        "export", "exports", "raw", "raws", "dng", "dngs", "tif", "tiff", "frames", "images", "photos",
        "dxo", "out", "output",
    ];
    let mut parts = path.trim_end_matches('/').rsplit('/').filter(|p| !p.is_empty());
    let name = parts.next().unwrap_or("Frames");
    match parts.next() {
        Some(parent) if GENERIC.contains(&name.to_lowercase().as_str()) => format!("{parent} {name}"),
        _ => name.to_string(),
    }
}

pub fn job_label(p: &Project) -> (&'static str, String) {
    let stacked = |j: &api::Job| format!("Stacked {}", j.finished_at.map(fmt::when).unwrap_or_default());
    // a stack that didn't finish, and the finished one still in place, if any
    let ended = |cls: &'static str, what: &str| match &p.previous {
        Some(prev) => {
            (cls, format!("{what}; showing the stack of {}", stacked(prev).trim_start_matches("Stacked ")))
        }
        None => (cls, what.to_string()),
    };
    match &p.job {
        None => ("idle", "Not stacked yet".into()),
        Some(j) => match j.state {
            JobState::Queued => ("busy", "Queued".into()),
            JobState::Running => ("busy", format!("Stacking: {} ({:.0}%)", j.stage, j.progress * 100.0)),
            JobState::Done => ("done", stacked(j)),
            JobState::Failed => ended("failed", "Stack failed"),
            JobState::Interrupted => ended("failed", "Interrupted"),
            JobState::Cancelled => ended("idle", "Stack cancelled"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::folder_name;

    #[test]
    fn folder_names() {
        assert_eq!(folder_name("/Users/x/ADK/batch05a_25s/export"), "batch05a_25s export");
        assert_eq!(folder_name("/Users/x/ADK/batch05a_25s/"), "batch05a_25s");
        assert_eq!(folder_name("/Users/x/Lake night"), "Lake night");
        assert_eq!(folder_name("/raw"), "raw");
    }
}
