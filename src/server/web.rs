//! The dashboard's files, built into the program.

use super::Shared;
use axum::{Router, http::header, response::{Html, IntoResponse}, routing::get};

fn asset(kind: &'static str, body: &'static [u8]) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "no-cache")], body)
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/", get(|| async { Html(include_str!("../../web/dashboard.html")) }))
        .route("/dashboard.js", get(|| async { asset("text/javascript; charset=utf-8", include_bytes!("../../web/dashboard.js")) }))
        .route("/farm.js", get(|| async { asset("text/javascript; charset=utf-8", include_bytes!("../../web/farm.js")) }))
        .route("/farm.css", get(|| async { asset("text/css; charset=utf-8", include_bytes!("../../web/farm.css")) }))
        .route("/logo.png", get(|| async { asset("image/png", include_bytes!("../../web/logo.png")) }))
        .route("/favicon.png", get(|| async { asset("image/png", include_bytes!("../../web/favicon.png")) }))
        .route("/fonts/montserrat.woff2", get(|| async { asset("font/woff2", include_bytes!("../../web/fonts/montserrat-latin.woff2")) }))
        .route("/manifest.webmanifest", get(|| async { asset("application/manifest+json", include_bytes!("../../web/manifest.webmanifest")) }))
        .route("/sw.js", get(|| async { asset("text/javascript; charset=utf-8", include_bytes!("../../web/sw.js")) }))
        .route("/icon-192.png", get(|| async { asset("image/png", include_bytes!("../../web/icon-192.png")) }))
        .route("/icon-512.png", get(|| async { asset("image/png", include_bytes!("../../web/icon-512.png")) }))
        .route("/apple-touch-icon.png", get(|| async { asset("image/png", include_bytes!("../../web/apple-touch-icon.png")) }))
}
