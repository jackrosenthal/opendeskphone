//! Generates the message types of `proto/opendeskphone/settings/v1/` (the
//! alarms, call log, and features the D-series keeps, and the old settings
//! file the migration reads) and `proto/opendeskphone/palette/v1/`, with
//! protobuf text-format support; the store records of
//! `proto/opendeskphone/store/v1/store.proto`; and the board defaults of
//! `defaults/`.  Rust only: protox compiles the protos, so no `protoc` is
//! needed.

use std::env;
use std::fs;
use std::path::PathBuf;

use buffa::Message as _;
use buffa_codegen::generated::descriptor::FileDescriptorSet;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let root = manifest.join("../../proto");
    let names = [
        "opendeskphone/settings/v1/settings.proto",
        "opendeskphone/settings/v1/alarms.proto",
        "opendeskphone/settings/v1/calls.proto",
        "opendeskphone/palette/v1/palette.proto",
    ];
    for name in names {
        println!("cargo:rerun-if-changed={}", root.join(name).display());
    }

    let mut compiler = protox::Compiler::new([&root]).expect("proto include path");
    compiler.include_imports(true);
    for name in names {
        compiler
            .open_file(name)
            .unwrap_or_else(|e| panic!("compiling {name}: {e}"));
    }
    let fds = compiler.file_descriptor_set();
    let bytes = prost::Message::encode_to_vec(&fds);
    let fds = FileDescriptorSet::decode_from_slice(&bytes).expect("decoding descriptor set");

    let mut config = buffa_codegen::CodeGenConfig::default();
    config.generate_text = true;
    config.generate_views = false;
    config.generate_json = false;
    // The text format names fields, so numbered unknown-field storage would
    // never be filled; fields this firmware does not know are kept as text
    // by `settings.rs` instead.
    config.preserve_unknown_fields = false;
    config.file_per_package = true;
    let files = buffa_codegen::generate(&fds.file, &names.map(str::to_owned), &config)
        .expect("buffa-codegen");
    for f in files {
        fs::write(out.join(&f.name), f.content).expect("writing generated code");
    }

    store(&root, &out);
    defaults(&manifest, &root, &out);
}

/// `defaults/*.txtpb`, each an `opendeskphone.config.v1.Config`, encoded
/// to `<name>.pb` so the firmware embeds binary and never parses text.
fn defaults(manifest: &std::path::Path, root: &std::path::Path, out: &std::path::Path) {
    let name = "opendeskphone/config/v1/config.proto";
    let mut compiler = protox::Compiler::new([root]).expect("proto include path");
    compiler.include_imports(true);
    compiler
        .open_file(name)
        .unwrap_or_else(|e| panic!("compiling {name}: {e}"));
    let config = compiler
        .descriptor_pool()
        .get_message_by_name("opendeskphone.config.v1.Config")
        .expect("Config");
    let dir = manifest.join("defaults");
    println!("cargo:rerun-if-changed={}", dir.display());
    for entry in fs::read_dir(&dir).expect("defaults directory") {
        let path = entry.expect("defaults entry").path();
        if path.extension().is_none_or(|e| e != "txtpb") {
            continue;
        }
        println!("cargo:rerun-if-changed={}", path.display());
        let text = fs::read_to_string(&path).expect("reading defaults");
        let message = prost_reflect::DynamicMessage::parse_text_format(config.clone(), &text)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let stem = path.file_stem().unwrap().to_str().unwrap();
        fs::write(
            out.join(format!("defaults-{stem}.pb")),
            prost::Message::encode_to_vec(&message),
        )
        .expect("writing defaults");
    }
}

/// The record types of `proto/opendeskphone/store/v1/store.proto`, over
/// dpma-proto's `config` types.
fn store(root: &std::path::Path, out: &std::path::Path) {
    let name = "opendeskphone/store/v1/store.proto";
    println!("cargo:rerun-if-changed={}", root.join(name).display());
    let mut compiler = protox::Compiler::new([root]).expect("proto include path");
    compiler.include_imports(true);
    compiler
        .open_file(name)
        .unwrap_or_else(|e| panic!("compiling {name}: {e}"));
    let bytes = prost::Message::encode_to_vec(&compiler.file_descriptor_set());
    let fds = FileDescriptorSet::decode_from_slice(&bytes).expect("decoding descriptor set");

    let mut config = buffa_codegen::CodeGenConfig::default();
    config.generate_views = false;
    config.generate_json = false;
    config.file_per_package = true;
    config.extern_paths = vec![(
        ".opendeskphone.config.v1".to_owned(),
        "::dpma_proto::config".to_owned(),
    )];
    let files =
        buffa_codegen::generate(&fds.file, &[name.to_owned()], &config).expect("buffa-codegen");
    for f in files {
        fs::write(out.join(&f.name), f.content).expect("writing generated code");
    }
}
