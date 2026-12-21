//! The dashboard's files, built into the program. Pages link the stylesheet and
//! scripts with a version stamp (a hash of their contents), so after an update
//! browsers fetch the new files at once, even through a cache that ignores our
//! headers; the pages themselves are never cached.

use super::Shared;
use axum::{Router, extract::State, http::header, response::IntoResponse, routing::get};
use std::sync::OnceLock;

pub const CSS: &[u8] = include_bytes!("../../web/farm.css");
pub const FARM_JS: &[u8] = include_bytes!("../../web/farm.js");
const DASH_JS: &[u8] = include_bytes!("../../web/dashboard.js");

/// A short hash of every file a page links to.
pub fn stamp() -> &'static str {
    static S: OnceLock<String> = OnceLock::new();
    S.get_or_init(|| {
        let mut all = Vec::new();
        for f in [CSS, FARM_JS, DASH_JS, include_bytes!("../../web/client.html").as_slice()] {
            all.extend_from_slice(f);
        }
        crate::proto::sha256_hex(&all)[..12].to_string()
    })
}

/// A page with its version stamps filled in, never cached.
pub fn page(html: &'static str) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache, no-store, must-revalidate")], html.replace("{{v}}", stamp()))
}

/// A file whose address carries the version stamp: safe to keep for a year.
pub fn versioned(kind: &'static str, body: &'static [u8]) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "public, max-age=31536000, immutable")], body)
}

/// The install scripts, with this farm's address filled in (never cached).
fn script(app: &super::App, body: &str) -> axum::response::Response {
    let text = body.replace("{{server}}", app.cfg.public_url.trim_end_matches('/'));
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], text).into_response()
}

fn asset(kind: &'static str, body: &'static [u8]) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "no-cache")], body)
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/", get(|| async { page(include_str!("../../web/dashboard.html")) }))
        .route("/dashboard.js", get(|| async { versioned("text/javascript; charset=utf-8", DASH_JS) }))
        .route("/farm.js", get(|| async { versioned("text/javascript; charset=utf-8", FARM_JS) }))
        .route("/farm.css", get(|| async { versioned("text/css; charset=utf-8", CSS) }))
        .route("/logo.png", get(|| async { asset("image/png", include_bytes!("../../web/logo.png")) }))
        .route("/favicon.png", get(|| async { asset("image/png", include_bytes!("../../web/favicon.png")) }))
        .route("/fonts/montserrat.woff2", get(|| async { versioned("font/woff2", include_bytes!("../../web/fonts/montserrat-latin.woff2")) }))
        .route("/manifest.webmanifest", get(|| async { asset("application/manifest+json", include_bytes!("../../web/manifest.webmanifest")) }))
        .route("/sw.js", get(|| async { asset("text/javascript; charset=utf-8", include_bytes!("../../web/sw.js")) }))
        .route("/install.sh", get(|State(app): State<Shared>| async move { script(&app, include_str!("../../web/install.sh")) }))
        .route("/install.ps1", get(|State(app): State<Shared>| async move { script(&app, include_str!("../../web/install.ps1")) }))
        .route("/icon-192.png", get(|| async { asset("image/png", include_bytes!("../../web/icon-192.png")) }))
        .route("/icon-512.png", get(|| async { asset("image/png", include_bytes!("../../web/icon-512.png")) }))
        .route("/apple-touch-icon.png", get(|| async { asset("image/png", include_bytes!("../../web/apple-touch-icon.png")) }))
}
