//! The usage guide: `docs/guide.md`, built into the app and rendered from Markdown, with ids
//! on the headings so its contents links work.

use leptos::prelude::*;
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd};

/// The guide's Markdown (the same file as in the repository).
const GUIDE: &str = include_str!("../../../docs/guide.md");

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
