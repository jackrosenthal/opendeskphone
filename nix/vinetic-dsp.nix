# The VINETIC-2ATA DSP firmware (dsp/vinetic): pram.bin and dram.bin.
# carmel-cc reads rustc's bitcode with the system LLVM, so the Rust
# version (dsp/vinetic/rust-toolchain.toml) and llvmPackages share one
# LLVM major, apart from the flake's other Rust toolchain.
{
  lib,
  stdenv,
  rust-bin,
  makeRustPlatform,
  symlinkJoin,
  llvmPackages_23,
  libffi,
  libxml2,
  zlib,
}:
let
  root = ../.;
  dir = root + "/dsp/vinetic";
  llvm = llvmPackages_23;
  toolchain = rust-bin.fromRustupToolchainFile (dir + "/rust-toolchain.toml");
  rustPlatform = makeRustPlatform {
    cargo = toolchain;
    rustc = toolchain;
  };
in
stdenv.mkDerivation {
  pname = "vinetic-dsp";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = dir;
    fileset = lib.fileset.difference dir (
      lib.fileset.unions [
        (lib.fileset.maybeMissing (dir + "/target"))
        (lib.fileset.maybeMissing (dir + "/firmware/target"))
        (dir + "/bbd")
        (dir + "/docs")
      ]
    );
  };
  # The firmware crate is built with build-std, from the toolchain's
  # rust-src, whose dependencies are vendored next to the workspace's.
  cargoDeps = symlinkJoin {
    name = "cargo-vendor-dir";
    paths = [
      (rustPlatform.importCargoLock { lockFile = dir + "/Cargo.lock"; })
      (rustPlatform.importCargoLock { lockFile = dir + "/firmware/Cargo.lock"; })
      (rustPlatform.importCargoLock {
        lockFile = "${toolchain}/lib/rustlib/src/rust/library/Cargo.lock";
      })
    ];
  };
  nativeBuildInputs = [
    toolchain
    rustPlatform.cargoSetupHook
    llvm.llvm.dev
    llvm.clang-unwrapped
  ];
  buildInputs = [
    llvm.llvm
    libffi
    libxml2
    zlib
  ];
  CARGO_NET_OFFLINE = "true";
  buildPhase = ''
    runHook preBuild
    cargo run --release --offline --locked -j $NIX_BUILD_CORES
    runHook postBuild
  '';
  installPhase = ''
    runHook preInstall
    install -D -m 0644 -t $out target/firmware/pram.bin target/firmware/dram.bin
    runHook postInstall
  '';
}
