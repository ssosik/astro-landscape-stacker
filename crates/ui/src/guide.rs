//! The usage guide: `docs/guide.md`, built into the app and rendered from Markdown, with ids
//! on the headings so its contents links work.

use leptos::prelude::*;
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd};

/// The guide's Markdown (the same file as in the repository).
const GUIDE: &str = include_str!("../../../docs/guide.md");

/// Where the reader was in the guide (scroll offset), kept in this browser.
const SCROLL_KEY: &str = "astro-stacker.guide-scroll";

/// The guide in a drawer over the right of the window: the page under it (a project, with its
/// zoom, tabs and selection) stays as it is, and the guide keeps its place between openings
/// (and across restarts: the scroll offset is kept in this browser). Its contents links scroll
/// within the drawer; Escape closes it.
#[component]
pub fn GuideDrawer(open: RwSignal<bool>) -> impl IntoView {
    let html = to_html(GUIDE);
    let body = NodeRef::<leptos::html::Div>::new();
    let restored = StoredValue::new(false);
    // back to where the reader was, the first time it opens
    Effect::new(move |_| {
        if !open.get() || restored.get_value() {
            return;
        }
        restored.set_value(true);
        let saved =
            storage().and_then(|s| s.get_item(SCROLL_KEY).ok().flatten()).and_then(|v| v.parse::<i32>().ok());
        if let Some(top) = saved {
            request_animation_frame(move || {
                if let Some(b) = body.get_untracked() {
                    b.set_scroll_top(top);
                }
            });
        }
    });
    let keys = window_event_listener(leptos::ev::keydown, move |ev| {
        if ev.key() == "Escape" && open.get_untracked() {
            open.set(false);
        }
    });
    on_cleanup(move || keys.remove());
    let on_scroll = move |_| {
        if let (Some(b), Some(s)) = (body.get_untracked(), storage()) {
            let _ = s.set_item(SCROLL_KEY, &b.scroll_top().to_string());
        }
    };
    // contents links: scroll the drawer, don't navigate the page under it
    let on_click = move |ev: leptos::ev::MouseEvent| {
        use wasm_bindgen::JsCast;
        let Some(a) = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|e| e.closest("a").ok().flatten())
        else {
            return;
        };
        let Some(href) = a.get_attribute("href") else { return };
        if let Some(id) = href.strip_prefix('#') {
            ev.prevent_default();
            // within the drawer (the /guide page has the same ids)
            let target =
                body.get_untracked().and_then(|b| b.query_selector(&format!("[id='{id}']")).ok().flatten());
            if let Some(target) = target {
                target.scroll_into_view();
            }
        }
    };
    view! {
        <aside class="guide-drawer" style:display=move || if open.get() { "flex" } else { "none" }>
            <div class="guide-drawer-bar row">
                <strong>"Guide"</strong>
                <span class="spacer"></span>
                <a class="small" href="/guide" on:click=move |_| open.set(false) title="The guide as a page of its own">"Open as a page"</a>
                <button class="small" on:click=move |_| open.set(false) title="Close (Escape); the guide keeps your place">"Close"</button>
            </div>
            <div class="guide-drawer-body" node_ref=body on:scroll=on_scroll>
                <article class="guide" inner_html=html on:click=on_click></article>
            </div>
        </aside>
    }
}

#[component]
pub fn GuidePage() -> impl IntoView {
    let html = to_html(GUIDE);
    view! { <article class="card guide" inner_html=html></article> }
}

/// GitHub's heading anchors: lower case, spaces to `-`, other punctuation dropped.
fn slug(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c.to_ascii_lowercase()),
            _ => None,
        })
        .collect()
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn to_html(md: &str) -> String {
    let mut events: Vec<Event> = Parser::new_ext(md, Options::ENABLE_TABLES).collect();
    // give each heading the id of its text
    let mut i = 0;
    while i < events.len() {
        if let Event::Start(Tag::Heading { .. }) = &events[i] {
            let mut text = String::new();
            let mut j = i + 1;
            while j < events.len() && !matches!(events[j], Event::End(TagEnd::Heading(_))) {
                if let Event::Text(t) | Event::Code(t) = &events[j] {
                    text.push_str(t);
                }
                j += 1;
            }
            if let Event::Start(Tag::Heading { id, .. }) = &mut events[i] {
                *id = Some(CowStr::from(slug(&text)));
            }
            i = j;
        }
        i += 1;
    }
    let mut out = String::new();
    pulldown_cmark::html::push_html(&mut out, events.into_iter());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_get_their_anchors() {
        assert_eq!(slug("Suggested edits: a worked example"), "suggested-edits-a-worked-example");
        let h = to_html("## The stretch and sky colour\n\n[x](#the-stretch-and-sky-colour)");
        assert!(h.contains(r#"<h2 id="the-stretch-and-sky-colour">"#), "{h}");
        // every contents link of the guide has its heading
        let html = to_html(GUIDE);
        for link in GUIDE.split("](#").skip(1) {
            let id = &link[..link.find(')').unwrap()];
            assert!(html.contains(&format!(r#"id="{id}""#)), "no heading for #{id}");
        }
    }
}
