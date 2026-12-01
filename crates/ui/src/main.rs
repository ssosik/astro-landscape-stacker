//! astro-stacker browser UI: projects, upload, stacking with live progress, and a tiled viewer
//! of the result and its layers. Client-side rendered with Leptos; talks to the server's JSON
//! API (`server::api`) with the types of the `api` crate.

mod api;
mod fmt;
mod project;
mod projects;
mod upload;
mod viewer;

use leptos::prelude::*;
use leptos_router::components::{Route, Router, Routes};
use leptos_router::path;

#[component]
fn App() -> impl IntoView {
    view! {
        <Router>
            <header class="top">
                <a href="/" class="brand">"astro-stacker"</a>
            </header>
            <main>
                <Routes fallback=|| view! { <p class="muted">"Page not found."</p> }>
                    <Route path=path!("/") view=projects::ProjectsPage/>
                    <Route path=path!("/p/:id") view=project::ProjectPage/>
                </Routes>
            </main>
        </Router>
    }
}

fn main() {
    console_error_panic_hook::set_once();
    mount_to_body(App);
}
