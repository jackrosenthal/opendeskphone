# The cargo workspace: `opendeskphone` for the phone (one build for the
# D40 thru D70, one for the VVX series and one for the D80, each with the
# touch skin, and one for the Edge B series), the recoveries of the D80,
# the Edge B series, and the VVX series, the early stage of the Yealink T5x
# series, the programs that install from stock firmware, the two host tools
# (`opendeskphone-image`, `opendeskphone-apps-build`), the DPMA module for
# the tests' Asterisk (`res_open_dpma`), and the test and lint checks.
#
# Each product is built in two derivations (crane).  The first compiles only
# the third-party dependencies, from Cargo.lock and the manifests alone, so
# it is rebuilt only when those change.  The second compiles the workspace's
# own crates on top of it.  A change to our code therefore recompiles our
# crates and relinks; it does not recompile the dependencies.
{
  lib,
  runCommand,
  writeText,
  llvmPackages,
  craneLib,
  rust,
  rustPlatform,
  protobuf,
  openssh,
  qemu-user,
  asterisk, # Asterisk, its headers, and its modules with ours (asterisk.nix)
  testInputs, # what the tests need that is not in the repository (test-inputs)
  webDist, # built frontend, embedded by opendeskphone-web from web/dist
  webCompactDist, # the compact frontend, embedded by the Edge B's and VVX's recoveries
  appsUnitTests ? null, # the apps' own tests, passed (apps.nix)
  appsClippy ? null, # the apps' own lints, passed (apps.nix)
}:
let
  root = ../.;
  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      (root + "/Cargo.toml")
      (root + "/Cargo.lock")
      (root + "/.cargo")
      (root + "/crates")
      (root + "/xtask")
      # russh, patched (Cargo.toml).
      (root + "/third_party/russh")
      # The DPMA module for Asterisk and its libraries, two of which the
      # firmware uses too (dpma-proto and dpma-bytes).
      (root + "/open-dpma")
      # The Light Up app's game library and the Timer app's digits, which
      # the host's tests of those apps (crates/opendeskphone-apps/tests)
      # link, and the manifest of the apps' workspace, from which they
      # inherit their package fields.
      (root + "/apps/Cargo.toml")
      (root + "/apps/lightup/game")
      (root + "/apps/timer/face")
      # Service definitions, read by the build scripts of opendeskphone-config
      # and opendeskphone-web.
      (root + "/proto")
      # Fonts and SVG artwork, rasterized by opendeskphone-ui's build script.
      (root + "/assets")
      # Line coefficients, read by opendeskphone-vinetic's tests.
      (root + "/dsp/vinetic/bbd")
      # The echo canceller, which opendeskphone-media uses.
      (root + "/dsp/dvf99-css/Cargo.toml")
      (root + "/dsp/dvf99-css/crates/eac")
      # The loaders' board-independent crates, which are members (boot/).
      (lib.fileset.unions (
        map (m: root + "/${m}") (
          lib.filter (lib.hasPrefix "boot/") (lib.importTOML (root + "/Cargo.toml")).workspace.members
        )
      ))
      # The Edge B's partition table, which odp-edge-b-boot's tests compare
      # with its layout.
      (root + "/kernel/files/arch/arm/boot/dts/dspg/dvf9918-poly-edge-b.dtsi")
    ];
  };
  version = (lib.importTOML (root + "/Cargo.toml")).workspace.package.version;

  common = {
    inherit src version;
    strictDeps = true;
    doCheck = false;
    nativeBuildInputs = [ protobuf ];
    # The hardening wrapper flags are for the native C compiler; they must
    # not leak into the ARM link, which rust-lld does by itself.
    hardeningDisable = [ "all" ];
  };

  # The workspace profile (fat LTO, one codegen unit) is for the phone.  The
  # host tools only run during the build, so they are built the quick way.
  hostEnv = {
    CARGO_PROFILE_RELEASE_LTO = "off";
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
    CARGO_PROFILE_RELEASE_OPT_LEVEL = "2";
  };

  # args.cargoExtraArgs selects the packages; the same selection is used for
  # the dependency layer so that feature unification matches.
  # args.depsArgs, if any, are more arguments for the dependency layer only.
  twoStage =
    args:
    let
      full = common // removeAttrs args [ "depsArgs" ];
      cargoArtifacts = craneLib.buildDepsOnly (
        full // { pname = "${args.pname}-deps"; } // args.depsArgs or { }
      );
    in
    {
      deps = cargoArtifacts;
      inherit full;
      package = craneLib.buildPackage (full // { inherit cargoArtifacts; });
    };

  # The firmware binary is built four times, by family of phones.  The
  # D40 thru D70 have little flash, so their binary and the Edge B
  # series' are built without the feature `d80` of crates/opendeskphone:
  # they have nothing of the touch skin, whose fonts and artwork are the
  # largest of any skin.
  # The VVX series' binary adds the feature `touch`, the skin alone, for
  # the VVX 500 and 600.
  # The D80's binary has every feature (cargo's default, which is also what
  # the simulator and the tests are built with), and is built for the D80's
  # processor (rust.nix), so it has a dependency layer of its own.
  #
  # Each build is checked for the bytes that the touch skin's icon data
  # begins with (`TOUCH_MARK` in crates/opendeskphone-ui/build.rs, which
  # must say the same): the binaries without the skin must not have them,
  # and the others must, so that neither the skin nor the check goes astray
  # unnoticed.
  touchSkinMark = "opendeskphone-ui touch skin icons";
  phoneArgs = {
    dontStrip = true;
    dontPatchELF = true;
    doInstallCheck = true;
    # The frontend where opendeskphone-web's build script looks for it, as
    # `pnpm build` leaves it in a checkout.
    preBuild = "mkdir -p web && ln -s ${webDist} web/dist";
  };
  # A binary without the touch skin, as the D40 thru D70 and the Edge B
  # series take, built with `args`: the processor's environment, and for
  # the Edge B, the standard library's dependencies (rust.nix).
  keypadPhone =
    pname: args:
    twoStage (
      phoneArgs
      // args
      // {
        inherit pname;
        cargoExtraArgs = "--locked -p opendeskphone --no-default-features --features web";
        installCheckPhase = ''
          if grep --quiet --text --fixed-strings '${touchSkinMark}' $out/bin/dphone; then
            echo "dphone of ${pname} has the D80's touch skin: is opendeskphone-ui built with its feature touch?" >&2
            exit 1
          fi
        '';
      }
    );
  phone = keypadPhone "opendeskphone" rust.armEnv;
  phoneEdgeB = keypadPhone "opendeskphone-edge-b" (
    rust.edgeBEnv
    // {
      cargoVendorDir = craneLib.vendorMultipleCargoDeps {
        inherit (craneLib.findCargoFiles src) cargoConfigs;
        cargoLockList = [
          (root + "/Cargo.lock")
          rust.stdCargoLock
        ];
      };
      # The dependency layer links no binary: the standard library's 64-bit
      # atomics need crates/odp-atomic64, which is a dummy there.
      depsArgs.cargoBuildCommand = "cargoWithProfile build --lib";
    }
  );
  # The feature `touch` turns on no third-party crate's feature, so the
  # D40 thru D70's dependency layer serves.
  phoneVvx = craneLib.buildPackage (
    common
    // phoneArgs
    // rust.armEnv
    // {
      pname = "opendeskphone-vvx";
      cargoArtifacts = phone.deps;
      cargoExtraArgs = "--locked -p opendeskphone --no-default-features --features web,touch";
      installCheckPhase = ''
        if ! grep --quiet --text --fixed-strings '${touchSkinMark}' $out/bin/dphone; then
          echo "dphone for the VVX series has no touch skin, or the skin's mark has changed (TOUCH_MARK in crates/opendeskphone-ui/build.rs)" >&2
          exit 1
        fi
      '';
    }
  );
  phoneD80 = twoStage (
    phoneArgs
    // rust.armv7Env
    // {
      pname = "opendeskphone-d80";
      cargoExtraArgs = "--locked -p opendeskphone";
      # The dependency layer is built with these arguments too, and has
      # no binary to check.
      installCheckPhase = ''
        if test -e $out/bin/dphone && ! grep --quiet --text --fixed-strings '${touchSkinMark}' $out/bin/dphone; then
          echo "dphone for the D80 has no touch skin, or the skin's mark has changed (TOUCH_MARK in crates/opendeskphone-ui/build.rs)" >&2
          exit 1
        fi
      '';
    }
  );

  # The early-boot stage for the kernel's initramfs: no standard library,
  # so it is built to abort on a panic (the workspace profile unwinds), and
  # for size above all.
  early = twoStage (
    {
      pname = "opendeskphone-early";
      cargoExtraArgs = "--locked -p opendeskphone-early";
      dontStrip = true;
      dontPatchELF = true;
      CARGO_PROFILE_RELEASE_PANIC = "abort";
      CARGO_PROFILE_RELEASE_OPT_LEVEL = "z";
    }
    // rust.armEnv
  );

  # The program that moves an Edge B from its stock firmware to the loader
  # and the recovery system, run on the stock firmware.
  migrate = twoStage (
    {
      pname = "odp-edge-b-migrate";
      cargoExtraArgs = "--locked -p odp-edge-b-migrate";
      dontStrip = true;
      dontPatchELF = true;
    }
    // rust.armv5teEnv
  );

  # The module that starts the VVX's loader from RAM on the stock kernel,
  # which odp-vvx-migrate embeds, built with the flags of the crate's
  # build.rs.
  vvxRamboot =
    runCommand "odp-vvx-ramboot-${version}"
      {
        nativeBuildInputs = [
          llvmPackages.clang-unwrapped
          llvmPackages.lld
        ];
      }
      ''
        cd ${root + "/crates/odp-vvx-migrate/ramboot"}
        for f in ramboot.c module.S; do
          clang --target=armv6-none-eabi -mcpu=arm1176jz-s -marm -mfloat-abi=soft \
            -ffreestanding -fno-pic -fno-unwind-tables -fno-asynchronous-unwind-tables \
            -mno-unaligned-access -Os -fno-optimize-sibling-calls -fsjlj-exceptions \
            -fno-ident -fno-addrsig -g0 -c $f -o $NIX_BUILD_TOP/$f.o
        done
        mkdir $out
        ld.lld -r $NIX_BUILD_TOP/ramboot.c.o $NIX_BUILD_TOP/module.S.o -o $out/odp_vvx_ramboot.ko
      '';
  # For odp-vvx-migrate, and for the tests and lints, without which the
  # module's ABI tests are skipped.
  ramboot = {
    ODP_VVX_RAMBOOT = "${vvxRamboot}/odp_vvx_ramboot.ko";
  };

  # The program that moves a VVX from its stock firmware to the recovery
  # system, run on the stock firmware.
  vvxMigrate = twoStage (
    {
      pname = "odp-vvx-migrate";
      cargoExtraArgs = "--locked -p odp-vvx-migrate";
      dontStrip = true;
      dontPatchELF = true;
    }
    // ramboot
    // rust.armEnv
  );

  # The D80's recovery: `/init` of the recovery image's ramdisk, with its
  # pictures (the feature `program`).  It is built like the D80's firmware
  # binary, and it unwinds on a panic, which it catches: a recovery that
  # stops is started again at every power-on.
  recovery = twoStage (
    {
      pname = "opendeskphone-recovery";
      cargoExtraArgs = "--locked -p opendeskphone-recovery --features program";
      dontStrip = true;
      dontPatchELF = true;
    }
    // rust.armv7Env
  );

  # The Edge B's recovery: `/init` of its recovery image, with the compact
  # frontend.  It is built for the stock ARMv5TE target: it runs no apps,
  # so it needs no 64-bit atomics.
  edgeBRecovery = twoStage (
    {
      pname = "opendeskphone-edge-b-recovery";
      cargoExtraArgs = "--locked -p opendeskphone-edge-b-recovery";
      dontStrip = true;
      dontPatchELF = true;
      ODP_COMPACT_WEB_DIST = webCompactDist;
    }
    // rust.armv5teEnv
  );

  # The VVX's recovery: `/init` of its recovery images, with the compact
  # frontend.
  vvxRecovery = twoStage (
    {
      pname = "opendeskphone-vvx-recovery";
      cargoExtraArgs = "--locked -p opendeskphone-vvx-recovery";
      dontStrip = true;
      dontPatchELF = true;
      ODP_COMPACT_WEB_DIST = webCompactDist;
    }
    // rust.armEnv
  );

  # The workspace with the sources of `paths` alone, so that a change to
  # another crate does not rebuild the product.  The other crates do not
  # compile, so that a crate missing from `paths` fails the build.
  only =
    paths:
    runCommand "source" { } ''
      cp -r ${
        craneLib.mkDummySrc {
          inherit src;
          dummyrs = writeText "dummy.rs" ''compile_error!("this crate is not in the build's source (nix/workspace.nix)");'';
        }
      } $out
      chmod -R u+w $out
      ${lib.concatMapStrings (path: ''
        rm -rf $out/${path}
        cp -r ${root + "/${path}"} $out/${path}
      '') paths}
    '';

  # `/init` of the initramfs in the Yealink T5x series' kernel.  The kernel
  # is built again whenever this program is.
  t5xEarly = twoStage (
    {
      pname = "odp-t5x-early";
      src = only [
        "boot/boot0"
        "crates/odp-t5x-boot"
        "crates/odp-t5x-early"
        "crates/opendeskphone-ctrl"
        "crates/opendeskphone-espwifi"
        "crates/opendeskphone-hal"
        "crates/opendeskphone-logs"
        "crates/opendeskphone-sip-core"
        "crates/opendeskphone-state"
        "proto"
      ];
      # So that crane need not build `src` to evaluate this.
      cargoToml = root + "/Cargo.toml";
      cargoVendorDir = craneLib.vendorCargoDeps { inherit src; };
      depsArgs = { inherit src; };
      cargoExtraArgs = "--locked -p odp-t5x-early";
      dontStrip = true;
      dontPatchELF = true;
    }
    // rust.armv7Env
  );

  # The program that installs a `.rom` on a Yealink T5x, run by the stock
  # firmware.
  t5xInstall = twoStage (
    {
      pname = "odp-t5x-install";
      cargoExtraArgs = "--locked -p odp-t5x-install";
      dontStrip = true;
      dontPatchELF = true;
    }
    // rust.armv7Env
  );

  imageTool = twoStage (
    {
      pname = "opendeskphone-image";
      cargoExtraArgs = "--locked -p opendeskphone-image";
    }
    // hostEnv
  );

  appsTool = twoStage (
    {
      pname = "opendeskphone-apps-build";
      cargoExtraArgs = "--locked -p opendeskphone-apps --features build-tool --bin opendeskphone-apps-build";
    }
    // hostEnv
  );

  # `res_open_dpma` generates its bindings from the configured headers of the
  # Asterisk it is loaded into (`ASTERISK_SOURCE_DIR`, read by dpma-sys).
  # It has a profile of its own: it runs on a server, not on the phone.
  module = twoStage {
    pname = "res_open_dpma";
    cargoExtraArgs = "--locked -p res_open_dpma";
    CARGO_PROFILE = "module";
    nativeBuildInputs = common.nativeBuildInputs ++ [ rustPlatform.bindgenHook ];
    ASTERISK_SOURCE_DIR = "${asterisk.server}/share/asterisk-source";
  };

  # The crates that need Asterisk's headers are left out: the module's
  # tests cannot link outside Asterisk, and `cargo xtask ci` in open-dpma/
  # builds, lints, and tests all three against every Asterisk release that
  # the module supports (.github/workflows/ci.yml).
  checksStage = twoStage ({
    pname = "opendeskphone-checks";
    cargoExtraArgs = "--locked --workspace --exclude dpma-sys --exclude dpma-ast --exclude res_open_dpma";
    # Debug profile: the checks do not ship.
    CARGO_PROFILE = "dev";
  });
in
{
  inherit src version;

  # The firmware binary of the D40 thru D70: static, ARMv6
  # soft-float, without the touch skin.
  opendeskphone = phone.package;

  # The VVX series' firmware binary: static, ARMv6 soft-float, with the
  # touch skin.
  opendeskphone-vvx = phoneVvx;

  # The D80's firmware binary: static, ARMv7 hard-float, with the touch
  # skin.
  opendeskphone-d80 = phoneD80.package;

  # The Edge B series' firmware binary: static, ARMv5TE soft-float,
  # without the touch skin.
  opendeskphone-edge-b = phoneEdgeB.package;

  # `/init` of the kernel's initramfs: static, ARMv6 soft-float, a few
  # kilobytes.
  opendeskphone-early = early.package;

  # `bin/odp-edge-b-migrate`: static, ARMv5TE soft-float.
  odp-edge-b-migrate = migrate.package;

  # `bin/odp-vvx-migrate`: static, ARMv6 soft-float, with the RAM-boot
  # module.
  odp-vvx-migrate = vvxMigrate.package;
  odp-vvx-ramboot = vvxRamboot;

  # `/init` of the D80's recovery image (`bin/recovery`), and of its boot
  # image (`bin/boot-init`): static, ARMv7 hard-float.
  opendeskphone-recovery = recovery.package;

  # `/init` of the Edge B's recovery image (`bin/edge-b-recovery`): static,
  # ARMv5TE soft-float.
  opendeskphone-edge-b-recovery = edgeBRecovery.package;

  # `/init` of the VVX's recovery images (`bin/vvx-recovery`): static,
  # ARMv6 soft-float.
  opendeskphone-vvx-recovery = vvxRecovery.package;

  # `bin/odp-t5x-early` and `bin/odp-t5x-install`: static, ARMv7 hard-float.
  odp-t5x-early = t5xEarly.package;
  odp-t5x-install = t5xInstall.package;

  # Host tools.  `opendeskphone-image`: EFF, OTA, kernel image, and JFFS2.
  # `opendeskphone-apps-build`: componentizes and precompiles the WebAssembly
  # apps.
  opendeskphone-image = imageTool.package;
  opendeskphone-apps-build = appsTool.package;

  # The DPMA module, `lib/libres_open_dpma.so`, for the Asterisk of
  # asterisk.nix.
  res_open_dpma = module.package;

  # Unit and integration tests of every crate, on the build machine.
  tests = craneLib.cargoTest (
    checksStage.full
    // ramboot
    // {
      cargoArtifacts = checksStage.deps;
      # The check is that this builds; nothing builds on its target
      # directory, so it is not archived into the output.
      doInstallCargoArtifacts = false;
      doCheck = true;
      # Every failure in one run, not only the first crate's; and no test
      # passes by skipping itself for want of an input or a facility of
      # the host (the `test-inputs` crate).  The tests that run in a network
      # namespace are not built (the feature `netns-tests`): they need
      # unprivileged user namespaces, which are not available in CI.  The
      # user agent's embassy tests need its `embassy` feature, which no
      # member here turns on yet.
      cargoTestExtraArgs = "--no-fail-fast --features test-inputs/required,opendeskphone-sip/embassy";
      # The stock firmware, Asterisk with res_open_dpma, and the staged
      # apps, where the tests look for them.
      preCheck = "ln -s ${testInputs} test-inputs";
      # The OpenSSH client, for the test that logs in to the embedded SSH
      # server and pushes a file with `scp`; that test skips itself on a
      # machine without one.
      # qemu-arm, for the tests that run the stock `configmerge`.
      nativeBuildInputs = checksStage.full.nativeBuildInputs ++ [
        openssh
        qemu-user
      ];
    }
    // lib.optionalAttrs (appsUnitTests != null) {
      # `apps/` is a cargo workspace of its own, which `cargo test` here
      # does not reach: its tests run in a derivation of their own, and
      # this check does not pass unless that one did.
      inherit appsUnitTests;
    }
  );

  clippy = craneLib.cargoClippy (
    checksStage.full
    // ramboot
    // {
      cargoArtifacts = checksStage.deps;
      doInstallCargoArtifacts = false;
      # The tests that run in a network namespace are linted too, though
      # the test check does not build them.
      cargoClippyExtraArgs = "--all-targets --features opendeskphone/netns-tests,opendeskphone-net/netns-tests,opendeskphone-sip/embassy -- -D warnings";
    }
    // lib.optionalAttrs (appsClippy != null) {
      # Likewise the apps' workspace, linted in a derivation of its own.
      inherit appsClippy;
    }
  );

  # Dependency layers, exported so they can be kept alive across garbage
  # collection.
  deps = {
    phone = phone.deps;
    phone-d80 = phoneD80.deps;
    phone-edge-b = phoneEdgeB.deps;
    migrate = migrate.deps;
    vvx-migrate = vvxMigrate.deps;
    recovery = recovery.deps;
    t5x-early = t5xEarly.deps;
    t5x-install = t5xInstall.deps;
    image-tool = imageTool.deps;
    apps-tool = appsTool.deps;
    module = module.deps;
    checks = checksStage.deps;
  };
}
