//! The pages the mock serves itself: the station's own status page (`/`, the same file
//! `aired-station` builds in), the page of pretend troubles (`/mock`), and the app's files
//! (`/app/`, from `--app-dir`).

use crate::http::Reply;
use std::path::{Component, Path, PathBuf};

/// `aired-station`'s status page, built in as it is (read, not changed): it works against the
/// mock as against a real station.
pub const STATION_PAGE: &str = include_str!("../../aired-station/web/index.html");

const MOCK_PAGE: &str = include_str!("mock.html");

/// The `/mock` page. It holds no key: the key comes in the address after `#`, as the mock's
/// first line prints it, and the page reads it from there.
pub const MOCK_PAGE_HTML: &str = MOCK_PAGE;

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

/// The largest file of the app the mock sends (a Flutter build's biggest is a few MB).
pub const APP_FILE_MAX: u64 = 64 * 1024 * 1024;

/// Names Windows keeps for its devices: a file of that name (with any extension) is the
/// device, whatever folder it is in.
const DEVICE_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4",
    "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Whether `part` (one `/`-part of an address under `/app/`) may name a file of the app:
/// letters, digits, `-`, `_`, `.`, `~` only; not hidden (a leading `.`, which also takes `.`
/// and `..`); not ending in `.` (Windows drops it, so `index.html.` would be `index.html`);
/// not a Windows device name, with or without an extension, in any case.
fn plain_part(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or_default().to_ascii_lowercase();
    !part.is_empty()
        && !part.starts_with('.')
        && !part.ends_with('.')
        && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
        && !DEVICE_NAMES.contains(&stem.as_str())
}

fn not_found() -> Reply {
    Reply::Html {
        status: 404,
        body: "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>No such file</title></head><body><p>The app has no file at this address.</p></body></html>\n".to_owned(),
        csp: crate::http::APP_CSP,
    }
}

/// The file `rel` under `dir`, opened, if it is one and really is in the folder: its handle,
/// length and resolved path. The name is resolved first (`canonicalize`) and must lie in the
/// resolved folder (a link out of it is not followed), and every part of the resolved name
/// below the folder must pass [`plain_part`] too (so a Windows short name such as `ENV~1`
/// that resolves to `.env`, or a link named plainly to a hidden file, is refused). Then the
/// file is opened once and its kind and length are taken from that handle, not from the name.
fn real_file(dir: &Path, rel: &str) -> Option<(std::fs::File, u64, PathBuf)> {
    let root = dir.canonicalize().ok()?;
    let p = root.join(rel).canonicalize().ok()?;
    let below = p.strip_prefix(&root).ok()?;
    let plain = below.components().all(|c| match c {
        Component::Normal(part) => part.to_str().is_some_and(plain_part),
        _ => false,
    });
    if !plain {
        return None;
    }
    let file = std::fs::File::open(&p).ok()?;
    let m = file.metadata().ok()?;
    m.is_file().then(|| (file, m.len(), p))
}

/// `GET /app/<rel>`: the file at `rel` under `dir`. An address whose last part has no
/// extension is one of the app's own screens: the folder's `index.html` (the app finds the
/// screen from the address). Refused with a 404: a part that is not plain ([`plain_part`]),
/// a file that is not there or not in the folder. Over [`APP_FILE_MAX`]: 413. `rel` is not
/// decoded. Without a folder: a page saying the app is not included.
pub fn app_file(dir: Option<&Path>, rel: &str) -> Reply {
    let Some(dir) = dir else {
        return Reply::Html { status: 404, body: NO_APP.to_owned(), csp: crate::http::APP_CSP };
    };
    let parts: Vec<&str> = rel.split('/').collect();
    let last = parts.last().copied().unwrap_or_default();
    let screen = !last.contains('.');
    let wanted = if rel.is_empty() || (screen && !last.starts_with('.')) {
        // `/app/` itself, or a screen: the file if there is one of that name, else the page.
        if !rel.is_empty() && parts.iter().all(|p| plain_part(p)) { real_file(dir, rel).or_else(|| real_file(dir, "index.html")) } else { real_file(dir, "index.html") }
    } else if parts.iter().all(|p| plain_part(p)) {
        real_file(dir, rel)
    } else {
        None
    };
    let Some((file, len, path)) = wanted else { return not_found() };
    if len > APP_FILE_MAX {
        return Reply::Html {
            status: 413,
            body: format!("<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>File too large</title></head><body><p>This file of the app is over {} MB, too large for the mock to send.</p></body></html>\n", APP_FILE_MAX / (1024 * 1024)),
            csp: crate::http::APP_CSP,
        };
    }
    Reply::File { file, len, content_type: content_type(&path) }
}
