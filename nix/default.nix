# Everything the flake exports.  Each artifact is its own small derivation:
#
#   kernel                 zImage, DTBs, modules (one build for the D40 thru
#                          the D70)
#   kernel-source          v7.3.8 with the ports applied, unbuilt (for editing)
#   kernel-<model>         boot image for the k0/k1 slot, D40 thru D70; for
#                          the B10, B20, and B30, the uImage for kernel_a
#                          and kernel_b
#   kernel-d80             the D80's kernel: zImage, DTB, the two as one
#                          file, and modules
#   kernel-edge-b          the Poly Edge B series kernel: zImage and DTBs
#   boot-d80               the D80's Android boot image, for mmcblk0p1: the
#                          kernel, with a ramdisk that offers a rescue shell
#                          on the serial ports and then mounts the root
#   recovery-d80           the D80's recovery image, for mmcblk0p2: the same
#                          kernel, with the recovery for its ramdisk
#   opendeskphone-recovery the recovery program and the boot ramdisk's init
#                          (ARMv7, static)
#   opendeskphone-edge-b-recovery
#                          the Edge B series' recovery program (ARMv5TE,
#                          static)
#   opendeskphone          the firmware binary of the D40 thru D70 (ARMv6,
#                          static)
#   opendeskphone-d80      the D80's firmware binary (ARMv7, static), with
#                          its touch skin
#   opendeskphone-edge-b   the Edge B series' firmware binary (ARMv5TE,
#                          static)
#   odp-edge-b-migrate     the program that moves an Edge B from its stock
#                          firmware to the loader and the recovery system
#                          (ARMv5TE, static)
#   opendeskphone-image    host tool: EFF, OTA, kernel image, rootfs
#   brush, coreutils, sed  shell and utilities (ARMv6, static)
#   brush-d80, coreutils-d80, sed-d80
#                          the same for the D80 (ARMv7, static)
#   brush-edge-b, coreutils-edge-b, sed-edge-b
#                          the same for the Edge B series (ARMv5TE, static)
#   apps                   built-in phone apps (.wasm)
#   wifi-adapter           the ESP32-C3 Wi-Fi adapter's firmware: ELF
#                          images, the app image the D40 thru D70 carry,
#                          and the flash image releases carry
#   smol-<board>           odp-smol, the bare-metal firmware, for one board
#                          (smol/boards/<board>): its ELF images, and its
#                          update and install images
#   <model>-boot0          the loader of one model (boot/): its ELF
#   edge-b-boot0           the Edge B series' loader: its ELF image and
#                          edge-b-boot0.bin, the image for NAND block 0
#   vinetic-dsp            the VINETIC-2ATA DSP firmware (dsp/vinetic):
#                          pram.bin and dram.bin
#   dvf99-css-firmware     the CSS firmware of the DVF99 (dsp/dvf99-css):
#                          dvf99-css.elf, for the Edge B series
#   asterisk-modules       Asterisk with res_open_dpma, for the tests (x86-64)
#   web                    frontend bundle
#   rootfs-tree            the root file system as a directory (D40 thru
#                          D70)
#   rootfs                 the JFFS2 image of it
#   rootfs-tree-d80        the D80's root file system as a directory
#   rootfs-d80             the SquashFS image of it, for mmcblk0p5
#   rootfs-tree-edge-b     the Edge B series' root file system as a directory
#   rootfs-edge-b          the SquashFS image of it, for rootfs_a and
#                          rootfs_b
#   eff-<model>            flashable image, one per model
#   ota-d80                the D80's image as the Android OTA package (a
#                          zip, signed with the key in the repository) that
#                          its EFF carries
#   ota-<model>            for the B10, B20, and B30, the Open Desk Phone
#                          OTA package: kernel, root file system, and
#                          recovery image
#   recovery-<model>       for the B10, B20, and B30, the recovery uImage,
#                          for the `recovery` partition or an XMODEM boot
#   edge-b-migrate         odp-edge-b-migrate as a release file,
#                          <X_Y_Z>_EDGE_B_migrate
#   edge-b-loader          the loader package of edge-b-boot0, for
#                          every Edge B model, <X_Y_Z>_EDGE_B_loader.zip
#   all                    everything a release ships, in one directory:
#                          every EFF, the Wi-Fi adapter's firmware, the
#                          Edge B OTA packages, recovery images, loader
#                          package, and migration program, and every
#                          smol-<board>
#   ci-cache-roots         the EFFs of the D40 thru D70, every
#                          smol-<board>, and every loader: with the checks,
#                          the outputs whose build closures CI's cache keeps
{
  pkgs,
  lib,
  crane,
}:
let
  root = ../.;
  has = p: builtins.pathExists (root + "/${p}");

  rustToolchain = pkgs.rust-bin.stable.latest.minimal.override {
    extensions = [
      "clippy"
      "rustfmt"
      "rust-src"
    ];
    targets = [
      "arm-unknown-linux-musleabi"
      "armv7-unknown-linux-musleabihf"
      "armv5te-unknown-linux-musleabi"
      "wasm32-wasip2"
      "wasm32-unknown-unknown"
      # The ESP32-C3 Wi-Fi adapter.
      "riscv32imc-unknown-none-elf"
    ];
  };
  rustPlatform = pkgs.makeRustPlatform {
    cargo = rustToolchain;
    rustc = rustToolchain;
  };
  rust = pkgs.callPackage ./rust.nix { inherit rustToolchain rustPlatform; };
  craneLib = (crane.mkLib pkgs).overrideToolchain (_: rustToolchain);

  userland = pkgs.callPackage ./userland.nix { inherit rustPlatform rust; };
  # The same for the D80's processor, and for the Edge B series'.
  userlandD80 = pkgs.callPackage ./userland.nix {
    inherit rustPlatform rust;
    target = rust.armv7Target;
  };
  userlandEdgeB = pkgs.callPackage ./userland.nix {
    inherit rustPlatform rust;
    target = rust.armv5teTarget;
  };
  kernel = pkgs.callPackage ./kernel.nix {
    kernelSrc = root + "/kernel";
    init = "${workspace.opendeskphone-early}/bin/opendeskphone-early";
    initramfsList = root + "/crates/opendeskphone-early/initramfs.list";
  };
  # The D80's kernel is built from the same source with its own
  # configuration.  It has no early-boot stage: the D80 has one kernel and
  # one root file system, so there is no bank to choose.  The boot image's
  # ramdisk mounts the root file system (nix/image.nix).
  kernelD80 = pkgs.callPackage ./kernel.nix {
    kernelSrc = root + "/kernel";
    pname = "linux-d80";
    defconfig = "d80_defconfig";
    dtbTargets = [ "nxp/imx/imx6dl-digium-d80.dtb" ];
    dtbs = "nxp/imx/imx6dl-digium-d80.dtb";
    boards.d80 = "imx6dl-digium-d80";
    appendDtb = "imx6dl-digium-d80";
    depmod = true;
  };
  # The Poly Edge B series kernel, one build for every model.  Its drivers
  # are built in.
  kernelEdgeB = pkgs.callPackage ./kernel.nix {
    kernelSrc = root + "/kernel";
    pname = "linux-edge-b";
    defconfig = "edge_b_defconfig";
    dtbs = "dspg/*-poly-edge-b*.dtb";
    boards = {
      edge-b10 = "dvf9918-poly-edge-b10";
      edge-b20 = "dvf9918-poly-edge-b20";
      edge-b30 = "dvf9918-poly-edge-b30";
    };
  };
  # The same kernel with the recovery in its initramfs, for the recovery
  # image.
  kernelEdgeBRecovery = kernelEdgeB.override {
    pname = "linux-edge-b-recovery";
    init = "${workspace.opendeskphone-edge-b-recovery}/bin/edge-b-recovery";
    initramfsList = root + "/crates/opendeskphone-edge-b-recovery/initramfs.list";
  };
  # The shell and a few utilities for the root shell of the D80's
  # recovery, whose ramdisk shares 8 MiB with a kernel.
  userlandRecovery = pkgs.callPackage ./userland.nix {
    inherit rustPlatform rust;
    target = rust.armv7Target;
    only = [
      "cat"
      "cp"
      "dd"
      "df"
      "echo"
      "head"
      "ln"
      "ls"
      "mkdir"
      "mv"
      "od"
      "rm"
      "sha256sum"
      "sleep"
      "stat"
      "sync"
      "tail"
      "touch"
    ];
  };
  # The vendor's stock images, downloaded when something needs one, and the
  # DSP firmware taken out of two of them.
  stock = pkgs.callPackage ./vendor-firmware.nix { inherit (workspace) opendeskphone-image; };
  dspFirmware = pkgs.callPackage ./dsp-firmware.nix {
    inherit stock;
    inherit (workspace) opendeskphone-image;
  };
  d80Firmware = pkgs.callPackage ./d80-firmware.nix {
    inherit stock;
    inherit (workspace) opendeskphone-image;
  };

  # The hash of the fetched pnpm store; when web/pnpm-lock.yaml changes, set
  # it to lib.fakeHash, build, and copy the hash Nix reports.
  web = pkgs.callPackage ./web.nix {
    pnpmDepsHash = "sha256-hdcos/lZR6L4aWt/i84t5Hoj2s+e04Al0r5FhGJ71UE=";
  };
  # The frontend without fonts or the desk phone's pages, which odp-smol
  # and the Edge B's recovery embed.
  webCompact = web.override { compact = true; };

  asterisk = pkgs.callPackage ./asterisk.nix { module = workspace.res_open_dpma; };
  workspace = pkgs.callPackage ./workspace.nix {
    inherit craneLib rust rustPlatform;
    inherit asterisk testInputs;
    webDist = web;
    webCompactDist = webCompact;
    appsUnitTests = if apps != null then apps.unitTests else null;
    appsClippy = if apps != null then apps.clippy else null;
  };
  # What the tests need that is not in the repository, as they find it in
  # `test-inputs/` (crates/test-inputs): the `tests` check links it there,
  # and `nix build .#test-inputs -o test-inputs` does in a checkout.
  testInputs = pkgs.linkFarm "test-inputs" (
    [
      {
        name = "vendor";
        path = stock.dir;
      }
      {
        name = "stock-rootfs";
        path = stock.rootfs;
      }
      {
        name = "asterisk";
        path = asterisk.server;
      }
      {
        name = "asterisk-modules";
        path = asterisk.modules;
      }
    ]
    ++ lib.optional (apps != null) {
      name = "apps-staged";
      path = apps.testFixture;
    }
  );

  apps =
    if has "apps/Cargo.lock" then
      pkgs.callPackage ./apps.nix {
        inherit rustPlatform rust;
        inherit (workspace) opendeskphone-apps-build;
      }
    else
      null;

  wifiAdapter = pkgs.callPackage ./wifi-adapter.nix { inherit rust rustPlatform; };

  vineticDsp = pkgs.callPackage ./vinetic-dsp.nix { };
  dvf99CssFirmware = pkgs.callPackage ./dvf99-css.nix { };

  boot = import ./boot.nix {
    inherit lib;
    inherit (workspace) opendeskphone-image;
    inherit (pkgs)
      stdenv
      rust-bin
      makeRustPlatform
      symlinkJoin
      removeReferencesTo
      ;
  };

  smol = lib.mapAttrs' (b: v: lib.nameValuePair "smol-${b}" v) (
    import ./smol.nix {
      inherit lib vineticDsp;
      loaders = boot;
      inherit (workspace) opendeskphone-image;
      inherit webCompact;
      inherit (pkgs)
        stdenv
        rust-bin
        makeRustPlatform
        symlinkJoin
        removeReferencesTo
        pkg-config
        zstd
        ;
    }
  );

  image = pkgs.callPackage ./image.nix {
    inherit (workspace)
      opendeskphone
      opendeskphone-d80
      opendeskphone-edge-b
      odp-edge-b-migrate
      opendeskphone-recovery
      opendeskphone-image
      version
      ;
    edgeBLoader = boot.edge-b-boot0;
    recoveryUserland = {
      inherit (userlandRecovery) brush coreutils applets;
    };
    inherit (userland)
      brush
      coreutils
      applets
      sed
      ;
    inherit
      kernel
      kernelD80
      kernelEdgeB
      kernelEdgeBRecovery
      dspFirmware
      d80Firmware
      dvf99CssFirmware
      wifiAdapter
      apps
      ;
    userlandD80 = {
      inherit (userlandD80) brush coreutils sed;
    };
    userlandEdgeB = {
      inherit (userlandEdgeB) brush coreutils sed;
    };
  };

  effs = lib.mapAttrs' (m: v: lib.nameValuePair "eff-${m}" v) image.effs;
  # Outputs in one directory, each under its own name.
  farm =
    name: paths:
    pkgs.linkFarm name (
      map (v: {
        name = v.name;
        path = v;
      }) paths
    );
  kernels = lib.mapAttrs' (m: v: lib.nameValuePair "kernel-${m}" v) (
    image.kernelImages // image.edgeB.kernelImages
  );
  edgeBPackages = lib.mapAttrs' (m: v: lib.nameValuePair "ota-${m}" v) image.edgeB.packages;
  edgeBRecoveries = lib.mapAttrs' (
    m: v: lib.nameValuePair "recovery-${m}" v
  ) image.edgeB.recoveryImages;
in
{
  packages = {
    inherit kernel;
    kernel-d80 = kernelD80;
    kernel-edge-b = kernelEdgeB;
    boot-d80 = image.d80.bootImage;
    recovery-d80 = image.d80.recoveryImage;
    rootfs-tree-d80 = image.d80.rootfsTree;
    rootfs-d80 = image.d80.rootfs;
    ota-d80 = image.d80.package;
    eff-d80 = image.d80.eff;
    rootfs-tree-edge-b = image.edgeB.rootfsTree;
    rootfs-edge-b = image.edgeB.rootfs;
    edge-b-migrate = image.edgeB.migrate;
    edge-b-loader = image.edgeB.loader;
    kernel-source = kernel.source;
    inherit (userland) brush coreutils sed;
    brush-d80 = userlandD80.brush;
    coreutils-d80 = userlandD80.coreutils;
    sed-d80 = userlandD80.sed;
    brush-edge-b = userlandEdgeB.brush;
    coreutils-edge-b = userlandEdgeB.coreutils;
    sed-edge-b = userlandEdgeB.sed;
    inherit (workspace)
      opendeskphone
      opendeskphone-d80
      opendeskphone-edge-b
      opendeskphone-early
      opendeskphone-recovery
      opendeskphone-edge-b-recovery
      opendeskphone-image
      odp-edge-b-migrate
      ;
    asterisk-modules = asterisk.modules;
    vinetic-dsp = vineticDsp;
    dvf99-css-firmware = dvf99CssFirmware;
    rootfs-tree = image.rootfsTree;
    inherit (image) rootfs;
    all = farm "opendeskphone-${workspace.version}" (
      lib.attrValues image.effs
      ++ [
        image.d80.eff
        wifiAdapter
      ]
      ++ lib.attrValues image.edgeB.packages
      ++ lib.attrValues image.edgeB.recoveryImages
      ++ [
        image.edgeB.migrate
        image.edgeB.loader
      ]
      ++ lib.attrValues smol
    );
    ci-cache-roots = farm "ci-cache-roots" (
      lib.attrValues image.effs ++ lib.attrValues smol ++ lib.attrValues boot
    );
    default = image.effs.d60;
    inherit web;
    wifi-adapter = wifiAdapter;
    test-inputs = testInputs;
  }
  // kernels
  // effs
  // edgeBPackages
  // edgeBRecoveries
  // boot
  // smol
  // lib.optionalAttrs (apps != null) { inherit apps; };

  # `tests` compares against the D40 and D60 stock firmware images
  # (vendor-firmware.nix), and runs the main role against Asterisk with
  # res_open_dpma (asterisk.nix).
  checks = {
    inherit (workspace) tests clippy;
    inherit kernel;
    kernel-d80 = kernelD80;
    kernel-edge-b = kernelEdgeB;
    inherit (userland) brush coreutils sed;
    # Each of the two firmware binaries is checked for the touch skin as it
    # is built: the one must not have it, and the other must
    # (workspace.nix).
    inherit (workspace) opendeskphone opendeskphone-d80;
    # The SIP core without std, as the bare-metal boards build it.
    sip-mipsel = pkgs.callPackage ./sip-mipsel.nix { inherit (workspace) src; };
    # The shared crates without odp-smol's, and one SIP user agent in
    # odp-smol (crate-graph.nix).
    crate-graph = pkgs.callPackage ./crate-graph.nix { };
    # The rootfs image under the kernel's JFFS2 driver, on simulated NAND.
    jffs2-mount = pkgs.callPackage ./jffs2-mount-test.nix {
      image = image.rootfs;
      tree = image.rootfsTree;
    };
  };

  devShell = pkgs.mkShell {
    packages = [
      rustToolchain
      pkgs.protobuf
      pkgs.buf
      pkgs.nodejs
      pkgs.pnpm
      pkgs.qemu
      pkgs.pkgsCross.arm-embedded.buildPackages.gcc
      pkgs.pkgsCross.arm-embedded.buildPackages.binutils
      pkgs.bc
      pkgs.bison
      pkgs.flex
      pkgs.perl
      pkgs.kmod
      pkgs.dtc
      pkgs.nixfmt
      pkgs.espflash
      pkgs.pkg-config
    ];
    # The opendeskphone-t38 tests against SpanDSP.
    buildInputs = [ pkgs.spandsp ];
  };
}
