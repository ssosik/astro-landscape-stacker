//! Calls to the server's JSON API.

use gloo_net::http::{Request, Response};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// One file of the last stack's results.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub struct Output {
    pub name: String,
    pub size: u64,
}

pub type Res<T> = Result<T, String>;

/// Turn a non-2xx response into its `{"error": …}` message.
async fn check(r: Response) -> Res<Response> {
    if r.ok() {
        return Ok(r);
    }
    let status = r.status();
    let body = r.text().await.unwrap_or_default();
    let msg = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v["error"].as_str().map(String::from))
        .unwrap_or(body);
    Err(format!("{msg} ({status})"))
}

pub async fn delete(url: &str) -> Res<()> {
    let r = Request::delete(url).send().await.map_err(net)?;
    check(r).await.map(|_| ())
}

/// `DELETE` that answers with JSON.
pub async fn delete_json<T: DeserializeOwned>(url: &str) -> Res<T> {
    let r = Request::delete(url).send().await.map_err(net)?;
    check(r).await?.json().await.map_err(net)
}

pub async fn get<T: DeserializeOwned>(url: &str) -> Res<T> {
    let r = Request::get(url).send().await.map_err(net)?;
    check(r).await?.json().await.map_err(net)
}

/// A binary response.
pub async fn get_bytes(url: &str) -> Res<Vec<u8>> {
    let r = Request::get(url).send().await.map_err(net)?;
    check(r).await?.binary().await.map_err(net)
}

fn net(e: impl std::fmt::Display) -> String {
    format!("network error: {e}")
}

pub async fn patch_json<B: Serialize, T: DeserializeOwned>(url: &str, body: &B) -> Res<T> {
    let r = Request::patch(url).json(body).map_err(net)?.send().await.map_err(net)?;
    check(r).await?.json().await.map_err(net)
}

pub async fn post_empty<T: DeserializeOwned>(url: &str) -> Res<T> {
    let r = Request::post(url).send().await.map_err(net)?;
    check(r).await?.json().await.map_err(net)
}

pub async fn post_json<B: Serialize, T: DeserializeOwned>(url: &str, body: &B) -> Res<T> {
    let r = Request::post(url).json(body).map_err(net)?.send().await.map_err(net)?;
    check(r).await?.json().await.map_err(net)
}

/// `POST` with a JSON body, for an answer without one (`202 Accepted`).
pub async fn post_json_accepted<B: Serialize>(url: &str, body: &B) -> Res<()> {
    let r = Request::post(url).json(body).map_err(net)?.send().await.map_err(net)?;
    check(r).await.map(|_| ())
}

/// Upload a byte range (a `Blob`) of a frame.
pub async fn put_blob(url: &str, blob: web_sys::Blob) -> Res<()> {
    let r = Request::put(url).body(blob).map_err(net)?.send().await.map_err(net)?;
    check(r).await.map(|_| ())
}

pub async fn put_json<B: Serialize, T: DeserializeOwned>(url: &str, body: &B) -> Res<T> {
    let r = Request::put(url).json(body).map_err(net)?.send().await.map_err(net)?;
    check(r).await?.json().await.map_err(net)
}

/// `ws(s)://<host><path>` for the page's origin.
pub fn ws_url(path: &str) -> String {
    let loc = web_sys::window().unwrap().location();
    let proto = if loc.protocol().unwrap_or_default() == "https:" { "wss" } else { "ws" };
    format!("{proto}://{}{path}", loc.host().unwrap_or_default())
}
