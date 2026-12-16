//! Static Web PWA asset serving, SPA `index.html` fallback, strict path-traversal defense,
//! and Content-Security-Policy / security headers (`78.2`).

use crate::state::AppState;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::path::{Component, Path, PathBuf};

const CSP_HEADER: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; font-src 'self' data:; object-src 'none'; base-uri 'self'; frame-ancestors 'none'";

include!(concat!(env!("OUT_DIR"), "/embedded_web_assets.rs"));

/// True when `clients/app/dist-web` assets were compiled into this binary.
pub fn has_embedded_web_assets() -> bool {
    !EMBEDDED_WEB_ASSETS.is_empty()
}

fn find_embedded_asset(rel_slash: &str) -> Option<&'static [u8]> {
    EMBEDDED_WEB_ASSETS
        .iter()
        .find(|(path, _)| *path == rel_slash)
        .map(|(_, bytes)| *bytes)
}

/// Resolve the active Web PWA dist directory (`ESTADO_WEB_DIR` env override -> `config.web_dist_dir`).
pub fn resolve_web_root(state: &AppState) -> Option<PathBuf> {
    if let Ok(env_dir) = std::env::var("ESTADO_WEB_DIR") {
        let p = PathBuf::from(env_dir);
        if p.is_dir() {
            return Some(p);
        }
    }
    state
        .config
        .web_dist_dir
        .clone()
        .filter(|p| p.is_dir())
}

fn content_type_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn cache_control_for(rel_path: &str) -> &'static str {
    if rel_path == "index.html" || rel_path == "sw.js" || rel_path == "manifest.webmanifest" {
        "no-cache, must-revalidate"
    } else if rel_path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=300"
    }
}

fn sanitize_relative_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim_start_matches('/');
    if trimmed.is_empty() {
        return Some(PathBuf::from("index.html"));
    }
    if trimmed.contains('\\') || trimmed.contains('\0') {
        return None;
    }
    let mut out = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => out.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if out.as_os_str().is_empty() {
        Some(PathBuf::from("index.html"))
    } else {
        Some(out)
    }
}

fn build_file_response(bytes: Vec<u8>, path: &Path, rel_str: &str) -> Response {
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type_for(path))
        .header(header::CACHE_CONTROL, cache_control_for(rel_str))
        .header(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP_HEADER),
        )
        .header(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        )
        .header(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"))
        .header(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        );

    if rel_str == "sw.js" {
        resp = resp.header("Service-Worker-Allowed", "/");
    }

    resp.body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Axum fallback handler serving static PWA files and SPA `index.html` routes.
pub async fn serve_web_fallback(State(state): State<AppState>, req: Request<Body>) -> Response {
    let raw_path = req.uri().path();
    // Never serve SPA HTML for unknown `/v1/*` API routes.
    if raw_path.starts_with("/v1/") || raw_path == "/v1" {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "error": { "code": "not_found", "message": format!("route not found: {raw_path}") }
            })),
        )
            .into_response();
    }

    if *req.method() != Method::GET && *req.method() != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }

    if state.config.disable_web {
        return (
            StatusCode::NOT_FOUND,
            "Estado Web UI is disabled (--no-web)",
        )
            .into_response();
    }

    let Some(rel) = sanitize_relative_path(raw_path) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let rel_str = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    let has_file_ext = rel
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.contains('.'));

    if let Some(root) = resolve_web_root(&state) {
        let Ok(canon_root) = std::fs::canonicalize(&root) else {
            return StatusCode::NOT_FOUND.into_response();
        };

        let candidate = canon_root.join(&rel);
        if let Ok(canon_cand) = std::fs::canonicalize(&candidate)
            && canon_cand.starts_with(&canon_root)
            && canon_cand.is_file()
            && let Ok(bytes) = std::fs::read(&canon_cand)
        {
            return build_file_response(bytes, &canon_cand, &rel_str);
        }

        // SPA client-side route fallback (only when path does not look like a missing static asset file)
        if !has_file_ext {
            let index = canon_root.join("index.html");
            if let Ok(canon_index) = std::fs::canonicalize(&index)
                && canon_index.starts_with(&canon_root)
                && let Ok(bytes) = std::fs::read(&canon_index)
            {
                return build_file_response(bytes, &canon_index, "index.html");
            }
        }

        return StatusCode::NOT_FOUND.into_response();
    }

    if !EMBEDDED_WEB_ASSETS.is_empty() {
        if let Some(bytes) = find_embedded_asset(&rel_str) {
            return build_file_response(bytes.to_vec(), Path::new(&rel_str), &rel_str);
        }
        if !has_file_ext
            && let Some(bytes) = find_embedded_asset("index.html")
        {
            return build_file_response(bytes.to_vec(), Path::new("index.html"), "index.html");
        }
        return StatusCode::NOT_FOUND.into_response();
    }

    (
        StatusCode::NOT_FOUND,
        "Estado Web PWA assets are not configured (set ESTADO_WEB_DIR, pass --web-dir, or build clients/app)",
    )
        .into_response()
}
