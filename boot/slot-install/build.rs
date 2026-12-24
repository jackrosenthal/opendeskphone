fn main() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../proto");
    let proto = format!("{root}/opendeskphone/ota/v1/ota.proto");
    println!("cargo:rerun-if-changed={proto}");
    femtopb_build::compile_protos(&[proto.as_str()], &[root]).expect("compiling ota.proto");
}
