# The SIP user agent's core (opendeskphone-sip without its `phone`
# feature) as the bare-metal boards build it: no std, the HT5xx board's
# target, flags, and toolchain.  The check is that it builds.
{
  lib,
  stdenv,
  rust-bin,
  makeRustPlatform,
  symlinkJoin,
  src,
}:
let
  root = ../.;
  boardDir = root + "/smol/boards/ht5xx";
  board = lib.importTOML (boardDir + "/.cargo/config.toml");
  # The target spec, which the config names relative to the board.
  targetSpec = boardDir + "/${board.build.target}";
  target = lib.removeSuffix ".json" (baseNameOf board.build.target);
  toolchain = rust-bin.fromRustupToolchainFile (boardDir + "/rust-toolchain.toml");
  rustPlatform = makeRustPlatform {
    cargo = toolchain;
    rustc = toolchain;
  };
in
stdenv.mkDerivation {
  name = "opendeskphone-sip-${target}";
  inherit src;
  # build-std builds core and alloc from the toolchain's rust-src, whose
  # dependencies are vendored next to the workspace's.
  cargoDeps = symlinkJoin {
    # The name cargoSetupHook expects of the vendor directory.
    name = "cargo-vendor-dir";
    paths = [
      (rustPlatform.importCargoLock {
        lockFile = root + "/Cargo.lock";
        outputHashes = {
          "rsipstack-0.8.12" = "sha256-QpsmP+h2txqhkgmMtD8AtUlTUNXBRNeIYAqkd3oH/AA=";
        };
      })
      (rustPlatform.importCargoLock {
        lockFile = "${toolchain}/lib/rustlib/src/rust/library/Cargo.lock";
      })
    ];
  };
  nativeBuildInputs = [
    toolchain
    rustPlatform.cargoSetupHook
  ];
  hardeningDisable = [ "all" ];
  # With and without subscriptions, which the boards leave off for now.
  buildPhase = ''
    runHook preBuild
    # rustc names the target by the spec file's stem.
    cp ${targetSpec} $TMPDIR/${target}.json
    for features in embassy embassy,subscriptions; do
      CARGO_TARGET_DIR=$TMPDIR/target \
      RUSTFLAGS=${lib.escapeShellArg (lib.concatStringsSep " " board.build.rustflags)} \
        cargo build --release --offline --locked -j $NIX_BUILD_CORES \
          -p opendeskphone-sip --no-default-features --features $features \
          --target $TMPDIR/${target}.json -Z json-target-spec \
          -Z build-std=${lib.concatStringsSep "," board.unstable.build-std} \
          -Z build-std-features=${lib.concatStringsSep "," board.unstable.build-std-features}
    done
    runHook postBuild
  '';
  installPhase = "touch $out";
}
