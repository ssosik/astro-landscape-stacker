//! Server API tests: projects, resumable uploads and their limits, raw retention, and a whole
//! stack of the CI batch through the API (skipped without testdata/ci unless
//! ASTRO_REQUIRE_CI_DATA is set, as in CI).

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use server::jobs::Event;
use server::store::JobState;
use tower::ServiceExt;

async fn call(app: &Router, method: &str, uri: &str, body: Body, json_ct: bool) -> (StatusCode, Vec<u8>) {
    let mut req = Request::builder().method(method).uri(uri);
    if json_ct {
        req = req.header("content-type", "application/json");
    }
    let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    (status, resp.into_body().collect().await.unwrap().to_bytes().to_vec())
}

async fn call_json(app: &Router, method: &str, uri: &str, v: Option<Value>) -> (StatusCode, Value) {
    let body = v.map_or(Body::empty(), |v| Body::from(v.to_string()));
    let (s, b) = call(app, method, uri, body, true).await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

/// The preview proxy, region proxies and adjustment layers.
async fn check_adjust(app: &Router, id: &str) {
    let (s, body) = call(app, "GET", &format!("/api/projects/{id}/proxy"), Body::empty(), false).await;
    assert_eq!(s, StatusCode::OK);
    let n = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
    let info: api::ProxyInfo = serde_json::from_slice(&body[4..4 + n]).unwrap();
    assert_eq!((info.width, info.height), (1600, 1600), "a 1600 px image is its own proxy");
    assert_eq!(body.len(), 4 + n + 1600 * 1600 * 6);
    assert!(info.stretch.top > 0.0);
    let (_, p) = call_json(app, "GET", &format!("/api/projects/{id}"), None).await;
    let rid = p["regions"][0]["id"].as_str().unwrap().to_string();
    let (s, m) =
        call(app, "GET", &format!("/api/projects/{id}/regions/{rid}/proxy"), Body::empty(), false).await;
    assert_eq!((s, m.len()), (StatusCode::OK, 1600 * 1600));
    let layers = json!([
        {"id": "a", "params": {"exposure": 0.5}},
        {"id": "b", "region": rid, "enabled": false, "params": {"saturation": 0.3}}
    ]);
    let (s, p) = call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(layers)).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(p["adjust"][0]["params"]["exposure"], 0.5);
    assert_eq!(p["adjust"][0]["enabled"], true, "enabled by default");
    assert_eq!(p["adjust"][1]["params"]["contrast"], 0.0, "missing settings are no change");
    let bad = json!([{"id": "c", "region": "nope", "params": {}}]);
    assert_eq!(
        call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(bad)).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(json!([]))).await.0,
        StatusCode::OK
    );

    // adjusted tiles: with no layers they match the result tiles; exposure brightens them
    let jpg = |uri: String| {
        let app = app.clone();
        async move {
            let (s, b) = call(&app, "GET", &uri, Body::empty(), false).await;
            assert_eq!(s, StatusCode::OK, "{uri}");
            zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(b)).decode().unwrap()
        }
    };
    let mean = |v: &[u8]| v.iter().map(|&x| x as f64).sum::<f64>() / v.len() as f64;
    let plain = jpg(format!("/api/projects/{id}/tiles/result/0/1_1.jpg")).await;
    let adj = jpg(format!("/api/projects/{id}/adjusted/0/1_1.jpg")).await;
    assert_eq!(plain.len(), adj.len());
    let diff =
        plain.iter().zip(&adj).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>() / plain.len() as f64;
    let signed = adj.iter().zip(&plain).map(|(a, b)| *a as f64 - *b as f64).sum::<f64>() / plain.len() as f64;
    // the same picture: no offset beyond rounding, the rest JPEG noise of a starry tile
    assert!(
        signed.abs() < 1.0 && diff < 4.0,
        "no layers: the plain tile ({signed:.2} offset, {diff:.2} noise)"
    );
    let coarse = jpg(format!("/api/projects/{id}/adjusted/2/0_0.jpg")).await;
    let coarse_plain = jpg(format!("/api/projects/{id}/tiles/result/2/0_0.jpg")).await;
    assert!((mean(&coarse) - mean(&coarse_plain)).abs() < 2.0, "a reduced level too");
    let one = json!([{"id": "e", "params": {"exposure": 1.0}}]);
    assert_eq!(
        call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(one)).await.0,
        StatusCode::OK
    );
    let bright = jpg(format!("/api/projects/{id}/adjusted/0/1_1.jpg?h=1")).await;
    assert!(mean(&bright) > mean(&plain) + 10.0, "{} vs {}", mean(&bright), mean(&plain));
    let solo_other = jpg(format!("/api/projects/{id}/adjusted/0/1_1.jpg?only=nope")).await;
    assert!((mean(&solo_other) - mean(&plain)).abs() < 2.0, "solo on another layer: no change");
    // the export: full size, the same picture as the tiles, with the layers applied
    let export = |file: &str| {
        let (app, uri) = (app.clone(), format!("/api/projects/{id}/export/{file}"));
        async move {
            let resp = app.oneshot(Request::get(&uri).body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "{uri}");
            let cd = resp.headers()["content-disposition"].to_str().unwrap().to_string();
            (cd, resp.into_body().collect().await.unwrap().to_bytes().to_vec())
        }
    };
    let (cd, jpg_bright) = export("export.jpg").await; // exposure +1 is still set
    assert!(cd.contains("attachment") && cd.contains("-edit.jpg"), "{cd}");
    let bright_full =
        zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpg_bright)).decode().unwrap();
    assert_eq!(bright_full.len(), 1600 * 1600 * 3);
    assert_eq!(
        call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(json!([]))).await.0,
        StatusCode::OK
    );
    let (_, jpg_plain) = export("export.jpg").await;
    let full = zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpg_plain)).decode().unwrap();
    // tile 1_1 of level 0 is pixels 512..1024 x 512..1024
    let crop: Vec<u8> =
        (512..1024).flat_map(|y| full[(y * 1600 + 512) * 3..(y * 1600 + 1024) * 3].to_vec()).collect();
    let off = crop.iter().zip(&plain).map(|(a, b)| *a as f64 - *b as f64).sum::<f64>() / plain.len() as f64;
    assert!(off.abs() < 1.0, "the export is the tiles' picture (offset {off:.2})");
    assert!(mean(&bright_full) > mean(&full) + 10.0);
    // straighten and crop: a plain crop is the same pixels; a turn keeps the auto crop's size
    let framing_uri = format!("/api/projects/{id}/framing");
    let (s, p) =
        call_json(app, "PUT", &framing_uri, Some(json!({"angle": 0.0, "crop": [0.25, 0.5, 0.75, 1.0]})))
            .await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(p["framing"]["crop"], json!([0.25, 0.5, 0.75, 1.0]));
    let (_, jpg_crop) = export("export.jpg").await;
    let cropped =
        zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpg_crop)).decode().unwrap();
    assert_eq!(cropped.len(), 800 * 800 * 3);
    let same: Vec<u8> =
        (800..1600).flat_map(|y| full[(y * 1600 + 400) * 3..(y * 1600 + 1200) * 3].to_vec()).collect();
    let off = cropped.iter().zip(&same).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>()
        / same.len() as f64;
    assert!(off < 1.5, "the crop is the same picture (mean difference {off:.2})");
    assert_eq!(call_json(app, "PUT", &framing_uri, Some(json!({"angle": 5.0}))).await.0, StatusCode::OK);
    let (_, jpg_turned) = export("export.jpg").await;
    let turned =
        zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpg_turned)).decode().unwrap();
    // 5 degrees on a square keeps 1 / (cos 5° + sin 5°) of each side
    let side = (1600.0 / (5f64.to_radians().cos() + 5f64.to_radians().sin())).round() as usize;
    assert!((turned.len() / 3).abs_diff(side * side) <= 2 * side + 1, "{} vs {side}²", turned.len() / 3);
    for bad in
        [json!({"angle": 60.0}), json!({"crop": [0.5, 0.0, 0.4, 1.0]}), json!({"crop": [0.0, 0.0, 1.0, 2.0]})]
    {
        assert_eq!(
            call_json(app, "PUT", &framing_uri, Some(bad.clone())).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    assert_eq!(call_json(app, "PUT", &framing_uri, Some(json!({}))).await.0, StatusCode::OK);
    // the stretch: a stronger asinh brightens the faint sky; bad settings are refused
    let tone_uri = format!("/api/projects/{id}/tone");
    let (s, p) = call_json(app, "PUT", &tone_uri, Some(json!({"factor": 40.0}))).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!((p["tone"]["factor"].as_f64(), p["tone"]["white"].as_f64()), (Some(40.0), Some(1.0)));
    let (_, jpg_stretched) = export("export.jpg").await;
    let stretched =
        zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpg_stretched)).decode().unwrap();
    assert!(mean(&stretched) > mean(&full) + 10.0, "{} vs {}", mean(&stretched), mean(&full));
    let ghs = json!({"curve": "ghs", "ghs": {"d": 3.0, "b": 2.0, "sp": 0.05, "lp": 0.0, "hp": 1.0}});
    assert_eq!(call_json(app, "PUT", &tone_uri, Some(ghs)).await.0, StatusCode::OK);
    // colour: keep the colour and boost it, and the export is more colourful
    let chroma = |img: &[u8]| {
        img.as_chunks::<3>()
            .0
            .iter()
            .map(|p| (p.iter().max().unwrap() - p.iter().min().unwrap()) as f64)
            .sum::<f64>()
            / (img.len() / 3) as f64
    };
    let (s, p) = call_json(app, "PUT", &tone_uri, Some(json!({"keep_color": 1.0, "saturation": 1.0}))).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    let (_, jpg_colour) = export("export.jpg").await;
    let colour =
        zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpg_colour)).decode().unwrap();
    assert!(chroma(&colour) > chroma(&full) * 1.2, "{} vs {}", chroma(&colour), chroma(&full));
    for bad in [
        json!({"black": 0.5, "white": 0.4}),
        json!({"factor": 0.0}),
        json!({"ghs": {"sp": 2.0}}),
        json!({"keep_color": 1.5}),
        json!({"saturation": 3.0}),
    ] {
        assert_eq!(
            call_json(app, "PUT", &tone_uri, Some(bad.clone())).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    assert_eq!(
        call_json(app, "PUT", &tone_uri, Some(json!({}))).await.0,
        StatusCode::OK,
        "back to the default"
    );
    // a stretch of the sky region's own: the sky brightens, the lake below does not
    let band = |img: &[u8], y0: usize, y1: usize| mean(&img[y0 * 1600 * 3..y1 * 1600 * 3]);
    let own = json!([{"id": "s", "region": rid, "tone": {"factor": 60.0}}]);
    let (s, p) = call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(own)).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    let (_, jpg_sky) = export("export.jpg").await;
    let sky_only =
        zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpg_sky)).decode().unwrap();
    assert!(band(&sky_only, 0, 300) > band(&full, 0, 300) + 10.0, "the sky is stretched harder");
    assert!((band(&sky_only, 1400, 1600) - band(&full, 1400, 1600)).abs() < 1.5, "the lake is untouched");
    let bad = json!([{"id": "s", "region": rid, "tone": {"factor": -1.0}}]);
    assert_eq!(
        call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(bad)).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(json!([]))).await.0,
        StatusCode::OK
    );
    // a background correction (a constant 0.05 taken off) darkens the export; bad ones are refused
    let mut coef = vec![vec![0.0; 15]; 3];
    for c in &mut coef {
        c[0] = 0.05;
    }
    let bg = json!({"degree": 1, "coef": coef, "target": [0.0, 0.0, 0.0], "strength": 1.0, "neutral": false});
    let layer = json!([{"id": "b", "params": {"background": bg}}]);
    let (s, p) = call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(layer)).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    let (_, jpg_bg) = export("export.jpg").await;
    let flattened =
        zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpg_bg)).decode().unwrap();
    assert!(mean(&flattened) < mean(&full) - 5.0, "{} vs {}", mean(&flattened), mean(&full));
    let bad = json!([{"id": "b", "params": {"background": {"degree": 9, "coef": coef, "target": [0.0, 0.0, 0.0], "strength": 1.0, "neutral": false}}}]);
    assert_eq!(
        call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(bad)).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(json!([]))).await.0,
        StatusCode::OK
    );
    // a tone curve lifting the mid-tones brightens the export; a point outside 0..1 is refused
    let mut pts = vec![[0.0, 0.0]; 8];
    (pts[0], pts[1], pts[2]) = ([0.0, 0.0], [0.4, 0.6], [1.0, 1.0]);
    let layer = json!([{"id": "c", "params": {"curve": {"n": 3, "pts": pts}, "hsl": {"bands": vec![[0.0, 0.5, 0.0]; 8]}, "scnr": 0.5}}]);
    let (s, p) = call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(layer)).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    let (_, jpg_curve) = export("export.jpg").await;
    let curved =
        zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpg_curve)).decode().unwrap();
    assert!(mean(&curved) > mean(&full) + 5.0, "{} vs {}", mean(&curved), mean(&full));
    pts[1] = [0.4, 1.5];
    let bad = json!([{"id": "c", "params": {"curve": {"n": 3, "pts": pts}}}]);
    assert_eq!(
        call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(bad)).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(json!([]))).await.0,
        StatusCode::OK
    );

    // detail (neighbourhood settings): a full-resolution tile is the same as that area of the
    // export (both rendered with margins), and the settings change the picture
    let layer = json!([{"id": "d", "params": {"detail": {"clarity": 0.8, "denoise": 0.6, "sharpen": 0.5, "color_denoise": 0.5, "soften": 0.4}}}]);
    let (s, p) = call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(layer)).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    let tile = jpg(format!("/api/projects/{id}/adjusted/0/1_1.jpg?h=detail")).await;
    let (_, jpg_detail) = export("export.jpg").await;
    let detailed =
        zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpg_detail)).decode().unwrap();
    let crop: Vec<u8> =
        (512..1024).flat_map(|y| detailed[(y * 1600 + 512) * 3..(y * 1600 + 1024) * 3].to_vec()).collect();
    let off = tile.iter().zip(&crop).map(|(a, b)| *a as f64 - *b as f64).sum::<f64>() / crop.len() as f64;
    let noise =
        tile.iter().zip(&crop).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>() / crop.len() as f64;
    assert!(off.abs() < 1.0 && noise < 4.0, "tile vs export: offset {off:.2}, difference {noise:.2}");
    let changed =
        crop.iter().zip(&plain).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>() / plain.len() as f64;
    assert!(changed > 2.0, "the detail settings change the picture ({changed:.2})");
    for bad in [json!({"sharpen": 5.0}), json!({"soften": 2.0})] {
        let bad = json!([{"id": "d", "params": {"detail": bad}}]);
        assert_eq!(
            call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(bad)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(json!([]))).await.0,
        StatusCode::OK
    );

    // stars on their own: separating changes nothing by itself; reducing them darkens the sky
    let stars_uri = format!("/api/projects/{id}/stars");
    let (s, b) = call(app, "GET", &format!("/api/projects/{id}/stars-proxy"), Body::empty(), false).await;
    assert_eq!((s, &b[..4], b.len()), (StatusCode::OK, &b"ALF1"[..], 16 + 1600 * 1600 * 6));
    let (s, p) = call_json(app, "PUT", &stars_uri, Some(json!({"separate": true, "view": "stars"}))).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(p["stars"]["view"], "all", "the view is not saved");
    let (_, jpg_sep) = export("export.jpg").await;
    let sep = zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpg_sep)).decode().unwrap();
    let off = sep.iter().zip(&full).map(|(a, b)| *a as f64 - *b as f64).sum::<f64>() / full.len() as f64;
    assert!(off.abs() < 0.5, "separated and added back: the same picture ({off:.2})");
    assert_eq!(
        call_json(app, "PUT", &stars_uri, Some(json!({"separate": true, "reduce": 1.0}))).await.0,
        StatusCode::OK
    );
    let (_, jpg_red) = export("export.jpg").await;
    let reduced = zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(jpg_red)).decode().unwrap();
    assert!(band(&reduced, 0, 300) < band(&full, 0, 300) - 0.2, "fewer star pixels in the sky");
    assert_eq!(
        call_json(app, "PUT", &stars_uri, Some(json!({"reduce": 2.0}))).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(call_json(app, "PUT", &stars_uri, Some(json!({}))).await.0, StatusCode::OK);
    let (cd, tif) = export("export.tif").await;
    assert!(cd.ends_with("-edit.tif\""), "{cd}");
    assert_eq!(&tif[..4], b"II*\0", "a little-endian TIFF");
    assert!(tif.len() > 1_000_000);
    // colour managed: an sRGB profile by default, Display P3 when asked; JPEGs carry it too
    let has = |b: &[u8], what: &str| {
        let w: Vec<u8> = what.encode_utf16().flat_map(u16::to_be_bytes).collect();
        b.windows(w.len()).any(|x| x == w)
    };
    assert!(has(&tif, "sRGB (astro-landscape-stacker)"), "the TIFF has the sRGB profile");
    let (_, tif_p3) = export("export.tif?space=display-p3").await;
    assert!(has(&tif_p3, "Display P3 (astro-landscape-stacker)"));
    let (_, jpg_p3) = export("export.jpg?space=display-p3").await;
    assert!(
        has(&jpg_p3, "Display P3 (astro-landscape-stacker)")
            && jpg_p3.windows(12).any(|x| x == b"ICC_PROFILE\0")
    );
    let (s, c) = call_json(app, "GET", &format!("/api/projects/{id}/color"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(c["source"].is_null(), "the test frames are DNGs: sRGB working colours ({c})");
    // the source profile falls back to sRGB
    let (_, tif_src) = export("export.tif?space=source").await;
    assert!(has(&tif_src, "sRGB (astro-landscape-stacker)"));
    assert_eq!(
        call(app, "GET", &format!("/api/projects/{id}/export/export.tif?space=lab"), Body::empty(), false)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(app, "GET", &format!("/api/projects/{id}/export/x.png"), Body::empty(), false).await.0,
        StatusCode::NOT_FOUND
    );
    for bad in ["adjusted/0/9_9.jpg", "adjusted/9/0_0.jpg", "adjusted/0/1_x.jpg"] {
        let s = call(app, "GET", &format!("/api/projects/{id}/{bad}"), Body::empty(), false).await.0;
        assert_eq!(s, StatusCode::NOT_FOUND, "{bad}");
    }
    assert_eq!(
        call_json(app, "PUT", &format!("/api/projects/{id}/adjust"), Some(json!([]))).await.0,
        StatusCode::OK
    );
}

/// Cancelling: a queued stack at once, a running one soon; the last finished stack stays in
/// place (viewable, its regions untouched) and nothing half-made is left.
async fn check_cancel(app: &Router, state: &server::AppState, id: &str) {
    let uri = |p: &str| format!("/api/projects/{id}/{p}");
    assert_eq!(
        call_json(app, "POST", &uri("stack/cancel"), None).await.0,
        StatusCode::CONFLICT,
        "nothing to cancel"
    );
    let before = call_json(app, "GET", &format!("/api/projects/{id}"), None).await.1;
    let done_at = before["job"]["finished_at"].clone();
    // a second project waits behind this one's stack: cancelled while queued
    let other = new_project(app).await;
    assert_eq!(call_json(app, "POST", &uri("stack"), None).await.0, StatusCode::ACCEPTED);
    assert_eq!(
        call_json(app, "POST", &format!("/api/projects/{other}/stack"), None).await.0,
        StatusCode::ACCEPTED
    );
    let (s, p) = call_json(app, "POST", &format!("/api/projects/{other}/stack/cancel"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(p["job"]["state"], "cancelled", "a queued stack is cancelled at once");
    // the running one: once it has started, the last stack is still viewable meanwhile
    let t = std::time::Instant::now();
    loop {
        let p = call_json(app, "GET", &format!("/api/projects/{id}"), None).await.1;
        if p["job"]["state"] == "running" && p["job"]["stage"] != "Starting" {
            assert_eq!(p["previous"]["finished_at"], done_at, "the finished stack's job kept");
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(60), "{p}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (s, _) = call(app, "GET", &uri("outputs/stack-preview.jpg"), Body::empty(), false).await;
    assert_eq!(s, StatusCode::OK, "the last stack is served while a new one runs");
    let (s, p) = call_json(app, "POST", &uri("stack/cancel"), None).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    let p = wait_for_job(app, id, Duration::from_secs(120)).await;
    assert_eq!(p["job"]["state"], "cancelled", "{p}");
    assert_eq!(p["job"]["error"], Value::Null);
    assert_eq!(p["previous"]["finished_at"], done_at);
    assert_eq!(p["regions"], before["regions"], "regions untouched");
    assert!(!state.store.new_stack_dir(id).unwrap().exists(), "the half-made stack is removed");
    let (s, _) = call(app, "GET", &uri("outputs/stack-preview.jpg"), Body::empty(), false).await;
    assert_eq!(s, StatusCode::OK, "the last stack stays");
    let (s, _) = call_json(app, "GET", &uri("tiles/result/info.json"), None).await;
    assert_eq!(s, StatusCode::OK);
    let other = wait_for_job(app, &other, Duration::from_secs(10)).await;
    assert_eq!(other["job"]["state"], "cancelled", "the worker skipped the cancelled one");
}

/// Regions on a finished stack: create from the matte, overlay tiles, rename, delete.
async fn check_regions(app: &Router, id: &str) {
    let base = format!("/api/projects/{id}/regions");
    let (s, p) =
        call_json(app, "POST", &base, Some(json!({"name": "Sky", "kind": "sky", "from": "detect"}))).await;
    assert_eq!(s, StatusCode::CREATED, "{p}");
    let sky = p["regions"][0].clone();
    assert_eq!(sky["color"], "#4ea1ff", "the kind's colour");
    let rid = sky["id"].as_str().unwrap().to_string();
    let (s, p) =
        call_json(app, "POST", &base, Some(json!({"name": "Ground", "kind": "ground", "from": "detect"})))
            .await;
    assert_eq!(s, StatusCode::CREATED);
    let gid = p["regions"][1]["id"].as_str().unwrap().to_string();

    // the masks: sky + ground = 255 everywhere, the sky above the ground at the top
    let read = |b: Vec<u8>| {
        let mut r = png::Decoder::new(std::io::Cursor::new(b)).read_info().unwrap();
        let mut buf = vec![0u8; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (1600, 1600));
        buf
    };
    let m_sky = read(call(app, "GET", &format!("{base}/{rid}/mask.png"), Body::empty(), false).await.1);
    let m_ground = read(call(app, "GET", &format!("{base}/{gid}/mask.png"), Body::empty(), false).await.1);
    assert!(m_sky.iter().zip(&m_ground).all(|(a, b)| *a as u16 + *b as u16 == 255));
    assert_eq!(m_sky[10], 255, "top-left is sky");
    assert_eq!(m_ground[1599 * 1600 + 10], 255, "bottom-left is ground");

    // push the sky's edge 10 px into the ground: the band just below the old edge changes
    // hands (the ground gets a live subtract of the sky); undo puts both back
    let col = 800;
    let edge = (0..1600).find(|&y| m_sky[y * 1600 + col] < 128).expect("an edge in the column");
    let push = json!({"op": "push", "amount": 10.0, "feather": 2.0, "into": [gid]});
    let (s, p) = call_json(app, "POST", &format!("{base}/{rid}/edits"), Some(push)).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(p["regions"][1]["uses"], json!([rid]), "the ground gives up what the sky gains");
    let sky2 = read(call(app, "GET", &format!("{base}/{rid}/mask.png"), Body::empty(), false).await.1);
    let ground2 = read(call(app, "GET", &format!("{base}/{gid}/mask.png"), Body::empty(), false).await.1);
    let at = |m: &[u8], y: usize| m[y * 1600 + col];
    assert!(at(&sky2, edge + 5) > 200 && at(&ground2, edge + 5) < 55, "the band changed hands");
    assert!(at(&sky2, edge + 30) < 30 && at(&ground2, edge + 30) > 225, "beyond the push: as it was");
    // limited to a box elsewhere: no change at this column
    let boxed = json!({"op": "push", "amount": 10.0, "area": [[0, 0], [100, 0], [100, 100], [0, 100]]});
    assert_eq!(call_json(app, "POST", &format!("{base}/{rid}/edits"), Some(boxed)).await.0, StatusCode::OK);
    let sky3 = read(call(app, "GET", &format!("{base}/{rid}/mask.png"), Body::empty(), false).await.1);
    assert_eq!(at(&sky3, edge + 12), at(&sky2, edge + 12));
    for bad in [json!({"op": "push", "amount": 0.0}), json!({"op": "push", "amount": 10.0, "into": [rid]})] {
        assert_eq!(
            call_json(app, "POST", &format!("{base}/{rid}/edits"), Some(bad)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    for r in [&gid, &rid, &rid] {
        assert_eq!(call_json(app, "POST", &format!("{base}/{r}/undo"), None).await.0, StatusCode::OK);
    }
    let back = read(call(app, "GET", &format!("{base}/{rid}/mask.png"), Body::empty(), false).await.1);
    assert_eq!(back, m_sky, "undo puts the sky back");

    // overlay tiles in each view, cached with ?v=
    for view in ["inside", "outside", "edge"] {
        let uri = format!("{base}/{rid}/tiles/0/0_1.png?as={view}&v=1");
        let resp = app.clone().oneshot(Request::get(&uri).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        assert!(resp.headers()["cache-control"].to_str().unwrap().contains("immutable"));
    }
    for bad in [
        format!("{base}/{rid}/tiles/0/9_9.png"),
        format!("{base}/nope/tiles/0/0_0.png"),
        format!("{base}/{rid}/tiles/0/0_0.jpg"),
    ] {
        assert_eq!(call(app, "GET", &bad, Body::empty(), false).await.0, StatusCode::NOT_FOUND, "{bad}");
    }

    // rename and recolour; bad input is refused
    let (s, p) = call_json(
        app,
        "PATCH",
        &format!("{base}/{rid}"),
        Some(json!({"name": " Sky above ", "color": "#ABCDEF"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        (p["regions"][0]["name"].as_str(), p["regions"][0]["color"].as_str()),
        (Some("Sky above"), Some("#abcdef"))
    );
    assert_eq!(
        call_json(app, "PATCH", &format!("{base}/{rid}"), Some(json!({"color": "red"}))).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call_json(app, "POST", &base, Some(json!({"name": " ", "kind": "sky", "from": "detect"}))).await.0,
        StatusCode::BAD_REQUEST
    );

    // detection of the other kinds: the CI crop has a lake below the treeline
    let new = |kind: &str, from: &str| {
        let (app, base, body) =
            (app.clone(), base.clone(), json!({"name": kind, "kind": kind, "from": from}));
        async move { call_json(&app, "POST", &base, Some(body)).await }
    };
    let (s, p) = new("water", "detect").await;
    assert_eq!(s, StatusCode::CREATED, "{p}");
    let water = p["regions"][2].clone();
    assert_eq!(water["auto"], true);
    let m_water = read(
        call(app, "GET", &format!("{base}/{}/mask.png", water["id"].as_str().unwrap()), Body::empty(), false)
            .await
            .1,
    );
    let share = m_water.iter().filter(|&&v| v > 127).count() as f64 / m_water.len() as f64;
    assert!((0.25..0.5).contains(&share), "the lake is about 38% of the crop: {share}");
    assert_eq!(m_water[10], 0, "no water in the sky");
    assert_eq!(new("horizon", "detect").await.0, StatusCode::CREATED);
    // trees above the skyline: found or not in this crop; kept out of the indices below
    let (s, p) = new("trees", "detect").await;
    assert!(matches!(s, StatusCode::CREATED | StatusCode::UNPROCESSABLE_ENTITY), "{s} {p}");
    if s == StatusCode::CREATED {
        // detected trees come out of the detected ground, as an edit that undo takes back
        let tid = p["regions"][4]["id"].as_str().unwrap().to_string();
        assert_eq!(p["regions"][1]["uses"], json!([tid]), "{}", p["regions"][1]);
        assert_eq!(p["regions"][1]["edits"], 1);
        assert_eq!(p["regions"][0]["edits"], 0, "the sky is left alone");
        let m_trees = read(call(app, "GET", &format!("{base}/{tid}/mask.png"), Body::empty(), false).await.1);
        let m_g = read(call(app, "GET", &format!("{base}/{gid}/mask.png"), Body::empty(), false).await.1);
        let inside: Vec<usize> = (0..m_trees.len()).filter(|&i| m_trees[i] == 255).collect();
        assert!(inside.iter().all(|&i| m_g[i] == 0), "no ground under full trees");
        let (s, p) = call_json(app, "POST", &format!("{base}/{gid}/undo"), None).await;
        assert_eq!(s, StatusCode::OK, "{p}");
        assert_eq!(
            (p["regions"][1]["edits"].as_u64(), p["regions"][1]["uses"].clone()),
            (Some(0), json!([]))
        );
        let m_back = read(call(app, "GET", &format!("{base}/{gid}/mask.png"), Body::empty(), false).await.1);
        assert_eq!(m_back, m_ground, "the ground as detected");
        assert_eq!(call_json(app, "DELETE", &format!("{base}/{tid}"), None).await.0, StatusCode::OK);
    }
    let (s, p) = new("custom", "empty").await;
    assert_eq!(s, StatusCode::CREATED);
    assert_eq!(p["regions"][4]["auto"], false);

    // brush strokes on the empty region: a plain one, a snapping one, undo
    let cid = p["regions"][4]["id"].as_str().unwrap().to_string();
    let stroke = |body: Value| {
        let (app, uri) = (app.clone(), format!("{base}/{cid}/edits"));
        async move { call_json(&app, "POST", &uri, Some(body)).await }
    };
    let custom_mask = || {
        let (app, uri) = (app.clone(), format!("{base}/{cid}/mask.png"));
        async move { read(call(&app, "GET", &uri, Body::empty(), false).await.1) }
    };
    let (s, p) =
        stroke(json!({"op": "stroke", "add": true, "radius": 40, "points": [[100, 100], [300, 100]]})).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(p["regions"][4]["edits"], 1);
    let m = custom_mask().await;
    assert_eq!((m[100 * 1600 + 200], m[300 * 1600 + 200]), (255, 0), "painted along y = 100 only");
    let (s, p) = stroke(
        json!({"op": "stroke", "add": true, "radius": 60, "snap": true, "points": [[800, 900], [900, 900]]}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(p["regions"][4]["edits"], 2);
    assert!(custom_mask().await[900 * 1600 + 850] > 200, "a snapping stroke keeps what's under its centre");
    assert_eq!(
        stroke(json!({"op": "stroke", "add": true, "radius": 0, "points": [[1, 1]]})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        stroke(json!({"op": "stroke", "add": true, "radius": 5, "points": []})).await.0,
        StatusCode::BAD_REQUEST
    );
    let undo = || {
        let (app, uri) = (app.clone(), format!("{base}/{cid}/undo"));
        async move { call_json(&app, "POST", &uri, None).await }
    };
    let redo = || {
        let (app, uri) = (app.clone(), format!("{base}/{cid}/redo"));
        async move { call_json(&app, "POST", &uri, None).await }
    };
    let (_, p) = undo().await;
    assert_eq!((&p["regions"][4]["edits"], &p["regions"][4]["redo"]), (&json!(1), &json!(1)));
    assert_eq!(custom_mask().await[900 * 1600 + 850], 0, "the snapping stroke is gone");
    assert_eq!(custom_mask().await[100 * 1600 + 200], 255, "the first is kept");
    let (s, p) = redo().await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!((&p["regions"][4]["edits"], &p["regions"][4]["redo"]), (&json!(2), &json!(0)));
    assert!(custom_mask().await[900 * 1600 + 850] > 200, "the snapping stroke is back");
    assert_eq!(redo().await.0, StatusCode::CONFLICT, "nothing to redo");
    assert_eq!(undo().await.1["regions"][4]["edits"], 1);
    assert_eq!(undo().await.1["regions"][4]["redo"], 2);
    assert!(custom_mask().await.iter().all(|&v| v == 0));
    assert_eq!(undo().await.0, StatusCode::CONFLICT, "nothing to undo");
    assert_eq!(redo().await.1["regions"][4]["edits"], 1, "the first stroke again");
    assert_eq!(custom_mask().await[100 * 1600 + 200], 255);
    // a new edit ends the redo
    let (_, p) = stroke(json!({"op": "stroke", "add": false, "radius": 5, "points": [[1500, 1500]]})).await;
    assert_eq!((&p["regions"][4]["edits"], &p["regions"][4]["redo"]), (&json!(2), &json!(0)));
    assert_eq!(redo().await.0, StatusCode::CONFLICT);
    assert_eq!(undo().await.0, StatusCode::OK);
    assert_eq!(undo().await.0, StatusCode::OK);

    // click-select in the lake: takes the lake, not the sky
    let (s, p) = stroke(json!({"op": "fill", "add": true, "point": [800, 1300], "tolerance": 0.1})).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    let m = custom_mask().await;
    assert_eq!((m[1300 * 1600 + 800], m[100 * 1600 + 800]), (255, 0));
    // click-grow in the lake, then taken out again with the same click; bad settings refused
    let (s, p) = stroke(json!({"op": "grow", "add": true, "point": [800, 1300]})).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    let m = custom_mask().await;
    assert_eq!((m[1300 * 1600 + 800], m[100 * 1600 + 800]), (255, 0), "the lake, not the sky");
    let grow_out = json!({"op": "grow", "add": false, "point": [800, 1300], "params": {"sensitivity": 0.8}});
    assert_eq!(stroke(grow_out).await.0, StatusCode::OK);
    // taken out, up to rounding: the grown area's feathered weight can land a hair under 1 (seen
    // once on Linux CI as 1/255 left)
    let left = custom_mask().await[1300 * 1600 + 800];
    assert!(left < 8, "the grown lake is taken out ({left}/255 left)");
    let bad = json!({"op": "grow", "add": true, "point": [800, 1300], "params": {"hue": 2.0}});
    assert_eq!(stroke(bad).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(undo().await.0, StatusCode::OK);
    assert_eq!(undo().await.0, StatusCode::OK);
    // gradient intersected: only the lower part of what was filled is kept
    let (s, _) = stroke(
        json!({"op": "gradient", "mode": "intersect", "shape": "linear", "from": [0, 1600], "to": [0, 1400]}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let m = custom_mask().await;
    assert!(m[1590 * 1600 + 800] > 250 && m[1300 * 1600 + 800] == 0);
    // a line band added on top, feathered above
    let (s, p) =
        stroke(json!({"op": "line", "points": [[0, 600], [1600, 600]], "above": 100, "below": 0})).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(p["regions"][4]["edits"], 3);
    let m = custom_mask().await;
    assert!(m[599 * 1600 + 800] > 250 && m[400 * 1600 + 800] == 0 && m[601 * 1600 + 800] == 0);
    assert_eq!(
        stroke(json!({"op": "line", "points": [], "above": 1, "below": 1})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        stroke(json!({"op": "gradient", "shape": "linear", "from": [5, 5], "to": [5, 5]})).await.0,
        StatusCode::BAD_REQUEST
    );
    for _ in 0..3 {
        assert_eq!(undo().await.0, StatusCode::OK);
    }
    assert_eq!(
        stroke(json!({"op": "stroke", "add": true, "radius": 40, "points": [[100, 100], [300, 100]]}))
            .await
            .0,
        StatusCode::OK
    );

    // combining regions: ground minus water, kept up to date when the water changes
    let wid = water["id"].as_str().unwrap().to_string();
    let post = |rid: &str, body: Value| {
        let (app, uri) = (app.clone(), format!("{base}/{rid}/edits"));
        async move { call_json(&app, "POST", &uri, Some(body)).await }
    };
    let mask_of = |rid: &str| {
        let (app, uri) = (app.clone(), format!("{base}/{rid}/mask.png"));
        async move { read(call(&app, "GET", &uri, Body::empty(), false).await.1) }
    };
    let lake = 1300 * 1600 + 800;
    assert_eq!(mask_of(&gid).await[lake], 255, "the lake is ground");
    let (s, p) = post(&gid, json!({"op": "region", "mode": "subtract", "region": wid})).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    let ground = p["regions"].as_array().unwrap().iter().find(|r| r["id"] == gid.as_str()).unwrap().clone();
    assert_eq!(ground["uses"], json!([wid]));
    assert_eq!(mask_of(&gid).await[lake], 0, "ground minus water");
    assert_eq!(
        post(&wid, json!({"op": "region", "region": gid})).await.0,
        StatusCode::BAD_REQUEST,
        "a cycle"
    );
    assert_eq!(post(&gid, json!({"op": "region", "region": gid})).await.0, StatusCode::BAD_REQUEST, "itself");
    assert_eq!(post(&gid, json!({"op": "region", "region": "nope"})).await.0, StatusCode::BAD_REQUEST);
    // take a patch of lake out of the water: the ground gets it back
    let (s, _) =
        post(&wid, json!({"op": "stroke", "add": false, "radius": 40, "points": [[800, 1300]]})).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(mask_of(&gid).await[lake], 255, "the ground follows the water");
    assert_eq!(
        call_json(app, "DELETE", &format!("{base}/{wid}"), None).await.0,
        StatusCode::CONFLICT,
        "the water is used by the ground"
    );
    let undo_of = |rid: &str| {
        let (app, uri) = (app.clone(), format!("{base}/{rid}/undo"));
        async move { call_json(&app, "POST", &uri, None).await }
    };
    assert_eq!(undo_of(&wid).await.0, StatusCode::OK);
    assert_eq!(mask_of(&gid).await[lake], 0, "and follows the undo");
    let (_, p) = undo_of(&gid).await;
    let ground = p["regions"].as_array().unwrap().iter().find(|r| r["id"] == gid.as_str()).unwrap().clone();
    assert_eq!(ground["uses"], json!([]));
    assert_eq!(mask_of(&gid).await[lake], 255);

    // every mask in one ZIP, named after the regions
    let (s, z) = call(app, "GET", &format!("/api/projects/{id}/regions.zip"), Body::empty(), false).await;
    assert_eq!(s, StatusCode::OK);
    let (_, p) = call_json(app, "GET", &format!("/api/projects/{id}"), None).await;
    let n = p["regions"].as_array().unwrap().len();
    let end = z.len() - 22;
    assert_eq!(&z[..4], b"PK\x03\x04");
    assert_eq!(u16::from_le_bytes([z[end + 10], z[end + 11]]) as usize, n);
    let first = format!("{}-mask.png", p["regions"][0]["name"].as_str().unwrap());
    assert_eq!(&z[30..30 + first.len()], first.as_bytes());

    // delete removes the entry, the files and the region's adjustment layers
    let layers = json!([
        {"id": "g", "region": gid, "params": {"exposure": 0.5}},
        {"id": "all", "params": {"exposure": 0.1}}
    ]);
    let adjust = format!("/api/projects/{id}/adjust");
    assert_eq!(call_json(app, "PUT", &adjust, Some(layers)).await.0, StatusCode::OK);
    let (s, p) = call_json(app, "DELETE", &format!("{base}/{gid}"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(p["regions"].as_array().unwrap().len(), 4);
    let ids: Vec<&str> = p["adjust"].as_array().unwrap().iter().map(|l| l["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["all"], "the region's layer went with it");
    assert_eq!(call_json(app, "PUT", &adjust, Some(json!([]))).await.0, StatusCode::OK);
    assert_eq!(
        call(app, "GET", &format!("{base}/{gid}/mask.png"), Body::empty(), false).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(call_json(app, "DELETE", &format!("{base}/{gid}"), None).await.0, StatusCode::NOT_FOUND);
}

fn ci_frames() -> Option<Vec<PathBuf>> {
    let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ci/frames");
    if !d.is_dir() {
        if std::env::var_os("ASTRO_REQUIRE_CI_DATA").is_some() {
            panic!("CI data missing: run scripts/fetch_ci_data.sh");
        }
        eprintln!("skipped: no testdata/ci (run scripts/fetch_ci_data.sh)");
        return None;
    }
    let mut v: Vec<PathBuf> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()).collect();
    v.sort();
    Some(v)
}

/// The desktop app's local folders: without a picker the server can't open them; with one, a
/// project reads its frames from a folder in place (listed, stacked), never writes or deletes
/// there, and goes back to uploads on request.
#[tokio::test(flavor = "multi_thread")]
async fn frames_read_in_place_from_a_local_folder() {
    // a server, as in Docker: no local folders
    let (_d, _state, app) = setup(u64::MAX);
    let (s, v) = call_json(&app, "GET", "/api/local", None).await;
    assert_eq!((s, v), (StatusCode::OK, json!({"folders": false})));
    let id = new_project(&app).await;
    let (s, _) =
        call_json(&app, "PUT", &format!("/api/projects/{id}/source"), Some(json!({"path": "/tmp"}))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(call_json(&app, "POST", "/api/local/pick", None).await.0, StatusCode::NOT_FOUND);

    // the desktop app: a picker (here: a folder of two stand-in frames and a stray file)
    let folder = tempfile::tempdir().unwrap();
    for (name, bytes) in [("A1.dng", &b"raw one"[..]), ("A2.dng", b"raw two"), ("notes.txt", b"x")] {
        std::fs::write(folder.path().join(name), bytes).unwrap();
    }
    let chosen = folder.path().to_path_buf();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = server::Config::new(dir.path().to_path_buf());
    cfg.janitor_every = Duration::from_secs(3600);
    cfg.pick_folder = Some(server::FolderPicker(std::sync::Arc::new(move || Some(chosen.clone()))));
    let state = server::start(cfg).unwrap();
    let app = server::app(state.clone());
    assert_eq!(call_json(&app, "GET", "/api/local", None).await.1, json!({"folders": true}));
    let (s, picked) = call_json(&app, "POST", "/api/local/pick", None).await;
    assert_eq!(s, StatusCode::OK);
    let path = picked["path"].as_str().unwrap().to_string();
    assert_eq!(path, folder.path().to_string_lossy());
    let id = new_project(&app).await;
    let src = format!("/api/projects/{id}/source");
    let (s, p) = call_json(&app, "PUT", &src, Some(json!({"path": path}))).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(p["source"], json!(path));
    let (_, frames) = call_json(&app, "GET", &format!("/api/projects/{id}/frames"), None).await;
    let names: Vec<&str> = frames.as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["A1.dng", "A2.dng"], "the folder's frames, not the stray file");
    // nothing is uploaded into it or deleted from it
    let up = call(
        &app,
        "PUT",
        &format!("/api/projects/{id}/frames/A3.dng?offset=0&complete=true"),
        Body::from("x"),
        false,
    )
    .await;
    assert_eq!(up.0, StatusCode::CONFLICT);
    assert_eq!(
        call(&app, "DELETE", &format!("/api/projects/{id}/frames/A1.dng"), Body::empty(), false).await.0,
        StatusCode::CONFLICT
    );
    assert!(folder.path().join("A1.dng").is_file() && !folder.path().join("A3.dng").exists());
    // a raws deadline (e.g. left from uploads) never deletes the folder's frames
    state
        .store
        .update(&id, |p| {
            p.raws_delete_after = Some(server::store::now() - 1.0);
            Ok(())
        })
        .unwrap();
    server::sweep(&state.store).unwrap();
    assert!(folder.path().join("A1.dng").is_file() && folder.path().join("A2.dng").is_file());
    // bad folders are refused; back to uploads
    for bad in ["relative/dir", "/no/such/folder"] {
        assert_eq!(call_json(&app, "PUT", &src, Some(json!({"path": bad}))).await.0, StatusCode::BAD_REQUEST);
    }
    let (s, p) = call_json(&app, "PUT", &src, Some(json!({"path": null}))).await;
    assert_eq!((s, p["source"].clone()), (StatusCode::OK, Value::Null));
    assert!(
        call_json(&app, "GET", &format!("/api/projects/{id}/frames"), None)
            .await
            .1
            .as_array()
            .unwrap()
            .is_empty()
    );

    // the CI batch stacked straight from its folder (skipped without the test data)
    let Some(ci) = ci_frames() else { return };
    let ci_dir = ci[0].parent().unwrap().to_string_lossy().into_owned();
    let id = new_project(&app).await;
    let (s, p) =
        call_json(&app, "PUT", &format!("/api/projects/{id}/source"), Some(json!({"path": ci_dir}))).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(
        call_json(&app, "POST", &format!("/api/projects/{id}/stack"), None).await.0,
        StatusCode::ACCEPTED
    );
    let p = wait_for_job(&app, &id, Duration::from_secs(600)).await;
    assert_eq!(p["job"]["state"], "done", "{p}");
    assert!(p["raws_delete_after"].is_null(), "a folder's frames are never scheduled for deletion");
    assert_eq!(std::fs::read_dir(&ci_dir).unwrap().count(), ci.len(), "the folder as it was");
}

#[tokio::test(flavor = "multi_thread")]
async fn janitor_deletes_raws_after_retention() {
    let (_d, state, app) = setup(u64::MAX);
    let id = new_project(&app).await;
    std::fs::write(state.store.frames_dir(&id).unwrap().join("A1.dng"), b"raw").unwrap();
    state
        .store
        .update(&id, |p| {
            p.raws_delete_after = Some(server::store::now() + 3600.0);
            Ok(())
        })
        .unwrap();
    assert_eq!(server::sweep(&state.store).unwrap(), 0, "not due yet");
    state
        .store
        .update(&id, |p| {
            p.raws_delete_after = Some(server::store::now() - 1.0);
            Ok(())
        })
        .unwrap();
    assert_eq!(server::sweep(&state.store).unwrap(), 1);
    assert!(state.store.frames(&id).unwrap().is_empty());
    let p = state.store.get(&id).unwrap();
    assert!(p.raws_deleted_at.is_some());
    // a new stack needs the raws again
    let (s, body) = call_json(&app, "POST", &format!("/api/projects/{id}/stack"), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
}

async fn new_project(app: &Router) -> String {
    let (s, p) = call_json(app, "POST", "/api/projects", Some(json!({"name": "Test batch"}))).await;
    assert_eq!(s, StatusCode::CREATED);
    p["id"].as_str().unwrap().to_string()
}

fn setup(max_upload: u64) -> (tempfile::TempDir, server::AppState, Router) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = server::Config::new(dir.path().to_path_buf());
    cfg.max_upload_bytes = max_upload;
    // the tests sweep by hand; the background janitor stays out of their way
    cfg.janitor_every = Duration::from_secs(3600);
    let state = server::start(cfg).unwrap();
    let app = server::app(state.clone());
    (dir, state, app)
}

#[tokio::test(flavor = "multi_thread")]
async fn stacks_the_ci_batch_through_the_api() {
    let Some(frames) = ci_frames() else { return };
    let (_d, state, app) = setup(u64::MAX);
    let id = new_project(&app).await;
    // upload each frame in 3 chunks
    for f in &frames {
        let name = f.file_name().unwrap().to_string_lossy().into_owned();
        let bytes = std::fs::read(f).unwrap();
        let step = bytes.len().div_ceil(3);
        for (k, chunk) in bytes.chunks(step).enumerate() {
            let last = (k + 1) * step >= bytes.len();
            let uri = format!("/api/projects/{id}/frames/{name}?offset={}&complete={last}", k * step);
            let (s, b) = call(&app, "PUT", &uri, Body::from(chunk.to_vec()), false).await;
            assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
        }
    }
    // the frames checked against each other: every frame gets a result (a steady batch: none
    // flagged); a second run reuses what the first worked out
    for _ in 0..2 {
        let (s, _) = call_json(&app, "POST", &format!("/api/projects/{id}/frames/check"), None).await;
        assert_eq!(s, StatusCode::ACCEPTED);
        let t = std::time::Instant::now();
        let p = loop {
            let p = call_json(&app, "GET", &format!("/api/projects/{id}"), None).await.1;
            if p["checks"]["running"] == false
                && p["checks"]["frames"].as_object().is_some_and(|f| !f.is_empty())
            {
                break p;
            }
            assert!(t.elapsed() < Duration::from_secs(120), "{}", p["checks"]);
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert_eq!(p["checks"]["error"], Value::Null);
        let checked = p["checks"]["frames"].as_object().unwrap();
        assert_eq!(checked.len(), frames.len(), "{checked:?}");
        for (n, c) in checked {
            assert!(c["key"].as_str().is_some_and(|k| !k.is_empty()), "{n}");
            assert!((c["stars"].as_f64().unwrap() - 1.0).abs() < 0.3, "{n}: {c}");
        }
    }

    let mut events = state.jobs.channel(&id).subscribe();
    let (s, _) = call_json(&app, "POST", &format!("/api/projects/{id}/stack"), None).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let (s, _) = call_json(&app, "POST", &format!("/api/projects/{id}/stack"), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "one stack at a time per project");
    assert_eq!(
        call_json(&app, "POST", &format!("/api/projects/{id}/frames/check"), None).await.0,
        StatusCode::CONFLICT,
        "no checks while a stack runs"
    );
    let p = wait_for_job(&app, &id, Duration::from_secs(300)).await;
    assert_eq!(p["job"]["state"], "done", "{p}");
    assert_eq!(p["job"]["progress"], 1.0);
    assert!(p["raws_delete_after"].as_f64().unwrap() > server::store::now() + 7000.0, "raws kept ~2 hours");

    // events: progress through the stages, log lines, and the final status
    let mut stages = Vec::new();
    let mut logs = 0;
    let mut last_status = None;
    while let Ok(e) = events.try_recv() {
        match e {
            Event::Progress { stage, .. } => stages.push(stage),
            Event::Log { .. } => logs += 1,
            Event::Status { state, .. } => last_status = Some(state),
        }
    }
    assert_eq!(last_status, Some(JobState::Done));
    for s in [
        "Loading frames",
        "Aligning the ground",
        "Aligning the stars",
        "Combining frames",
        "Saving",
        "Building the viewer tiles",
    ] {
        assert!(stages.iter().any(|x| x == s), "stage {s} in {stages:?}");
    }
    assert!(logs > 20, "{logs} log lines");

    // outputs: listed, downloadable, and the same images the CLI writes
    let (_, outs) = call_json(&app, "GET", &format!("/api/projects/{id}/outputs"), None).await;
    let names: Vec<&str> = outs.as_array().unwrap().iter().map(|o| o["name"].as_str().unwrap()).collect();
    for n in [
        "stack.tif",
        "stack-preview.jpg",
        "stack-sky.tif",
        "stack-ground.tif",
        "stack-mask.png",
        "stack-skycount.png",
    ] {
        assert!(names.contains(&n), "{n} in {names:?}");
    }
    let (s, jpg) =
        call(&app, "GET", &format!("/api/projects/{id}/outputs/stack-preview.jpg"), Body::empty(), false)
            .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(&jpg[..2], &[0xFF, 0xD8], "a JPEG");
    assert_eq!(
        call(&app, "GET", &format!("/api/projects/{id}/outputs/..%2Fproject.json"), Body::empty(), false)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    // tiles: every layer has a pyramid, and tiles are served with the right type and caching
    for layer in ["result", "sky", "ground", "matte", "skycount"] {
        let (s, info) =
            call_json(&app, "GET", &format!("/api/projects/{id}/tiles/{layer}/info.json"), None).await;
        assert_eq!(s, StatusCode::OK, "{layer}");
        assert_eq!(info["width"], 1600);
        assert_eq!(info["levels"].as_array().unwrap().len(), 3, "1600 -> 800 -> 400 px");
        let ext = info["format"].as_str().unwrap();
        let uri = format!("/api/projects/{id}/tiles/{layer}/0/3_3.{ext}?v=1");
        let resp = app.clone().oneshot(Request::get(&uri).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        assert!(resp.headers()["cache-control"].to_str().unwrap().contains("immutable"));
    }
    for bad in [
        "tiles/nope/info.json",
        "tiles/result/0/4_0.jpg",
        "tiles/result/0/..%2F..%2Fproject.json",
        "tiles/result/0/1_x.jpg",
    ] {
        let (s, _) = call(&app, "GET", &format!("/api/projects/{id}/{bad}"), Body::empty(), false).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{bad}");
    }
    check_regions(&app, &id).await;
    check_adjust(&app, &id).await;

    // a new stack rebuilds the detected regions (new version) and keeps the drawn one
    let before = call_json(&app, "GET", &format!("/api/projects/{id}"), None).await.1["regions"].clone();
    assert_eq!(
        call(&app, "POST", &format!("/api/projects/{id}/stack"), Body::empty(), false).await.0,
        StatusCode::ACCEPTED
    );
    let p = wait_for_job(&app, &id, Duration::from_secs(600)).await;
    assert_eq!(p["job"]["state"], "done", "{p}");
    let after = p["regions"].as_array().unwrap();
    assert_eq!(after.len(), before.as_array().unwrap().len(), "{after:?}");
    for (a, b) in after.iter().zip(before.as_array().unwrap()) {
        assert_eq!(a["id"], b["id"]);
        assert!(a["version"].as_f64() > b["version"].as_f64(), "{} rebuilt", a["name"]);
        assert_eq!(a["edits"], b["edits"], "strokes kept");
    }
    let custom = after.iter().find(|r| r["kind"] == "custom").unwrap();
    let uri = format!("/api/projects/{id}/regions/{}/mask.png", custom["id"].as_str().unwrap());
    let png = call(&app, "GET", &uri, Body::empty(), false).await.1;
    let mut r = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
    let mut buf = vec![0u8; r.output_buffer_size().unwrap()];
    r.next_frame(&mut buf).unwrap();
    assert_eq!(buf[100 * 1600 + 200], 255, "the stroke is applied again on the new stack");
    let log = std::fs::read_to_string(state.store.stack_dir(&id).unwrap().join("log.jsonl")).unwrap();
    assert!(log.lines().count() > 20);
    assert!(
        state.store.cache_dir(&id).unwrap().read_dir().unwrap().next().is_none(),
        "scratch files cleaned up"
    );
    check_cancel(&app, &state, &id).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_resume_and_respect_limits() {
    let (_d, _s, app) = setup(1000);
    let id = new_project(&app).await;
    let (s, e) = call_json(
        &app,
        "POST",
        &format!("/api/projects/{id}/regions"),
        Some(json!({"name": "Sky", "kind": "sky", "from": "detect"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "regions need a finished stack: {e}");
    let up = |name: &str, q: &str, bytes: Vec<u8>| {
        let uri = format!("/api/projects/{id}/frames/{name}?{q}");
        let app = app.clone();
        async move { call(&app, "PUT", &uri, Body::from(bytes), false).await.0 }
    };
    // a traversal attempt arrives percent-encoded (a literal "../" never routes here)
    assert_eq!(up("..%2Fevil.dng", "offset=0", vec![1]).await, StatusCode::BAD_REQUEST);
    assert_eq!(up("notes.txt", "offset=0", vec![1]).await, StatusCode::BAD_REQUEST);
    // two chunks, then the listing shows a partial upload; a wrong offset is refused
    assert_eq!(up("A1.dng", "offset=0", vec![1; 300]).await, StatusCode::OK);
    let (_, frames) = call_json(&app, "GET", &format!("/api/projects/{id}/frames"), None).await;
    assert_eq!(frames[0]["size"], 300);
    assert_eq!(frames[0]["complete"], false);
    assert_eq!(up("A1.dng", "offset=100", vec![1; 10]).await, StatusCode::CONFLICT);
    assert_eq!(up("A1.dng", "offset=300&complete=true", vec![2; 300]).await, StatusCode::OK);
    let (_, frames) = call_json(&app, "GET", &format!("/api/projects/{id}/frames"), None).await;
    assert_eq!(frames[0]["name"], "A1.dng");
    assert_eq!(frames[0]["size"], 600);
    assert_eq!(frames[0]["complete"], true);
    assert_eq!(frames[0]["meta"]["iso"], Value::Null, "not a real DNG: no metadata, no error");
    // the project limit (1000 bytes here) counts what is already uploaded
    assert_eq!(up("A2.dng", "offset=0&complete=true", vec![3; 500]).await, StatusCode::PAYLOAD_TOO_LARGE);
    let (_, frames) = call_json(&app, "GET", &format!("/api/projects/{id}/frames"), None).await;
    assert_eq!(frames.as_array().unwrap().len(), 1, "the refused upload left nothing behind");
    // settings round-trip; deleting a frame and the project
    let (s, p) = call_json(
        &app,
        "PUT",
        &format!("/api/projects/{id}/settings"),
        Some(json!({"kappa": 2.5, "excluded": ["A1.dng"]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(p["settings"]["kappa"], 2.5);
    assert_eq!(p["settings"]["edge"], 6, "unset settings keep their defaults");
    assert_eq!(
        call(&app, "DELETE", &format!("/api/projects/{id}/frames/A1.dng"), Body::empty(), false).await.0,
        StatusCode::NO_CONTENT
    );
    // stacking with no frames fails cleanly
    let (s, _) = call_json(&app, "POST", &format!("/api/projects/{id}/stack"), None).await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let p = wait_for_job(&app, &id, Duration::from_secs(20)).await;
    assert_eq!(p["job"]["state"], "failed");
    assert!(p["job"]["error"].as_str().unwrap().contains("at least 2 frames"), "{p}");
    assert_eq!(
        call(&app, "DELETE", &format!("/api/projects/{id}"), Body::empty(), false).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(call_json(&app, "GET", &format!("/api/projects/{id}"), None).await.0, StatusCode::NOT_FOUND);
}

async fn wait_for_job(app: &Router, id: &str, limit: Duration) -> Value {
    let t = std::time::Instant::now();
    loop {
        let (_, p) = call_json(app, "GET", &format!("/api/projects/{id}"), None).await;
        let state = p["job"]["state"].as_str().unwrap_or("");
        if !matches!(state, "queued" | "running") {
            return p;
        }
        assert!(t.elapsed() < limit, "job still {state} after {limit:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
