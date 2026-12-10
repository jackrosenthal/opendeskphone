//! Generates the message types of `proto/opendeskphone/v1/logs.proto` with
//! buffa; the JSON and view impls are gated on the crate's features.

use std::env;
use std::fs;
use std::path::PathBuf;

use buffa::Message as _;
use buffa_codegen::generated::descriptor::FileDescriptorSet;

const FILE: &str = "opendeskphone/v1/logs.proto";

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let root = manifest.join("../../proto");
    println!("cargo:rerun-if-changed={}", root.join(FILE).display());

    let mut compiler = protox::Compiler::new([&root]).expect("proto include path");
    compiler
        .open_file(FILE)
        .unwrap_or_else(|e| panic!("compiling {FILE}: {e}"));
    let bytes = prost::Message::encode_to_vec(&compiler.file_descriptor_set());
    let fds = FileDescriptorSet::decode_from_slice(&bytes).expect("decoding descriptor set");

    let mut config = buffa_codegen::CodeGenConfig::default();
    config.generate_views = true;
    config.generate_json = true;
    config.gate_impls_on_crate_features = true;
    config.preserve_unknown_fields = false;
    config.file_per_package = true;
    let files =
        buffa_codegen::generate(&fds.file, &[FILE.to_owned()], &config).expect("buffa-codegen");
    for f in files {
        fs::write(out.join(&f.name), f.content).expect("writing generated code");
    }
}
