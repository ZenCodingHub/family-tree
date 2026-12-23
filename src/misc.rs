//! Static asset serving and operational endpoints.

use axum::{
    extract::Path,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

pub async fn serve_static(Path(file): Path<String>) -> Response {
    // Only serve known asset types from the static dir; no traversal.
    // Filenames carry a content hash (emitted by build.rs, e.g. style.ab12cd.css)
    // so unchanged files keep stable URLs and changed ones get new ones.
    let (body, mime): (&'static [u8], &'static str) = match file.as_str() {
        f if f == env!("ASSET_STYLE_CSS") => (
            include_bytes!("../static/style.css"),
            "text/css; charset=utf-8",
        ),
        f if f == env!("ASSET_APP_JS") => (
            include_bytes!("../static/app.js"),
            "application/javascript; charset=utf-8",
        ),
        f if f == env!("ASSET_TREE_JS") => (
            include_bytes!("../static/tree.js"),
            "application/javascript; charset=utf-8",
        ),
        f if f == env!("ASSET_FAVICON_ICO") => {
            (include_bytes!("../static/favicon.ico"), "image/x-icon")
        }
        _ => return (StatusCode::NOT_FOUND, "not found").into_response(),
    };
    (
        [(header::CONTENT_TYPE, mime)],
        // Content-hashed: safe to cache aggressively and mark immutable.
        [(header::CACHE_CONTROL, "public, max-age=31536000, immutable")],
        body,
    )
        .into_response()
}

/// Liveness probe: no auth required, so container/VM health checks can hit it.
pub async fn health() -> Response {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "pong",
    )
        .into_response()
}

/// Crawler policy: disallow everything by default. Set `ALLOW_SEARCH_ENGINES`
/// to `1`/`true` in the environment to allow indexing of public pages.
pub async fn robots_txt() -> Response {
    let body = if crate::config::get().allow_search_engines {
        "User-agent: *\nAllow: /\nDisallow: /admin\n".to_string()
    } else {
        "User-agent: *\nDisallow: /\n".to_string()
    };
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}
