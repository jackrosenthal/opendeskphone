//! Generates the message types of `proto/opendeskphone/v1/*.proto`, and the
//! settings file's types they use, with buffa, but for `logs.proto`, whose
//! types opendeskphone-logs has.  The JSON and view impls are gated on the
//! crate's features.  With the `server` feature, the build script also embeds
//! the frontend.

use std::env;
use std::fs;
use std::path::PathBuf;

use buffa::Message as _;
use buffa_codegen::generated::descriptor::FileDescriptorSet;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let root = manifest.join("../../proto");
    #[cfg(feature = "server")]
    assets::embed(&manifest.join("../.."), &out);
    let dir = root.join("opendeskphone/v1");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".proto") && n != "logs.proto")
        .map(|n| format!("opendeskphone/v1/{n}"))
        .collect();
    names.sort();
    let settings = "opendeskphone/settings/v1/settings.proto".to_owned();
    println!("cargo:rerun-if-changed={}", root.join(&settings).display());
    names.push(settings);

    let mut compiler = protox::Compiler::new([&root]).expect("proto include path");
    for name in &names {
        compiler
            .open_file(name)
            .unwrap_or_else(|e| panic!("compiling {name}: {e}"));
    }
    let bytes = prost::Message::encode_to_vec(&compiler.file_descriptor_set());
    let fds = FileDescriptorSet::decode_from_slice(&bytes).expect("decoding descriptor set");

    let mut config = buffa_codegen::CodeGenConfig::default();
    config.generate_views = true;
    config.generate_json = true;
    config.gate_impls_on_crate_features = true;
    // No unknown-field storage: a server never re-emits a message it
    // received, and plain struct literals then stay complete.
    config.preserve_unknown_fields = false;
    config.file_per_package = true;
    let files = buffa_codegen::generate(&fds.file, &names, &config).expect("buffa-codegen");
    for f in files {
        fs::write(out.join(&f.name), f.content).expect("writing generated code");
    }
}

#[cfg(feature = "server")]
mod assets {
    use std::env;
    use std::fmt::Write as _;
    use std::fs;
    use std::path::{Path, PathBuf};

    /// Embeds the built frontend, zstd-compressed: the directory
    /// `ODP_COMPACT_WEB_DIST` names (default `web/dist-compact`, which
    /// `pnpm build:compact` writes).  Without it, a placeholder page is
    /// embedded, so the crate builds on machines without node.
    pub fn embed(repo: &Path, out: &Path) {
        println!("cargo:rerun-if-env-changed=ODP_COMPACT_WEB_DIST");
        let dist = env::var_os("ODP_COMPACT_WEB_DIST")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo.join("web/dist-compact"));
        assets(&dist, out);
    }

    fn walk(dir: &Path, base: &Path, into: &mut Vec<(String, PathBuf)>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.map(|e| e.unwrap().path()).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                walk(&p, base, into);
            } else {
                let rel = p
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                into.push((format!("/{rel}"), p));
            }
        }
    }

    fn mime(path: &str) -> &'static str {
        match path.rsplit('.').next().unwrap_or("") {
            "html" => "text/html; charset=utf-8",
            "js" | "mjs" => "text/javascript; charset=utf-8",
            "css" => "text/css; charset=utf-8",
            "svg" => "image/svg+xml",
            "json" => "application/json",
            "png" => "image/png",
            "ico" => "image/x-icon",
            "txt" => "text/plain; charset=utf-8",
            "webmanifest" => "application/manifest+json",
            _ => "application/octet-stream",
        }
    }

    fn fnv(data: &[u8]) -> u64 {
        data.iter().fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
        })
    }

    const PLACEHOLDER: &str = "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
    <title>Open Desk Phone</title></head><body><h1>Open Desk Phone</h1><p>This build does not include \
    the web interface (it was built without <code>web/dist-compact</code>).  The Connect RPC \
    services are available.</p></body></html>\n";

    fn zstd(data: &[u8]) -> Vec<u8> {
        let mut c = zstd::bulk::Compressor::new(22).unwrap();
        // RFC 9659: browsers decode windows of at most 8 MiB.
        c.set_parameter(zstd::stream::raw::CParameter::WindowLog(23))
            .unwrap();
        c.compress(data).unwrap()
    }

    fn assets(dist: &Path, out: &Path) {
        println!("cargo:rerun-if-changed={}", dist.display());
        let mut files = Vec::new();
        let have_dist = dist.join("index.html").is_file();
        if have_dist {
            walk(dist, dist, &mut files);
        }
        let blob_dir = out.join("assets");
        let _ = fs::remove_dir_all(&blob_dir);
        fs::create_dir_all(&blob_dir).unwrap();

        let mut table = String::from("pub static ASSETS: &[Asset] = &[\n");
        let mut emit = |url: &str, data: &[u8], n: usize| {
            let path = blob_dir.join(format!("{n}.zst"));
            fs::write(&path, zstd(data)).unwrap();
            // Vite puts content-hashed files under /assets/: cache those forever.
            let immutable = url.starts_with("/assets/");
            writeln!(
                table,
                "    Asset {{ path: {url:?}, mime: {:?}, etag: \"\\\"{:016x}\\\"\", immutable: {immutable}, zstd: include_bytes!({:?}) }},",
                mime(url),
                fnv(data),
                path.display().to_string(),
            )
            .unwrap();
        };
        if have_dist {
            for (n, (url, path)) in files.iter().enumerate() {
                println!("cargo:rerun-if-changed={}", path.display());
                emit(url, &fs::read(path).unwrap(), n);
            }
        } else {
            emit("/index.html", PLACEHOLDER.as_bytes(), 0);
        }
        table.push_str("];\n");
        fs::write(out.join("assets.rs"), table).unwrap();
    }
}
