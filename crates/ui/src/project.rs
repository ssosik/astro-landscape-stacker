//! A project: upload frames, choose which to stack, stack with live progress, view the result.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use api::{Event, FrameFile, JobState, Project, Settings};
use futures::StreamExt;
use gloo_net::websocket::Message;
use gloo_net::websocket::futures::WebSocket;
use leptos::portal::Portal;
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::{use_navigate, use_params_map};
use wasm_bindgen::JsCast;

use crate::adjust::AdjustPanel;
use crate::api::{self as http, Output};
use crate::framing::FramingPanel;
use crate::regions::{Draw, RegionsPanel};
use crate::upload::{is_frame, upload_file};
use crate::viewer::{Gesture, Overlay, Tool, Viewer};
use crate::{fmt, projects::job_label};

/// Upload progress of a batch of files.
#[derive(Clone, Debug, Default, PartialEq)]
struct Uploading {
    file: String,
    done_files: usize,
    files: usize,
    sent: f64,
    total: f64,
}

/// Under the frame list: the checks' progress, and leaving out the frames they flag.
#[component]
fn CheckSummary(
    project: RwSignal<Option<Project>>,
    save_settings: impl Fn(Box<dyn FnOnce(&mut Settings)>) + Copy + Send + Sync + 'static,
    busy: impl Fn() -> bool + Copy + Send + Sync + 'static,
) -> impl IntoView {
    // the frames flagged strongly and still stacked
    let flagged = move || {
        project.with(|p| {
            let Some(p) = p else { return Vec::new() };
            p.checks
                .frames
                .iter()
                .filter(|(n, c)| {
                    c.flags.iter().any(|f| f.suggests_excluding()) && !p.settings.excluded.contains(n)
                })
                .map(|(n, _)| n.clone())
                .collect::<Vec<_>>()
        })
    };
    let leave_out = move |_| {
        let names = flagged();
        save_settings(Box::new(move |s| {
            for n in names {
                if !s.excluded.contains(&n) {
                    s.excluded.push(n);
                }
            }
        }))
    };
    view! {
        <p class="small check-summary">{move || project.with(|p| {
            let c = &p.as_ref()?.checks;
            if c.running {
                Some(view! { <span class="muted">{format!("Checking the frames… {} of {}", c.done, c.total)}</span> }.into_any())
            } else {
                c.error.clone().map(|e| view! { <span class="error">{format!("Checking the frames failed: {e}")}</span> }.into_any())
            }
        })}
        <Show when=move || !flagged().is_empty()>
            <span>{move || {
                let n = flagged().len();
                format!("{n} frame{} look{} out of place (see Check). ", if n == 1 { "" } else { "s" }, if n == 1 { "s" } else { "" })
            }}</span>
            <button class="small" on:click=leave_out disabled=busy
                title="Untick them under Stack (you can tick any back)">"Leave them out"</button>
        </Show>
        </p>
    }
}

#[component]
fn FrameTable(
    frames: RwSignal<Vec<FrameFile>>,
    project: RwSignal<Option<Project>>,
    save_settings: impl Fn(Box<dyn FnOnce(&mut Settings)>) + Copy + Send + Sync + 'static,
    delete_frame: impl Fn(String) + Copy + Send + Sync + 'static,
    busy: impl Fn() -> bool + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let settings = move || project.with(|p| p.as_ref().map(|p| p.settings.clone()).unwrap_or_default());
    view! {
        <Show when=move || !frames.with(Vec::is_empty) fallback=|| view! { <p class="muted">"No frames yet."</p> }>
            <table class="frames">
                <thead>
                    <tr>
                        <th title="Stack this frame">"Stack"</th>
                        <th>"File"</th>
                        <th title="Each frame compared with the batch: artificial light, twilight, a bumped tripod, clouds">"Check"</th>
                        <th>"Time"</th><th>"Exposure"</th><th>"Aperture"</th><th>"ISO"</th>
                        <th>"Focal"</th><th>"Size"</th>
                        <th title="Take the whole ground from this one frame (an untracked exposure)">"Ground frame"</th>
                        <th title="Align everything to this frame (default: the middle one)">"Reference"</th>
                        <th></th>
                    </tr>
                </thead>
                <tbody>
                    <For each=move || frames.get() key=|f| (f.name.clone(), f.size, f.complete) let:f>
                        {
                            let m = f.meta.clone().unwrap_or_default();
                            let (n1, n2, n3, n4, n5) = (f.name.clone(), f.name.clone(), f.name.clone(), f.name.clone(), f.name.clone());
                            let n1b = n1.clone();
                            let excluded = move || settings().excluded.contains(&n1);
                            let excluded_row = move || settings().excluded.contains(&n1b);
                            let ground = move || settings().ground_frame.as_deref() == Some(n2.as_str());
                            let reference = move || settings().reference.as_deref() == Some(n3.as_str());
                            view! {
                                <tr class:excluded=excluded_row class:partial=!f.complete>
                                    <td>
                                        <input type="checkbox" prop:checked=move || !excluded() disabled=move || busy() || !f.complete
                                            on:change=move |_| { let n = n4.clone(); save_settings(Box::new(move |s| {
                                                if let Some(i) = s.excluded.iter().position(|x| *x == n) { s.excluded.remove(i); } else { s.excluded.push(n); }
                                            })) }/>
                                    </td>
                                    <td>{f.name.clone()}{(!f.complete).then(|| view! { <span class="badge busy">"partial"</span> })}</td>
                                    <td class="check">{
                                        let n = f.name.clone();
                                        move || project.with(|p| p.as_ref().and_then(|p| p.checks.frames.get(&n).cloned())).map(check_badge)
                                    }</td>
                                    <td>{fmt::taken(&m)}</td>
                                    <td>{fmt::exposure(&m)}</td>
                                    <td>{fmt::aperture(&m)}</td>
                                    <td>{fmt::iso(&m)}</td>
                                    <td>{fmt::focal(&m)}</td>
                                    <td class="num">{fmt::bytes(f.size)}</td>
                                    <td>
                                        <input type="checkbox" prop:checked=ground disabled=move || busy() || !f.complete
                                            on:change={ let n = f.name.clone(); move |_| { let n = n.clone(); save_settings(Box::new(move |s| {
                                                s.ground_frame = if s.ground_frame.as_deref() == Some(n.as_str()) { None } else { Some(n) };
                                            })) } }/>
                                    </td>
                                    <td>
                                        <input type="checkbox" prop:checked=reference disabled=move || busy() || !f.complete
                                            on:change={ let n = f.name.clone(); move |_| { let n = n.clone(); save_settings(Box::new(move |s| {
                                                s.reference = if s.reference.as_deref() == Some(n.as_str()) { None } else { Some(n) };
                                            })) } }/>
                                    </td>
                                    <td>
                                        <button class="small" disabled=busy
                                            style:display=move || if project.with(|p| p.as_ref().is_some_and(|p| p.source.is_some())) { "none" } else { "" }
                                            on:click=move |_| delete_frame(n5.clone())>"Remove"</button>
                                    </td>
                                </tr>
                            }
                        }
                    </For>
                </tbody>
            </table>
            <CheckSummary project save_settings busy/>
            <p class="muted small">{move || {
                let s = settings();
                let n = frames.with(|f| f.iter().filter(|f| f.complete && !s.excluded.contains(&f.name) && s.ground_frame.as_ref() != Some(&f.name)).count());
                let total: u64 = frames.with(|f| f.iter().map(|f| f.size).sum());
                format!("{n} frames will be stacked · {} uploaded", fmt::bytes(total))
            }}</p>
        </Show>
    }
}

#[component]
pub fn ProjectPage() -> impl IntoView {
    let params = use_params_map();
    // try_: async work that finishes after the page is left must not touch its disposed state
    let id = move || params.try_with_untracked(|p| p.get("id").unwrap_or_default()).unwrap_or_default();
    let project = RwSignal::new(None::<Project>);
    let frames = RwSignal::new(Vec::<FrameFile>::new());
    let outputs = RwSignal::new(Vec::<Output>::new());
    let error = RwSignal::new(None::<String>);
    let progress = RwSignal::new((String::new(), 0f32));
    let log = RwSignal::new(Vec::<String>::new());
    let uploading = RwSignal::new(None::<Uploading>);
    // the desktop app can read frames from a local folder in place
    let local = RwSignal::new(false);
    spawn_local(async move {
        if let Ok(l) = http::get::<api::LocalInfo>("/api/local").await {
            local.try_set(l.folders);
        }
    });

    // read the frames from a folder in place (`Some`), or from uploads again (`None`)
    let set_source = move |path: Option<String>| {
        let pid = id();
        spawn_local(async move {
            let url = format!("/api/projects/{pid}/source");
            match http::put_json::<_, Project>(&url, &api::FolderPath { path }).await {
                Ok(p) => {
                    project.try_set(Some(p));
                    if let Ok(f) = http::get::<Vec<FrameFile>>(&format!("/api/projects/{pid}/frames")).await {
                        frames.try_set(f);
                    }
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
        });
    };
    // the computer's folder picker (the desktop app)
    let choose_folder = move || {
        spawn_local(async move {
            match http::post_empty::<api::FolderPath>("/api/local/pick").await {
                Ok(api::FolderPath { path: Some(p) }) => set_source(Some(p)),
                Ok(_) => {}
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
        });
    };
    let refresh = move || {
        let pid = id();
        if pid.is_empty() {
            return;
        }
        spawn_local(async move {
            match http::get::<Project>(&format!("/api/projects/{pid}")).await {
                Ok(p) => {
                    project.try_set(Some(p));
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
            if let Ok(f) = http::get::<Vec<FrameFile>>(&format!("/api/projects/{pid}/frames")).await {
                frames.try_set(f);
            }
            if let Ok(o) = http::get::<Vec<Output>>(&format!("/api/projects/{pid}/outputs")).await {
                outputs.try_set(o);
            }
        });
    };
    refresh();

    // the frames are checked against each other whenever the list changes (the server keeps
    // what it worked out per file, so an unchanged list is quick); progress polled meanwhile
    let checked_list = StoredValue::new(None::<Vec<(String, u64)>>);
    let polling = StoredValue::new(false);
    let poll_checks = move || {
        if polling.get_value() {
            return;
        }
        polling.set_value(true);
        let pid = id();
        spawn_local(async move {
            loop {
                gloo_timers::future::TimeoutFuture::new(1000).await;
                let Ok(p) = http::get::<Project>(&format!("/api/projects/{pid}")).await else { break };
                let running = p.checks.running;
                if project.try_set(Some(p)).is_some() || !running {
                    // the page was left, or the checks are done
                    break;
                }
            }
            polling.try_set_value(false);
        });
    };
    Effect::new(move |_| {
        let list: Vec<(String, u64)> =
            frames.with(|f| f.iter().filter(|f| f.complete).map(|f| (f.name.clone(), f.size)).collect());
        // not before the project is loaded, nor while a stack runs (tracked: checked after it)
        if project.with(|p| p.as_ref().map(Project::stacking)) != Some(false) {
            return;
        }
        if list.is_empty() || checked_list.with_value(|l| l.as_ref() == Some(&list)) {
            return;
        }
        checked_list.set_value(Some(list));
        let pid = id();
        spawn_local(async move {
            if http::post_json_accepted(&format!("/api/projects/{pid}/frames/check"), &()).await.is_ok() {
                poll_checks();
            }
        });
    });

    // the job's events: log history then live lines, progress, status (reconnects after a drop)
    let alive = Arc::new(AtomicBool::new(true));
    {
        let alive = alive.clone();
        let pid = id();
        spawn_local(async move {
            while alive.load(Ordering::Relaxed) {
                if let Ok(ws) = WebSocket::open(&http::ws_url(&format!("/api/projects/{pid}/events"))) {
                    log.try_set(Vec::new()); // the server replays the history
                    let (_tx, mut rx) = ws.split();
                    while let Some(Ok(msg)) = rx.next().await {
                        if !alive.load(Ordering::Relaxed) {
                            return;
                        }
                        let Message::Text(t) = msg else { continue };
                        match serde_json::from_str::<Event>(&t) {
                            Ok(Event::Log { t, message }) => {
                                log.try_update(|l| l.push(format!("{t:7.1}s  {message}")));
                            }
                            Ok(Event::Progress { stage, fraction }) => {
                                progress.try_set((stage, fraction));
                            }
                            Ok(Event::Status { state, .. }) => {
                                if state == JobState::Queued {
                                    log.try_set(Vec::new());
                                    progress.try_set(("Queued".into(), 0.0));
                                }
                                refresh();
                            }
                            Err(_) => {}
                        }
                    }
                }
                gloo_timers::future::TimeoutFuture::new(2000).await;
            }
        });
    }
    on_cleanup(move || alive.store(false, Ordering::Relaxed));

    // the finished stack shown in the viewer: (project id, finish time)
    let done = Memo::new(move |_| {
        project.with(|p| {
            let p = p.as_ref()?;
            // the stack in place: the last finished one, also while a new one runs or after one
            // failed or was cancelled
            let j = p.stack_job()?;
            // RC Astro's tools rewrite the image the viewer shows: a new version for its tiles
            Some((p.id.clone(), j.finished_at.unwrap_or(0.0).max(p.rc_astro.version)))
        })
    });

    // Frames and Stack fold away once there is a finished stack (on opening the project or when a
    // stack finishes); Stack opens again while a stack runs
    let frames_open = RwSignal::new(true);
    let stack_open = RwSignal::new(true);
    Effect::new(move |prev: Option<Option<f64>>| {
        let finished = done.with(|d| d.as_ref().map(|d| d.1));
        if finished.is_some() && prev.flatten() != finished {
            frames_open.set(false);
            stack_open.set(false);
        }
        finished
    });
    Effect::new(move |_| {
        // a stack queued or running (not RC Astro's tools, which are busy too but have their
        // own section)
        if project.with(|p| p.as_ref().and_then(|p| p.job.as_ref()).is_some_and(|j| j.state.active())) {
            // the Stack section is inside Frames
            frames_open.set(true);
            stack_open.set(true);
        }
    });

    // the adjustments side panel, open or folded into a strip on the right
    let side_open = RwSignal::new(true);
    let toggle_side = move || {
        side_open.update(|o| *o = !*o);
        // the viewer measures itself on window resizes: tell it the layout changed
        request_animation_frame(|| {
            if let (Some(w), Ok(ev)) = (web_sys::window(), web_sys::Event::new("resize")) {
                let _ = w.dispatch_event(&ev);
            }
        });
    };

    // regions drawn over the viewer (set by the regions panel)
    let overlays = RwSignal::new(Vec::<Overlay>::new());
    // how regions are drawn over the image, and the region the tools edit (picked in the regions
    // table, or by choosing its layer in Adjustments)
    let region_show = RwSignal::new(Draw::Tint);
    let selected_region = RwSignal::new(None::<String>);
    // the region tool (chosen in the regions panel) and the gestures made with it in the viewer
    let tool = RwSignal::new(None::<Tool>);
    let gestures = RwSignal::new(None::<Gesture>);
    // straighten and crop take the viewer over while one of their tools is on
    let frame_tool = RwSignal::new(None::<Tool>);
    let frame_gestures = RwSignal::new(None::<Gesture>);
    let frame = RwSignal::new(None::<[[f32; 2]; 4]>);
    let viewer_tool = Signal::derive(move || frame_tool.get().or(tool.get()));
    let on_gesture = Callback::new(move |g: Gesture| {
        if frame_tool.get_untracked().is_some() {
            frame_gestures.set(Some(g));
        } else {
            gestures.set(Some(g));
        }
    });
    // a region tool chosen ends straightening or cropping
    Effect::new(move |prev: Option<()>| {
        if tool.get().is_some() && prev.is_some() {
            frame_tool.set(None);
        }
    });
    // the adjustments preview (drawn by the adjust panel, shown by the viewer)
    let canvas = NodeRef::<leptos::html::Canvas>::new();
    let preview = RwSignal::new(None::<(usize, usize)>);
    let adjusted = RwSignal::new(None::<String>);

    let busy =
        move || project.with(|p| p.as_ref().is_some_and(|p| p.busy())) || uploading.with(Option::is_some);

    // settings: every change is saved at once
    let save_settings = move |f: Box<dyn FnOnce(&mut Settings)>| {
        let Some(mut s) = project.with_untracked(|p| p.as_ref().map(|p| p.settings.clone())) else { return };
        f(&mut s);
        let pid = id();
        spawn_local(async move {
            match http::put_json::<_, Project>(&format!("/api/projects/{pid}/settings"), &s).await {
                Ok(p) => {
                    project.try_set(Some(p));
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
        });
    };

    // upload selected or dropped files, resuming partial uploads
    let upload = move |files: Vec<web_sys::File>| {
        let files: Vec<web_sys::File> = files.into_iter().filter(|f| is_frame(&f.name())).collect();
        if files.is_empty() {
            error.try_set(Some(
                "no frame files (ARW, CR2/CR3, NEF, RAF, DNG, TIFF, …) among the files chosen".into(),
            ));
            return;
        }
        let pid = id();
        let have: Vec<FrameFile> = frames.get_untracked();
        spawn_local(async move {
            let from = |f: &web_sys::File| {
                have.iter().find(|h| h.name == f.name()).map_or(0.0, |h| {
                    if h.complete && h.size as f64 == f.size() {
                        f.size()
                    } else if h.complete {
                        0.0
                    } else {
                        h.size as f64
                    }
                })
            };
            let todo: Vec<(web_sys::File, f64)> = files
                .into_iter()
                .map(|f| {
                    let s = from(&f);
                    (f, s)
                })
                .filter(|(f, s)| *s < f.size() || f.size() == 0.0)
                .collect();
            let total: f64 = todo.iter().map(|(f, s)| f.size() - s).sum();
            uploading.try_set(Some(Uploading { files: todo.len(), total, ..Default::default() }));
            for (k, (f, start)) in todo.iter().enumerate() {
                uploading.try_update(|u| {
                    if let Some(u) = u {
                        u.file = f.name();
                        u.done_files = k;
                    }
                });
                let r = upload_file(&pid, f, *start, |n| {
                    uploading.try_update(|u| {
                        if let Some(u) = u {
                            u.sent += n;
                        }
                    });
                })
                .await;
                if let Err(e) = r {
                    error.try_set(Some(format!("{}: {e}", f.name())));
                    break;
                }
            }
            uploading.try_set(None);
            refresh();
        });
    };
    let on_pick = move |ev: leptos::ev::Event| {
        let input: web_sys::HtmlInputElement = event_target(&ev);
        if let Some(list) = input.files() {
            upload((0..list.length()).filter_map(|i| list.get(i)).collect());
        }
        input.set_value("");
    };
    let on_drop = move |ev: leptos::ev::DragEvent| {
        ev.prevent_default();
        if let Some(list) = ev.data_transfer().and_then(|d| d.files()) {
            upload((0..list.length()).filter_map(|i| list.get(i)).collect());
        }
    };

    // folder picking is a non-standard attribute the typed HTML API doesn't have
    let folder_input = NodeRef::<leptos::html::Input>::new();
    Effect::new(move |_| {
        if let Some(el) = folder_input.get() {
            let _ = el.set_attribute("webkitdirectory", "");
        }
    });

    let stack = move |_| {
        let pid = id();
        spawn_local(async move {
            match http::post_empty::<Project>(&format!("/api/projects/{pid}/stack")).await {
                Ok(p) => {
                    log.try_set(Vec::new());
                    project.try_set(Some(p));
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
        });
    };
    // the folder looked at again: what changed (shown until the next stack)
    let refreshed = RwSignal::new(None::<api::FrameRefresh>);
    let refresh_folder = move |_| {
        let pid = id();
        spawn_local(async move {
            match http::post_empty::<api::FrameRefresh>(&format!("/api/projects/{pid}/frames/refresh")).await
            {
                Ok(r) => {
                    refreshed.try_set(Some(r));
                    refresh();
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
        });
    };
    // stop a queued or running stack (the last finished stack stays)
    let cancel_stack = move |_| {
        let pid = id();
        spawn_local(async move {
            match http::post_empty::<Project>(&format!("/api/projects/{pid}/stack/cancel")).await {
                Ok(p) => {
                    project.try_set(Some(p));
                }
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
        });
    };
    let stacking = move || project.with(|p| p.as_ref().is_some_and(Project::stacking));
    // stack again from the header, asked first (what a new stack redoes)
    let confirm_restack = RwSignal::new(false);
    let restack = move |ev| {
        confirm_restack.set(false);
        refreshed.set(None);
        stack(ev);
    };
    let navigate = StoredValue::new_local(use_navigate());
    // asked in the page, not with the browser's confirm() (the Mac app's WebKit view doesn't
    // show JavaScript dialogs: confirm() answers no there)
    let confirm_delete = RwSignal::new(false);
    let delete_project = move |_| {
        confirm_delete.set(false);
        let pid = id();
        spawn_local(async move {
            match http::delete(&format!("/api/projects/{pid}")).await {
                Ok(()) => navigate.with_value(|n| n("/", Default::default())),
                Err(e) => {
                    error.try_set(Some(e));
                }
            }
        });
    };
    let delete_frame = move |name: String| {
        let pid = id();
        spawn_local(async move {
            if let Err(e) = http::delete(&format!("/api/projects/{pid}/frames/{name}")).await {
                error.try_set(Some(e));
            }
            refresh();
        });
    };

    view! {
        // the project's name, state and Delete in the window's pinned header row; errors just below
        <Portal mount=slot("page-header")>
            {move || project.get().map(|p| {
                let (cls, label) = job_label(&p);
                view! {
                    <h1 class="page-title" title=p.name.clone()>{p.name.clone()}</h1>
                    <span class=format!("badge {cls}")>{label}</span>
                    <span class="restack">
                    <Show when=move || !stacking() fallback=move || view! {
                        <button class="small" on:click=cancel_stack
                            title="Stop this stack; the last finished stack stays">"Cancel stack"</button>
                    }>
                    <Show when=move || confirm_restack.get()
                        fallback=move || view! {
                            <button class="small" on:click=move |_| confirm_restack.set(true)
                                disabled=move || busy() || project.with(|p| p.as_ref().is_none_or(|p| p.job.is_none()))
                                title="Stack the frames again with the same settings">"Restack"</button>
                        }>
                        <span class="row small delete-confirm">
                            <span>{move || if project.with(|p| p.as_ref().is_some_and(|p| !p.rc_astro.applied.is_empty())) {
                                "Stack again? Detected regions are found again (your edits replayed), adjustments kept; RC Astro's tools will need running again."
                            } else {
                                "Stack again? Detected regions are found again (your edits replayed); adjustments are kept."
                            }}</span>
                            <button class="primary small" on:click=restack disabled=busy>"Restack"</button>
                            <button class="small" on:click=move |_| confirm_restack.set(false)>"Cancel"</button>
                        </span>
                    </Show>
                    </Show>
                    </span>
                    <span class="spacer"></span>
                    <span class="page-actions">
                    <Show when=move || confirm_delete.get()
                        fallback=move || view! {
                            <button class="danger small" on:click=move |_| confirm_delete.set(true) disabled=busy>"Delete project"</button>
                        }>
                        <span class="row small delete-confirm">
                            <span>{move || if project.with(|p| p.as_ref().is_some_and(|p| p.source.is_some())) {
                                "Delete this project and its results? (The folder's frames are kept.)"
                            } else {
                                "Delete this project, its uploaded frames and its results?"
                            }}</span>
                            <button class="danger small" on:click=delete_project disabled=busy>"Yes, delete"</button>
                            <button class="small" on:click=move |_| confirm_delete.set(false)>"Cancel"</button>
                        </span>
                    </Show>
                    </span>
                }
            })}
        </Portal>
        <Portal mount=slot("page-banner")>
            <Show when=move || error.get().is_some()>
                <div class="error banner" on:click=move |_| error.set(None)>
                    {move || error.get()} <span class="muted small">" (click to dismiss)"</span>
                </div>
            </Show>
        </Portal>

        // ---- frames (with Stack inside): a menu in the header, right of the state badge
        <Portal mount=slot("page-header")>
        <details class="frames-menu" prop:open=move || frames_open.get()
            on:toggle=move |ev| frames_open.set(event_target::<web_sys::HtmlDetailsElement>(&ev).open())
            on:dragover=|ev: leptos::ev::DragEvent| ev.prevent_default() on:drop=on_drop>
            <summary>
                <h2 class="inline">"Frames"</h2>
                <span class="muted small">{move || frames.with(|f| {
                    let n = f.iter().filter(|x| x.complete).count();
                    format!(" {n} frame{} · {}", if n == 1 { "" } else { "s" }, fmt::bytes(f.iter().map(|x| x.size).sum()))
                })}{move || project.get().map(|p| format!(" · {}", job_label(&p).1))}</span>
            </summary>
            <div class="frames-panel">
            {move || project.get().map(|p| retention_note(&p))}
            {move || project.with(|p| p.as_ref().and_then(|p| p.source.clone())).map(|src| view! {
                <div class="row small source">
                    <span>"Frames read in place from "<code>{src}</code></span>
                    <span class="muted">"(nothing there is changed or deleted)"</span>
                </div>
            })}
            <div class="row">
                <Show when=move || project.with(|p| p.as_ref().is_some_and(|p| p.source.is_none()))>
                    <label class="button">
                        "Add files…"
                        <input type="file" multiple hidden on:change=on_pick disabled=busy/>
                    </label>
                    <label class="button">
                        "Add a folder…"
                        <input type="file" multiple hidden node_ref=folder_input on:change=on_pick disabled=busy/>
                    </label>
                </Show>
                <Show when=move || local.get()>
                    <button disabled=busy on:click=move |_| choose_folder()
                        title="Stack the frames of a folder on this computer where they are, without copying them">
                        {move || if project.with(|p| p.as_ref().is_some_and(|p| p.source.is_some())) { "Choose another folder…" } else { "Use a folder in place…" }}
                    </button>
                    <Show when=move || project.with(|p| p.as_ref().is_some_and(|p| p.source.is_some()))>
                        <button class="small" disabled=busy on:click=refresh_folder
                            title="Look at the folder again: frames added, removed or exported again since the last stack">"Refresh"</button>
                        <button class="small" disabled=busy on:click=move |_| set_source(None)
                            title="Upload copies of the frames instead">"Use uploads instead"</button>
                    </Show>
                </Show>
                {move || refreshed.get().map(|r| {
                    let part = |n: usize, what: &str| (n > 0).then(|| format!("{n} {what}"));
                    let parts: Vec<String> =
                        [part(r.added.len(), "added"), part(r.removed.len(), "removed"), part(r.changed.len(), "changed since the last stack")]
                            .into_iter().flatten().collect();
                    let names: Vec<String> = r.added.iter().map(|n| format!("+ {n}"))
                        .chain(r.removed.iter().map(|n| format!("− {n}")))
                        .chain(r.changed.iter().map(|n| format!("~ {n}"))).collect();
                    view! {
                        <span class="small refresh-note" title=names.join("\n")>
                            {if parts.is_empty() { "The folder is as it was.".to_string() } else { format!("The folder: {}. Restack to use them.", parts.join(", ")) }}
                        </span>
                    }
                })}
                <Show when=move || project.with(|p| p.as_ref().is_some_and(|p| p.source.is_none()))>
                    <span class="muted small">"or drop files here. Interrupted uploads resume when the same files are added again."</span>
                </Show>
            </div>
            {move || uploading.get().map(|u| view! {
                <div class="upload">
                    <progress max=u.total.max(1.0) value=u.sent></progress>
                    <span class="small">{format!("{} ({} of {}) · {} of {}", u.file, u.done_files + 1, u.files, fmt::bytes(u.sent as u64), fmt::bytes(u.total as u64))}</span>
                </div>
            })}
            <FrameTable frames project save_settings delete_frame busy/>
            // ---- settings and stacking (inside Frames)
            <details class="sub stack" prop:open=move || stack_open.get()
            on:toggle=move |ev| stack_open.set(event_target::<web_sys::HtmlDetailsElement>(&ev).open())>
            <summary>
                <h2 class="inline">"Stack"</h2>
                <span class="muted small">{move || project.get().map(|p| format!(" {}", job_label(&p).1))}</span>
            </summary>
            {move || project.get().map(|p| view! { <SettingsForm settings=p.settings.clone() save_settings busy/> })}
            <div class="row">
                <button class="primary" on:click=stack disabled=busy>"Stack"</button>
                <Show when=stacking>
                    <button on:click=cancel_stack title="Stop this stack; the last finished stack stays">"Cancel"</button>
                </Show>
                {move || project.get().and_then(|p| p.job).map(|j| {
                    let active = j.state.active();
                    let (stage, f) = progress.get();
                    let (stage, f) = if active && !stage.is_empty() { (stage, f) } else { (j.stage.clone(), j.progress) };
                    view! {
                        <progress max="1" value=f></progress>
                        <span class="small">{format!("{stage} · {:.0}%", f * 100.0)}</span>
                        {j.error.clone().map(|e| view! { <span class="error small">{e}</span> })}
                    }
                })}
            </div>
            <details>
                <summary>{move || format!("Log ({} lines)", log.with(Vec::len))}</summary>
                <pre class="log">{move || log.get().join("\n")}</pre>
            </details>
            <Show when=move || outputs.with(|o| !o.is_empty())>
                <div class="row small">
                    "Download: "
                    {move || outputs.get().into_iter().map(|o| view! {
                        <a href=format!("/api/projects/{}/outputs/{}", id(), o.name) download="">
                            {format!("{} ({})", o.name, fmt::bytes(o.size))}
                        </a>
                    }).collect_view()}
                </div>
            </Show>
        </details>
        </div>
        </details>
        </Portal>


        // ---- result
        // rebuilt only when a new stack finishes, not on every project refresh (which would reset
        // the view and drop the viewer's pending requests)
        {move || done.get().map(|(pid, version)| {
            let pid2 = pid.clone();
            // the region tools' toolbar over the image (the regions panel renders into it)
            let toolbar = document().create_element("div").expect("a toolbar element");
            toolbar.set_class_name("viewer-toolbar");
            // the stack's layers and the view-only exposure, in the side panel (the viewer renders
            // into it)
            let controls = document().create_element("div").expect("a controls element");
            let controls_slot = NodeRef::<leptos::html::Div>::new();
            // the star settings: the Adjustments' Stars tab and the RC Astro section's Reduce
            let stars = RwSignal::new(project.with_untracked(|p| p.as_ref().map(|p| p.stars).unwrap_or_default()));
            {
                let c = controls.clone();
                controls_slot.on_load(move |s| {
                    let _ = s.append_child(&c);
                });
            }
            view! {
            <section class="card result">
                <div class="result-grid" class:side-closed=move || !side_open.get()>
                    <div class="result-main">
                        <Viewer pid=pid.clone() version overlays tool=viewer_tool on_gesture canvas preview adjusted crop_frame=frame
                            overlay=toolbar.clone() controls=controls.clone()/>
                    </div>
                    <aside class="result-side">
                        <button class="small side-toggle"
                            title=move || if side_open.get() { "Fold the adjustments away (the image widens)" } else { "Show the adjustments" }
                            on:click=move |_| toggle_side()>
                            {move || if side_open.get() { "▶" } else { "◀ Adjustments" }}
                        </button>
                        <details class="stacked-box" open>
                            <summary><h3 class="inline">"Stacked Frames"</h3>
                                <span class="muted small">" the result, its sky and ground, the matte"</span></summary>
                            <div node_ref=controls_slot></div>
                        </details>
                        <details class="regions-box" open>
                            <summary><h3 class="inline">"Regions"</h3></summary>
                            <RegionsPanel pid=pid2.clone() project error overlays tool gestures show=region_show toolbar selected=selected_region/>
                        </details>
                        <crate::rcastro::RcAstroPanel pid=pid2.clone() project error stars/>
                        <FramingPanel pid=pid2.clone() project error tool=frame_tool gestures=frame_gestures frame/>
                        <AdjustPanel pid=pid2 project error canvas preview adjusted selected_region stars/>
                    </aside>
                </div>
            </section>
        }})}
    }
}

#[component]
fn SettingsForm(
    settings: Settings,
    save_settings: impl Fn(Box<dyn FnOnce(&mut Settings)>) + Copy + Send + Sync + 'static,
    busy: impl Fn() -> bool + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let s = settings;
    view! {
        <details class="settings-box">
                <summary>"Settings"</summary>
                <div class="settings">
                    {number_input("Rejection (σ)", "Samples further than this many robust sigmas from the median are rejected (planes, satellites)",
                        s.kappa as f64, "0.1", busy, move |v| save_settings(Box::new(move |s| s.kappa = v as f32)))}
                    {number_input("Ground light tolerance (%)", "Use frames whose ground is at most this much brighter than the darkest (headlamps, cars)",
                        s.ground_tol * 100.0, "1", busy, move |v| save_settings(Box::new(move |s| s.ground_tol = v / 100.0)))}
                    {number_input("Skyline margin (px)", "How far a frame's own ground is grown before its sky is used",
                        s.edge as f64, "1", busy, move |v| save_settings(Box::new(move |s| s.edge = v.max(0.0) as usize)))}
                    {number_input("Background matching scale (px, 0 = off)", "Match each frame's sky background to the median at this scale",
                        s.level_scale, "1", busy, move |v| save_settings(Box::new(move |s| s.level_scale = v.max(0.0))))}
                    <label title="Lighten satellite, plane and meteor trails back in instead of removing them">
                        <input type="checkbox" prop:checked=s.keep_streaks.is_some() disabled=busy
                            on:change=move |ev| { let on = event_target_checked(&ev); save_settings(Box::new(move |s| s.keep_streaks = on.then_some(150.0))) }/>
                        "Keep trails (≥ 150 px)"
                    </label>
                    <label title="Composite with the binary sky mask instead of the soft matte">
                        <input type="checkbox" prop:checked=s.hard_mask.is_some() disabled=busy
                            on:change=move |ev| { let on = event_target_checked(&ev); save_settings(Box::new(move |s| s.hard_mask = on.then_some(1.5))) }/>
                        "Hard mask (1.5 px feather)"
                    </label>
                </div>
        </details>
    }
}

/// A frame's check, in the frame list: ✓, or what stands out (the numbers in the tooltip).
fn check_badge(c: api::FrameCheck) -> impl IntoView {
    use api::FrameFlag;
    let short = |f: FrameFlag| match f {
        FrameFlag::Light => "light",
        FrameFlag::MaybeLight => "light?",
        FrameFlag::Twilight => "twilight",
        FrameFlag::Dark => "dark",
        FrameFlag::Bumped => "moved",
        FrameFlag::FewStars => "few stars",
    };
    let mut title: Vec<String> = c.flags.iter().map(|f| f.describe().to_string()).collect();
    title.push(format!(
        "light {:.1} % of the frame · sky ×{:.2} the night's darkest · stars ×{:.2} the batch's · moved {:.1} px",
        c.light * 100.0,
        c.sky,
        c.stars,
        c.shift
    ));
    let strong = c.flags.iter().any(|f| f.suggests_excluding());
    let (cls, text) = if c.flags.is_empty() {
        ("check ok", "✓".to_string())
    } else {
        (
            if strong { "check warn" } else { "check note" },
            format!("⚠ {}", c.flags.iter().map(|&f| short(f)).collect::<Vec<_>>().join(", ")),
        )
    };
    view! { <span class=cls title=title.join("\n")>{text}</span> }
}

/// The element an event came from, as a concrete type.
fn event_target<T: JsCast>(ev: &leptos::ev::Event) -> T {
    ev.target().unwrap().unchecked_into::<T>()
}

/// A number input bound to one settings field.
fn number_input(
    label: &'static str,
    title: &'static str,
    value: f64,
    step: &'static str,
    busy: impl Fn() -> bool + Copy + Send + Sync + 'static,
    on_set: impl Fn(f64) + Send + Sync + 'static,
) -> impl IntoView {
    view! {
        <label title=title>
            {label}
            <input type="number" step=step prop:value=value.to_string() disabled=busy
                on:change=move |ev| {
                    let input: web_sys::HtmlInputElement = event_target(&ev);
                    if let Ok(v) = input.value().parse::<f64>() { on_set(v); }
                }/>
        </label>
    }
}

fn retention_note(p: &Project) -> impl IntoView + use<> {
    if let Some(t) = p.raws_deleted_at {
        Some(
            view! { <p class="muted small">{format!("The raws were deleted at {} (2 hours after the stack). Upload them again to stack again.", fmt::when(t))}</p> },
        )
    } else {
        p.raws_delete_after.map(|t| view! {
            <p class="muted small">{format!("The raws are kept until {} (2 hours after the stack), then deleted.", fmt::time_of_day(t))}</p>
        })
    }
}

/// An element of the app's header to mount a portal into (see `main.rs`; the page body if it
/// is somehow missing).
fn slot(id: &str) -> web_sys::Element {
    document().get_element_by_id(id).unwrap_or_else(|| document().body().expect("a page body").into())
}
