# odp-smol, the bare-metal firmware: one package per board model,
# `smol-<model>`.  A board is a directory under smol/boards/ with its own
# cargo configuration (target, flags, build-std) and rust-toolchain.toml;
# each is built with the nightly its toolchain file pins.  Adding a model is
# one attribute of `boards`: its firmware package, and the commands that
# make its images from the ELFs.
{
  lib,
  stdenv,
  rust-bin,
  makeRustPlatform,
  symlinkJoin,
  removeReferencesTo,
  pkg-config,
  zstd,
  opendeskphone-image,
  vineticDsp,
  webCompact,
  loaders,
}:
let
  root = ../.;

  # A model's build: the board directory under smol/boards/ (which sets the
  # target and the toolchain), the Cargo features, the crates in build
  # order with their binaries (each by the name it is installed under, as
  # $out/<name>.elf), the ELF of the loader its images carry, and the
  # commands that make the images in $out from the ELFs.
  #
  # The HT5xx models share one board crate; the model's feature chooses the
  # model.
  ht5xx = model: {
    boardDir = "ht5xx";
    features = [ model ];
    boot0 = "${loaders."boot0-${model}"}/odp-${model}-boot0.elf";
    crates = [
      {
        dir = "ht5xx";
        bins = {
          "odp-smol-ht5xx" = "odp-smol-${model}";
          "odp-smol-ht5xx-golden" = "odp-smol-${model}-golden";
        };
      }
    ];
    # <model>fw.bin, which installs the golden image and the application
    # over stock firmware and updates odp-smol.
    images = ''
      opendeskphone-image ht5xx bundle --model ${model} \
        --golden $out/odp-smol-${model}-golden.elf --app $out/odp-smol-${model}.elf \
        --version ${version} --out $out/${model}fw.bin
    '';
  };
  boards = lib.genAttrs [
    "ht502"
    "ht503"
    "gxw4004"
    "gxw4008"
  ] ht5xx;

  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions (
      [
        (root + "/smol")
        # boot0's crate, whose uImage module opendeskphone-ht5xx-image
        # re-exports.
        (root + "/boot/boot0")
        # The BCH model that the DVF99 NAND driver's tests check against.
        (root + "/boot/edge-b-boot/src/bch.rs")
        # The board-independent crates inherit their package fields from
        # the root workspace.
        (root + "/Cargo.toml")
        (root + "/proto")
        # The line coefficients the HT502 embeds.
        (root + "/dsp/vinetic/bbd")
        # Open DPMA's protocol crates, for the DPMA client.
        (root + "/open-dpma/crates/dpma-bytes")
        (root + "/open-dpma/crates/dpma-proto")
      ]
      ++ map (n: root + "/crates/${n}") (
        lib.filter (
          n:
          lib.hasPrefix "odp-smol-" n
          || lib.elem n [
            "opendeskphone-sip"
            "opendeskphone-sip-core"
            "opendeskphone-web-auth"
            "opendeskphone-web-services"
            "opendeskphone-logs"
            "opendeskphone-dialplan"
            "opendeskphone-fxs"
            "opendeskphone-ht5xx-image"
            "opendeskphone-commands"
            "opendeskphone-config"
            "opendeskphone-config-xml"
            "opendeskphone-srtp"
            "opendeskphone-tz"
            "opendeskphone-tones"
            "opendeskphone-t38"
            "opendeskphone-prompts"
            "opendeskphone-vinetic"
            "opendeskphone-platform"
            "opendeskphone-tls"
            "opendeskphone-state"
            "opendeskphone-dpma"
          ]
        ) (lib.attrNames (builtins.readDir (root + "/crates")))
      )
    );
  };
  version = (lib.importTOML (root + "/Cargo.toml")).workspace.package.version;

  build =
    board:
    {
      boardDir,
      features,
      boot0,
      crates,
      images,
    }:
    let
      dir = "smol/boards/${boardDir}";
      # A target spec file's output directory is named by its stem.
      target = lib.removeSuffix ".json" (
        baseNameOf (lib.importTOML (root + "/${dir}/.cargo/config.toml")).build.target
      );
      toolchain = rust-bin.fromRustupToolchainFile (root + "/${dir}/rust-toolchain.toml");
      rustPlatform = makeRustPlatform {
        cargo = toolchain;
        rustc = toolchain;
      };
      installElfs = lib.concatLines (
        lib.concatMap (lib.mapAttrsToList (
          bin: name: "install -D -m 0644 smol/target/${target}/release/${bin} $out/${name}.elf"
        )) (map (c: c.bins) crates)
      );
    in
    stdenv.mkDerivation {
      pname = "smol-${board}";
      inherit version src;
      cargoRoot = "smol";
      # build-std builds core and alloc from the toolchain's rust-src, whose
      # dependencies are vendored next to the workspace's.
      cargoDeps = symlinkJoin {
        # The name cargoSetupHook expects of the vendor directory.
        name = "cargo-vendor-dir";
        paths = [
          (rustPlatform.importCargoLock {
            lockFile = root + "/smol/Cargo.lock";
            outputHashes = {
              "buffa-0.9.2" = "sha256-cNH3j0YyWAsdWC0apr7+VmEmBOiwdJOcqXuRurrt6sY=";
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
        removeReferencesTo
        opendeskphone-image
        # opendeskphone-web-services' build script compresses the web
        # interface with zstd, which cargoSetupHook links from the system.
        pkg-config
        zstd
      ];
      # The DSP image the VINETIC boards embed.
      ODP_SMOL_DSP_DIR = vineticDsp;
      # The loader the golden image and the application carry.
      ODP_SMOL_BOOT0 = boot0;
      # The web interface the boards serve.
      ODP_COMPACT_WEB_DIST = webCompact;
      hardeningDisable = [ "all" ];
      dontStrip = true;
      dontPatchELF = true;
      buildPhase = ''
        runHook preBuild
        for crate in ${lib.escapeShellArgs (map (c: c.dir) crates)}; do
          (cd smol/boards/$crate && cargo build --release --offline --locked -j $NIX_BUILD_CORES \
            --features ${lib.escapeShellArg (lib.concatStringsSep "," features)})
        done
        runHook postBuild
      '';
      installPhase = ''
        runHook preInstall
        ${installElfs}
        find $out -type f -exec remove-references-to -t ${toolchain} {} +
        runHook postInstall
      '';
      # The images are made from the ELFs as installed, so that they hold
      # no store paths either.
      postInstall = images;
    };
in
lib.mapAttrs build boards
