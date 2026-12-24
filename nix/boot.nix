# The loaders: one package per loader, `boot0-<model>` (`boot0-edge-b`
# for the Edge B series), with the loader's ELF and images, and `stub-t5x`,
# the code in front of the Yealink T5x series' kernel, and `recovery-edge-b`
# and `recovery-<model>`, the recovery programs that the Edge B's and the
# VVX's loaders start.  A loader is a directory under boot/ with its own
# cargo configuration (target, flags, build-std) and rust-toolchain.toml;
# each is built with the nightly its toolchain file pins.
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
  # installed under (as $out/<name>.elf), the commands that make the
  # images in $out from the ELF, and the arguments of `cargo test` on the
  # build machine, if the loader has host tests, which run after the
  # loader's build.
  #
  # The HT5xx models share one loader; the model's feature chooses the
  # model.  The board's golden image and application carry it.
  ht5xx = model: {
    dir = "ht5xx-boot0";
    features = [ model ];
    bin = "odp-ht5xx-boot0";
    name = "odp-${model}-boot0";
    images = "";
    tests = null;
  };
  # The Polycom VVX series' loader, one build per model: the model's
  # feature chooses the flash layout and the recovery key.  vvx-boot0.img
  # is the boot image for the `loader` partition.  The ignored test makes a
  # boot image of the release build.
  vvx = model: {
    dir = "vvx-boot0";
    features = [ model ];
    bin = "odp-vvx-boot0";
    name = "odp-vvx-boot0";
    images = ''
      opendeskphone-image vvx boot-image $out/odp-vvx-boot0.elf --out $out/vvx-boot0.img
    '';
    tests = "-p odp-vvx-boot0 -- --include-ignored";
  };
  # The recovery program that the VVX series' loader starts, one build per
  # model.  recovery.uimage is for each half of the partition `recovery`.
  vvxRecovery = model: {
    dir = "vvx-recovery";
    features = [ model ];
    bin = "odp-vvx-recovery";
    name = "odp-vvx-recovery";
    images = ''
      opendeskphone-image vvx recovery-image $out/odp-vvx-recovery.elf \
        --model ${lib.toUpper model} --version ${version} --out $out/recovery.uimage
    '';
    tests = null;
  };
  vvxModels = [
    "vvx300"
    "vvx301"
    "vvx310"
    "vvx311"
    "vvx400"
    "vvx401"
    "vvx410"
    "vvx411"
    "vvx101"
    "vvx150"
    "vvx201"
    "vvx250"
    "vvx350"
    "vvx450"
    "vvx500"
    "vvx600"
  ];
  loaders =
    lib.mapAttrs' (m: v: lib.nameValuePair "boot0-${m}" v) (
      lib.genAttrs [
        "ht502"
        "ht503"
        "gxw4004"
        "gxw4008"
      ] ht5xx
      // lib.genAttrs vvxModels vvx
    )
    // lib.mapAttrs' (m: v: lib.nameValuePair "recovery-${m}" v) (lib.genAttrs vvxModels vvxRecovery)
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
        tests = null;
      };
      # The Yealink T5x series' entry stub, one build for every model.
      # t5x-stub.bin goes in front of the zImage.
      stub-t5x = {
        dir = "t5x-stub";
        features = [ ];
        bin = "odp-t5x-stub";
        name = "odp-t5x-stub";
        images = ''
          opendeskphone-image t5x stub $out/odp-t5x-stub.elf --out $out/t5x-stub.bin
        '';
        tests = "-p odp-t5x-stub";
      };
      # The recovery program that boot0-edge-b starts, one build for every
      # model.  edge-b-recovery.uimage is for each half of the partition
      # `recovery`.
      recovery-edge-b = {
        dir = "edge-b-recovery";
        features = [ ];
        bin = "odp-edge-b-recovery";
        name = "odp-edge-b-recovery";
        images = ''
          opendeskphone-image edge-b recovery-image $out/odp-edge-b-recovery.elf \
            --version ${version} --out $out/edge-b-recovery.uimage
        '';
        tests = null;
      };
      # The Yealink T5x series' loader, one build for every model.
      # t5x-boot0.img, with the guard in front, is for the partition `uboot`.
      # No ROM has the loader.
      boot0-t5x = {
        dir = "t5x-boot0";
        features = [ ];
        bin = "odp-t5x-boot0";
        moreBins = [ "odp-t5x-guard" ];
        name = "odp-t5x-boot0";
        images = ''
          opendeskphone-image t5x loader $out/odp-t5x-guard.elf $out/odp-t5x-boot0.elf --out $out/t5x-boot0.img
        '';
        tests = "-p odp-t5x-boot0";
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
      # The environment's format, for t5x-stub and t5x-boot0.
      (root + "/crates/odp-t5x-boot")
      # Stock's form of UBIFS, for t5x-boot0.
      (root + "/crates/opendeskphone-yealink-image")
      # The format of OTA packages, for slot-install.
      (root + "/proto/opendeskphone/ota")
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
      # Installed as `<bin>.elf`.
      moreBins ? [ ],
      name,
      images,
      tests,
    }:
    let
      # A target spec file's output directory is named by its stem.  A loader
      # with two targets has `moreBins` for the first and `bin` for the last.
      targets = map (t: lib.removeSuffix ".json" (baseNameOf t)) (
        lib.toList (lib.importTOML (root + "/boot/${dir}/.cargo/config.toml")).build.target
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
      doCheck = tests != null;
      checkPhase = ''
        runHook preCheck
        (cd boot && cargo test --offline --locked -j $NIX_BUILD_CORES ${toString tests})
        runHook postCheck
      '';
      installPhase = ''
        runHook preInstall
        install -D -m 0644 boot/target/${lib.last targets}/release/${bin} $out/${name}.elf
        ${lib.concatMapStrings (b: ''
          install -D -m 0644 boot/target/${lib.head targets}/release/${b} $out/${b}.elf
        '') moreBins}
        find $out -type f -exec remove-references-to -t ${toolchain} {} +
        runHook postInstall
      '';
      # The images are made from the ELF as installed, so that they hold no
      # store paths either.
      postInstall = images;
    };
in
lib.mapAttrs (_: build) loaders
