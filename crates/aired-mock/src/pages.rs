//! The pages the mock serves itself: the station's own status page (`/`, the same file
//! `aired-station` builds in), the page of pretend troubles (`/mock`), and the app's files
//! (`/app/`, from `--app-dir`).

use crate::http::Reply;
use std::path::{Component, Path};

/// `aired-station`'s status page, built in as it is (read, not changed): it works against the
/// mock as against a real station.
pub const STATION_PAGE: &str = include_str!("../../aired-station/web/index.html");

const MOCK_PAGE: &str = include_str!("mock.html");

/// The `/mock` page, with the link that opens the app with this mock's key.
pub fn mock_page(token: &str) -> String {
    MOCK_PAGE.replace("{{KEY}}", token)
}

const NO_APP: &str = "<!DOCTYPE html>
<html lang=\"en\"><head><meta charset=\"utf-8\"><title>The app is not included</title>
<style>body{font:20px/1.5 system-ui,sans-serif;margin:2em auto;max-width:40em;padding:0 1em}</style></head>
<body><h1>The app is not included</h1>
<p>This copy of the Aired mock was started without the app's files, so there is no app to show here.</p>
<p>The pretend station is running. To see it, open <a href=\"/mock\">the pretend station's page</a>.</p>
<p>To include the app, start the mock again with <code>--app-dir</code> and the folder of the app's browser build.</p>
</body></html>
";

/// The content type of a file of the app's browser build, by its extension.
fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("wasm") => "application/wasm",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("webp") => "image/webp",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// `GET /app/<rel>`: the file at `rel` under `dir`, or the folder's `index.html` for anything
/// that is not a file (the app finds its own screen from the address). Nothing outside the
/// folder: `rel` is not decoded, and a part that is `..`, `.`, empty or not plain is refused by
/// serving `index.html` instead. Without a folder: a page saying the app is not included.
pub fn app_file(dir: Option<&Path>, rel: &str) -> Reply {
    let Some(dir) = dir else {
        return Reply::Html { status: 404, body: NO_APP.to_owned(), csp: crate::http::PAGE_CSP };
    };
    let plain = !rel.is_empty()
        && rel.split('/').all(|part| {
            !part.is_empty() && part != "." && part != ".." && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
        });
    let file = if plain {
        let p = dir.join(rel);
        let inside = Path::new(rel).components().all(|c| matches!(c, Component::Normal(_)));
        if inside && p.is_file() { Some(p) } else { None }
    } else {
        None
    };
    let path = file.unwrap_or_else(|| dir.join("index.html"));
    match std::fs::read(&path) {
        Ok(bytes) => Reply::File { bytes, content_type: content_type(&path) },
        Err(_) => Reply::Html { status: 404, body: NO_APP.to_owned(), csp: crate::http::PAGE_CSP },
    }
}
