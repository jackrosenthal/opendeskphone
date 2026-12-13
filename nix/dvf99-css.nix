# The CSS firmware of the DVF99 (dsp/dvf99-css): dvf99-css.elf, which the
# Edge B's kernel loads into the CSS.
{
  lib,
  stdenv,
  rust-bin,
  makeRustPlatform,
  symlinkJoin,
}:
let
  root = ../.;
  dir = root + "/dsp/dvf99-css";
  toolchain = rust-bin.fromRustupToolchainFile (dir + "/firmware/rust-toolchain.toml");
  rustPlatform = makeRustPlatform {
    cargo = toolchain;
    rustc = toolchain;
  };
in
stdenv.mkDerivation {
  pname = "dvf99-css-firmware";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = dir;
    fileset = lib.fileset.difference dir (
      lib.fileset.unions [
        (lib.fileset.maybeMissing (dir + "/target"))
        (lib.fileset.maybeMissing (dir + "/firmware/target"))
      ]
    );
  };
  # The firmware crate is built with build-std, from the toolchain's
  # rust-src, whose dependencies are vendored next to the firmware's.
  cargoDeps = symlinkJoin {
    name = "cargo-vendor-dir";
    paths = [
      (rustPlatform.importCargoLock { lockFile = dir + "/firmware/Cargo.lock"; })
      (rustPlatform.importCargoLock {
        lockFile = "${toolchain}/lib/rustlib/src/rust/library/Cargo.lock";
      })
    ];
  };
  cargoRoot = "firmware";
  nativeBuildInputs = [
    toolchain
    rustPlatform.cargoSetupHook
  ];
  CARGO_NET_OFFLINE = "true";
  # The phone keeps the firmware in its root file system, without the debug
  # info.
  CARGO_PROFILE_RELEASE_STRIP = "debuginfo";
  buildPhase = ''
    runHook preBuild
    cd firmware
    cargo build --release --offline --locked -j $NIX_BUILD_CORES
    runHook postBuild
  '';
  installPhase = ''
    runHook preInstall
    install -D -m 0644 target/armv5te-none-eabi/release/dvf99-css-firmware $out/dvf99-css.elf
    runHook postInstall
  '';
}
