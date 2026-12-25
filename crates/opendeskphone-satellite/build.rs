//! Generates the messages of `proto/opendeskphone/satellite/v1/`.

use std::path::PathBuf;
use std::{env, fs};

use buffa::Message as _;
use buffa_codegen::generated::descriptor::FileDescriptorSet;

fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../proto");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let name = "opendeskphone/satellite/v1/satellite.proto";
    println!("cargo:rerun-if-changed={}", root.join(name).display());
    let mut compiler = protox::Compiler::new([&root]).expect("proto include path");
    compiler
        .open_file(name)
        .unwrap_or_else(|e| panic!("compiling {name}: {e}"));
    let bytes = prost::Message::encode_to_vec(&compiler.file_descriptor_set());
    let fds = FileDescriptorSet::decode_from_slice(&bytes).expect("decoding descriptor set");
    let mut config = buffa_codegen::CodeGenConfig::default();
    config.generate_views = false;
    config.generate_json = false;
    config.preserve_unknown_fields = false;
    config.file_per_package = true;
    let files =
        buffa_codegen::generate(&fds.file, &[name.to_owned()], &config).expect("buffa-codegen");
    for f in files {
        fs::write(out.join(&f.name), f.content).expect("writing generated code");
    }
}
