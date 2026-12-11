//! Generates the record types of `proto/opendeskphone/smol/v1/nvram.proto`.

use std::env;
use std::fs;
use std::path::PathBuf;

use buffa::Message as _;
use buffa_codegen::generated::descriptor::FileDescriptorSet;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let root = manifest.join("../../proto");
    let name = "opendeskphone/smol/v1/nvram.proto";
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
    config.file_per_package = true;
    let files =
        buffa_codegen::generate(&fds.file, &[name.to_owned()], &config).expect("buffa-codegen");
    for f in files {
        fs::write(out.join(&f.name), f.content).expect("writing generated code");
    }
}
