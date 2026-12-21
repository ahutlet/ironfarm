//! The dashboard's pages, built into the program. (Version 0.1 in progress:
//! the pages from design/mockups are being wired to the admin API.)

use super::Shared;
use axum::{Router, response::Html, routing::get};

pub fn routes() -> Router<Shared> {
    Router::new().route("/", get(|| async {
        Html(concat!("<!doctype html><meta charset=utf-8><title>IronFarm</title>",
            "<body style=\"font:16px system-ui;background:#121519;color:#e6eaef;padding:3rem\">",
            "<h1>IronFarm ", env!("CARGO_PKG_VERSION"), "</h1><p>The server is running. The dashboard is being built.</p>"))
    }))
}
