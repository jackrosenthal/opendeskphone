//! The frontend, embedded zstd-compressed by the build script.

pub struct Asset {
    pub path: &'static str,
    pub mime: &'static str,
    pub etag: &'static str,
    /// Content-hashed: cached forever.
    pub immutable: bool,
    pub zstd: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

/// The asset at `path`; a path whose last segment has no extension is a
/// client-side route, which gets the application shell.
pub fn find(path: &str) -> Option<&'static Asset> {
    let path = if path == "/" || !path.rsplit('/').next().unwrap_or("").contains('.') {
        "/index.html"
    } else {
        path
    };
    ASSETS.iter().find(|a| a.path == path)
}

/// What a browser without zstd gets in place of the application.
pub const NO_ZSTD: &[u8] = b"<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<title>Unsupported browser</title></head><body style=\"font-family:sans-serif;margin:3rem\">\
<h1>Here's a nickel, kid.  Go buy a real browser.</h1>\
<p>This page needs a browser that reads zstd: Chrome or Edge 123, Firefox 126, Safari 26, \
or newer.</p></body></html>\n";
