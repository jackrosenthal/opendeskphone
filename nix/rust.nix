# Rust toolchain helpers.  Userspace for the phone is built for
# arm-unknown-linux-musleabi (ARMv6, soft-float, static) and linked with the
# toolchain's own rust-lld and self-contained musl objects, so no C cross
# compiler is involved.  The D80's userspace is built the same way for
# armv7-unknown-linux-musleabihf (its Cortex-A9, with its floating point
# unit), and the Poly Edge B series' for armv5te-unknown-linux-musleabi (its
# ARM926EJ-S, without one).  The stdenv's native C compiler is only used to
# link build scripts and proc macros, which run on the build machine.
{
  lib,
  stdenv,
  rustToolchain,
  rustPlatform,
  removeReferencesTo,
}:
rec {
  # Cargo's environment for a static build for `target`, tuned for `cpu`.
  muslEnv =
    target: cpu:
    let
      var = lib.toUpper (lib.replaceStrings [ "-" ] [ "_" ] target);
    in
    {
      CARGO_BUILD_TARGET = target;
      "CARGO_TARGET_${var}_LINKER" = "rust-lld";
      "CARGO_TARGET_${var}_RUSTFLAGS" = lib.concatStringsSep " " [
        "-C target-cpu=${cpu}"
        "-C target-feature=+crt-static"
        "-C link-self-contained=yes"
      ];
    };

  armTarget = "arm-unknown-linux-musleabi";
  armEnv = muslEnv armTarget "arm1176jz-s";

  # The D80: an i.MX 6DualLite, two Cortex-A9 cores with VFPv3 and NEON.
  armv7Target = "armv7-unknown-linux-musleabihf";
  armv7Env = muslEnv armv7Target "cortex-a9";

  # The Poly Edge B series: a DVF9918, one ARM926EJ-S core.
  armv5teTarget = "armv5te-unknown-linux-musleabi";
  armv5teEnv = muslEnv armv5teTarget "arm926ej-s";

  # The Edge B's firmware binary is built for
  # targets/armv5te-odp-linux-musleabi.json: the same target with 64-bit
  # atomics, which wasmtime's epochs need.  LLVM makes each a call to a
  # `__sync_*_8` function, from crates/odp-atomic64.  The target has no
  # prebuilt standard library: build-std builds it from the toolchain's
  # rust-src, whose dependencies are vendored next to the workspace's
  # (`stdCargoLock`), and a stable toolchain allows build-std only with
  # RUSTC_BOOTSTRAP.  musl's objects and libraries are the stock target's.
  edgeBTarget = "armv5te-odp-linux-musleabi";
  edgeBEnv =
    let
      env = muslEnv edgeBTarget "arm926ej-s";
      rustflags = "CARGO_TARGET_ARMV5TE_ODP_LINUX_MUSLEABI_RUSTFLAGS";
    in
    env
    // {
      CARGO_BUILD_TARGET = "${../targets}/${edgeBTarget}.json";
      ${rustflags} =
        "${env.${rustflags}} -L native=${rustToolchain}/lib/rustlib/${armv5teTarget}/lib/self-contained";
      RUSTC_BOOTSTRAP = "1";
      CARGO_UNSTABLE_BUILD_STD = "std panic_abort";
      CARGO_UNSTABLE_JSON_TARGET_SPEC = "true";
    };
  stdCargoLock = "${rustToolchain}/lib/rustlib/src/rust/library/Cargo.lock";

  targetEnvs = {
    ${armTarget} = armEnv;
    ${armv7Target} = armv7Env;
    ${armv5teTarget} = armv5teEnv;
  };

  # Size-first release profile, for programs whose own Cargo.toml we do not
  # control (brush, uutils).  The workspace sets its own profile.
  sizeProfileEnv = {
    CARGO_PROFILE_RELEASE_OPT_LEVEL = "z";
    CARGO_PROFILE_RELEASE_LTO = "fat";
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "1";
    CARGO_PROFILE_RELEASE_PANIC = "abort";
    CARGO_PROFILE_RELEASE_STRIP = "true";
  };

  # Run cargo in a project with vendored dependencies.
  #   target:    null for the build machine, or a rustc target triple; picks
  #              the directory binaries are installed from.
  #   commands:  cargo invocations, each a list of arguments after `cargo`.
  #              Every one runs offline against the locked dependency set.
  #   bins:      executables to install into $out/bin (may be empty).
  #   artifacts: other files to install into $out: shell globs relative to
  #              the release output directory (e.g., "*.wasm").
  #   postInstall: shell commands after the installation, in `cargoRoot`.
  buildCargo =
    {
      pname,
      version,
      src,
      cargoDeps,
      commands,
      bins ? [ ],
      artifacts ? [ ],
      target ? null,
      env ? { },
      nativeBuildInputs ? [ ],
      preBuild ? "",
      postInstall ? "",
      cargoRoot ? null,
      meta ? { },
    }:
    let
      outDir = "target/${lib.optionalString (target != null) "${target}/"}release";
      cross = target != null;
    in
    stdenv.mkDerivation (
      {
        inherit
          pname
          version
          src
          cargoDeps
          preBuild
          meta
          ;
        nativeBuildInputs = [
          rustToolchain
          rustPlatform.cargoSetupHook
          removeReferencesTo
        ]
        ++ nativeBuildInputs;
        env = lib.optionalAttrs cross (targetEnvs.${target} or { }) // env;
        # The hardening wrapper flags are for the native C compiler; they
        # must not leak into the ARM link, which rust-lld does by itself.
        hardeningDisable = [ "all" ];
        dontStrip = cross;
        dontPatchELF = cross;
        buildPhase = ''
          runHook preBuild
          ${lib.optionalString (cargoRoot != null) "cd ${cargoRoot}"}
          ${lib.concatMapStringsSep "\n" (
            c: "cargo ${lib.head c} --offline --locked -j $NIX_BUILD_CORES ${lib.escapeShellArgs (lib.tail c)}"
          ) commands}
          runHook postBuild
        '';
        installPhase = ''
          runHook preInstall
          mkdir -p $out
          ${lib.concatMapStringsSep "\n" (b: "install -D -m 0755 ${outDir}/${b} $out/bin/${b}") bins}
          ${lib.concatMapStringsSep "\n" (a: "install -m 0644 ${outDir}/${a} $out/") artifacts}
          # Panic messages from the standard library's generic code name its
          # source files under the toolchain's store path, which would make
          # the output, and the image it goes into, depend on the toolchain.
          # The hash in those paths is overwritten, as crane does for the
          # workspace's own binaries; nothing changes size.
          ${postInstall}
          find $out -type f -exec remove-references-to -t ${rustToolchain} {} +
          runHook postInstall
        '';
      }
      // lib.optionalAttrs (cargoRoot != null) { inherit cargoRoot; }
    );
}
