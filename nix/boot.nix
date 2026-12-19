# The loaders: one package per loader, `boot0-<model>` (`boot0-edge-b`
# for the Edge B series), with the loader's ELF and images.  A loader is a
# directory under boot/ with its own cargo configuration (target, flags,
# build-std) and rust-toolchain.toml; each is built with the nightly its
# toolchain file pins.
{
  lib,
  stdenv,
  rust-bin,
  makeRustPlatform,
  symlinkJoin,
  removeReferencesTo,
  opendeskphone-image,
}:
let
  root = ../.;

  # A loader's build: the directory under boot/ (which sets the target and
  # the toolchain), the Cargo features, the binary with the name it is
  # installed under (as $out/<name>.elf), and the commands that make the
  # images in $out from the ELF.
  #
  # The HT5xx models share one loader; the model's feature chooses the
  # model.  The board's golden image and application carry it.
  ht5xx = model: {
    dir = "ht5xx-boot0";
    features = [ model ];
    bin = "odp-ht5xx-boot0";
    name = "odp-${model}-boot0";
    images = "";
  };
  loaders =
    lib.mapAttrs' (m: v: lib.nameValuePair "boot0-${m}" v) (
      lib.genAttrs [
        "ht502"
        "ht503"
        "gxw4004"
        "gxw4008"
      ] ht5xx
    )
    // {
      # The Poly Edge B series' loader, one build for every model.
      # edge-b-boot0.bin is the image for NAND block 0.
      boot0-edge-b = {
        dir = "edge-b-boot0";
        features = [ ];
        bin = "odp-edge-b-boot0";
        name = "odp-edge-b-boot0";
        images = ''
          opendeskphone-image edge-b loader $out/odp-edge-b-boot0.elf --out $out/edge-b-boot0.bin
        '';
      };
    };

  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      (root + "/boot")
      # boot0 inherits its package fields from the root workspace, and the
      # chip crates theirs from smol's.
      (root + "/Cargo.toml")
      (root + "/smol/Cargo.toml")
      (root + "/smol/chips")
      (root + "/crates/odp-smol-image")
      (root + "/crates/opendeskphone-ht5xx-image")
      # The flash interface that edge-b-boot writes the boot state through.
      (root + "/crates/opendeskphone-ctrl")
      (root + "/open-dpma/crates/dpma-bytes")
      (root + "/open-dpma/crates/dpma-proto")
    ];
  };
  version = (lib.importTOML (root + "/Cargo.toml")).workspace.package.version;

  build =
    {
      dir,
      features,
      bin,
      name,
      images,
    }:
    let
      # A target spec file's output directory is named by its stem.
      target = lib.removeSuffix ".json" (
        baseNameOf (lib.importTOML (root + "/boot/${dir}/.cargo/config.toml")).build.target
      );
      toolchain = rust-bin.fromRustupToolchainFile (root + "/boot/${dir}/rust-toolchain.toml");
      rustPlatform = makeRustPlatform {
        cargo = toolchain;
        rustc = toolchain;
      };
    in
    stdenv.mkDerivation {
      # The installed ELF's name, without the prefix.
      pname = lib.removePrefix "odp-" name;
      inherit version src;
      cargoRoot = "boot";
      # build-std builds core from the toolchain's rust-src, whose
      # dependencies are vendored next to the workspace's.
      cargoDeps = symlinkJoin {
        # The name cargoSetupHook expects of the vendor directory.
        name = "cargo-vendor-dir";
        paths = [
          (rustPlatform.importCargoLock { lockFile = root + "/boot/Cargo.lock"; })
          (rustPlatform.importCargoLock {
            lockFile = "${toolchain}/lib/rustlib/src/rust/library/Cargo.lock";
          })
        ];
      };
      nativeBuildInputs = [
        toolchain
        rustPlatform.cargoSetupHook
        removeReferencesTo
        opendeskphone-image
      ];
      hardeningDisable = [ "all" ];
      dontStrip = true;
      dontPatchELF = true;
      buildPhase = ''
        runHook preBuild
        (cd boot/${dir} && cargo build --release --offline --locked -j $NIX_BUILD_CORES \
          --features ${lib.escapeShellArg (lib.concatStringsSep "," features)})
        runHook postBuild
      '';
      installPhase = ''
        runHook preInstall
        install -D -m 0644 boot/target/${target}/release/${bin} $out/${name}.elf
        find $out -type f -exec remove-references-to -t ${toolchain} {} +
        runHook postInstall
      '';
      # The images are made from the ELF as installed, so that they hold no
      # store paths either.
      postInstall = images;
    };
in
lib.mapAttrs (_: build) loaders
