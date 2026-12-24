# Everything the flake exports.  Each artifact is its own small derivation.
# A piece of one platform's firmware is named for the platform: bcmring
# (the D40 thru D70), d80, edge-b (the B10, B20, and B30), or t5x, e.g.,
# kernel-bcmring, kernel-d80, and kernel-edge-b.  A piece of one model's is
# named for the model, e.g., eff-d60.
#
# Every platform:
#   kernel-source          v7.3.10 with the ports applied, unbuilt (for editing)
#   web                    frontend bundle
#   apps                   built-in phone apps (.wasm)
#   opendeskphone-image    host tool: EFF, OTA, kernel image, rootfs
#   asterisk-modules       Asterisk with res_open_dpma, for the tests (x86-64)
#   all                    everything a release ships, in one directory:
#                          every EFF, the Edge B and VVX OTA packages, the
#                          T5x ROM, every smol-<model>, and the Wi-Fi
#                          adapter's firmware
#
# The D40 thru D70:
#   kernel-bcmring         zImage, DTBs, modules
#   kernel-<model>         boot image for the k0/k1 slot
#   opendeskphone-bcmring  the firmware binary (ARMv6, static)
#   brush-bcmring, coreutils-bcmring, sed-bcmring
#                          shell and utilities (ARMv6, static)
#   rootfs-tree-bcmring    the root file system as a directory
#   rootfs-bcmring         the JFFS2 image of it
#   eff-<model>            flashable image
#
# The D80:
#   kernel-d80             zImage, DTB, the two as one file, and modules
#   opendeskphone-d80      the firmware binary (ARMv7, static), with its
#                          touch skin
#   opendeskphone-recovery the recovery program and the boot ramdisk's init
#                          (ARMv7, static)
#   brush-d80, coreutils-d80, sed-d80
#                          shell and utilities (ARMv7, static)
#   rootfs-tree-d80        the root file system as a directory
#   rootfs-d80             the SquashFS image of it, for mmcblk0p5
#   boot-d80               the Android boot image, for mmcblk0p1: the
#                          kernel, with a ramdisk that offers a rescue shell
#                          on the serial ports and then mounts the root
#   recovery-d80           the recovery image, for mmcblk0p2: the same
#                          kernel, with the recovery for its ramdisk
#   ota-d80                the image as the Android OTA package (a zip,
#                          signed with the key in the repository) that its
#                          EFF carries
#   eff-d80                flashable image
#
# The Edge B series:
#   kernel-edge-b          zImage and DTBs
#   kernel-<model>         the uImage for kernel_a and kernel_b
#   opendeskphone-edge-b   the firmware binary (ARMv5TE, static)
#   opendeskphone-edge-b-recovery
#                          the recovery program (ARMv5TE, static)
#   odp-edge-b-migrate     the program that moves an Edge B from its stock
#                          firmware to the loader and the recovery system
#                          (ARMv5TE, static)
#   brush-edge-b, coreutils-edge-b, sed-edge-b
#                          shell and utilities (ARMv5TE, static)
#   dvf99-css-firmware     the CSS firmware of the DVF99 (dsp/dvf99-css):
#                          dvf99-css.elf
#   rootfs-tree-edge-b     the root file system as a directory
#   rootfs-edge-b          the SquashFS image of it, for rootfs_a and
#                          rootfs_b
#   boot0-edge-b           the loader (boot/edge-b-boot0): its ELF image and
#                          edge-b-boot0.bin, the image for NAND block 0
#   ota-<model>            the Open Desk Phone OTA package: kernel, root
#                          file system, recovery image, loader, and
#                          odp-edge-b-migrate
#   recovery-<model>       the recovery uImage, for the `recovery` partition
#                          or an XMODEM boot
#   recovery-edge-b        the recovery program that boot0-edge-b starts
#                          (boot/edge-b-recovery)
#   loader-edge-b          an OTA package of boot0-edge-b alone, for every
#                          model
#
# The Polycom VVX series:
#   kernel-vvx             zImage, DTBs, modules
#   kernel-<model>         the uImage for kernel_a and kernel_b
#   opendeskphone-vvx      the firmware binary (ARMv6, static), with the
#                          touch skin
#   opendeskphone-vvx-recovery
#                          the recovery program (ARMv6, static)
#   odp-vvx-ramboot        odp_vvx_ramboot.ko, the stock kernel's module
#                          that starts the loader from RAM
#   odp-vvx-migrate        the program that moves a VVX from its stock
#                          firmware to the recovery system (ARMv6, static),
#                          with odp-vvx-ramboot
#   rootfs-tree-<model>    the model's root file system as a directory,
#                          with opendeskphone-vvx, the D40 thru D70's shell
#                          and utilities, and the model's DSP image
#   rootfs-<model>         the SquashFS image of it, for rootfs_a and
#                          rootfs_b
#   boot0-<model>          the model's loader (boot/vvx-boot0): its ELF
#                          image and vvx-boot0.img, the boot image for
#                          `loader`
#   ota-<model>            the Open Desk Phone OTA package: loader, kernel,
#                          the kernels of the model's board variants, root
#                          file system, recovery image, and odp-vvx-migrate
#   recovery-<model>       the recovery uImage, for the `recovery` partition
#                          or an XMODEM boot
#   loader-<model>         an OTA package of boot0-<model> alone
#
# The Yealink T5x series, which takes the D80's firmware binary, shell, and
# utilities:
#   kernel-t5x             zImage, with odp-t5x-early in it, DTBs, modules
#   odp-t5x-early          `/init` of the kernel's initramfs (ARMv7, static)
#   stub-t5x               the code in front of the zImage (boot/t5x-stub): its
#                          ELF image and t5x-stub.bin
#   boot0-t5x              the loader for the place of stock's U-Boot
#                          (boot/t5x-boot0), which no ROM has: its ELF image
#                          and t5x-boot0.img
#   odp-t5x-install        the program in the ROM that installs the ROM from
#                          stock firmware (ARMv7, static)
#   rootfs-tree-t5x        the root file system as a directory
#   rootfs-t5x             the SquashFS image of it, for a bank's `odp`
#   rom-t5x                the .rom for every model, which stock firmware and
#                          Open Desk Phone install
#
# The Grandstream ATAs:
#   vinetic-dsp            the VINETIC-2ATA DSP firmware (dsp/vinetic):
#                          pram.bin and dram.bin
#   boot0-<model>          the loader (boot/ht5xx-boot0): its ELF
#   smol-<model>           odp-smol, the bare-metal firmware (smol/): its
#                          ELF images, and its update and install images
#
# The Wi-Fi adapter:
#   wifi-adapter           the ESP32-C3 adapter's firmware: ELF images, the
#                          app image the D40 thru D70 carry, and the flash
#                          image releases carry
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
  boardsT5x = lib.genAttrs [
    "t53"
    "t53c"
    "t53w"
    "t54"
    "t54w"
    "t57"
    "t57w"
  ] (model: "rk3308-yealink-${model}");
  # The Yealink T5x series kernel, one build for every model.  Wi-Fi,
  # Bluetooth, the touch screen, USB audio, and zram are modules.
  kernelT5x = pkgs.callPackage ./kernel.nix {
    kernelSrc = root + "/kernel";
    pname = "linux-t5x";
    defconfig = "t5x_defconfig";
    dtbTargets = lib.mapAttrsToList (_: dtb: "rockchip/${dtb}.dtb") boardsT5x;
    dtbs = "rockchip/rk3308-yealink-*.dtb";
    init = "${workspace.odp-t5x-early}/bin/odp-t5x-early";
    initramfsList = root + "/kernel/initramfs-t5x.list";
    boards = boardsT5x;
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
  # The Polycom VVX series' kernel: the D40 thru D70's configuration with
  # the VVX's display, LED, flash, and USB drivers built in.
  # The VVX's boot loader sets the kernel partitions' size, so the 2 MiB
  # limit does not apply.
  kernelVvx = pkgs.callPackage ./kernel.nix {
    kernelSrc = root + "/kernel";
    pname = "linux-vvx";
    configFragments = [ "vvx.config" ];
    dtbTargets = [
      "broadcom/bcm11186-poly-vvx101.dtb"
      "broadcom/bcm11186-poly-vvx150.dtb"
      "broadcom/bcm11186-poly-vvx201.dtb"
      "broadcom/bcm11186-poly-vvx250.dtb"
      "broadcom/bcm11186-poly-vvx250-swapped.dtb"
      "broadcom/bcm11186-poly-vvx300.dtb"
      "broadcom/bcm11186-poly-vvx301.dtb"
      "broadcom/bcm11186-poly-vvx310.dtb"
      "broadcom/bcm11186-poly-vvx311.dtb"
      "broadcom/bcm11186-poly-vvx350.dtb"
      "broadcom/bcm11186-poly-vvx350-swapped.dtb"
      "broadcom/bcm11186-poly-vvx400.dtb"
      "broadcom/bcm11186-poly-vvx401.dtb"
      "broadcom/bcm11186-poly-vvx410.dtb"
      "broadcom/bcm11186-poly-vvx411.dtb"
      "broadcom/bcm11186-poly-vvx450.dtb"
      "broadcom/bcm11186-poly-vvx450-swapped.dtb"
      "broadcom/bcm11186-poly-vvx500.dtb"
      "broadcom/bcm11186-poly-vvx500-fx03056.dtb"
      "broadcom/bcm11186-poly-vvx600.dtb"
    ];
    dtbs = "broadcom/*-poly-vvx*.dtb";
    boards = {
      vvx101 = "bcm11186-poly-vvx101";
      vvx150 = "bcm11186-poly-vvx150";
      vvx201 = "bcm11186-poly-vvx201";
      vvx250 = "bcm11186-poly-vvx250";
      vvx300 = "bcm11186-poly-vvx300";
      vvx301 = "bcm11186-poly-vvx301";
      vvx310 = "bcm11186-poly-vvx310";
      vvx311 = "bcm11186-poly-vvx311";
      vvx350 = "bcm11186-poly-vvx350";
      vvx400 = "bcm11186-poly-vvx400";
      vvx401 = "bcm11186-poly-vvx401";
      vvx410 = "bcm11186-poly-vvx410";
      vvx411 = "bcm11186-poly-vvx411";
      vvx450 = "bcm11186-poly-vvx450";
      vvx500 = "bcm11186-poly-vvx500";
      vvx600 = "bcm11186-poly-vvx600";
    };
    # The Wi-Fi driver's chain of modules
    depmod = true;
  };
  # The same kernel with the recovery in its initramfs, for the recovery
  # images.
  kernelVvxRecovery = kernelVvx.override {
    pname = "linux-vvx-recovery";
    init = "${workspace.opendeskphone-vvx-recovery}/bin/vvx-recovery";
    initramfsList = root + "/crates/opendeskphone-vvx-recovery/initramfs.list";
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
  # The vendors' stock images, downloaded when something needs one, and the
  # DSP firmware taken out of three of them.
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
    pnpmDepsHash = "sha256-X7rYB/92wwkmmDnb5vHI/zL5vTQnOS5oqBImnksiAu8=";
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
      opendeskphone-vvx
      odp-edge-b-migrate
      odp-vvx-migrate
      odp-t5x-install
      opendeskphone-recovery
      opendeskphone-image
      version
      ;
    opusTones = pkgs.callPackage ./tones.nix { };
    edgeBLoader = boot.boot0-edge-b;
    t5xStub = boot.stub-t5x;
    vvxLoaders = lib.mapAttrs (model: _: boot."boot0-${model}") image.vvx.models;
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
      kernelVvx
      kernelVvxRecovery
      kernelT5x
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
    image.kernelImages // image.edgeB.kernelImages // image.vvx.kernelImages
  );
  packages = lib.mapAttrs' (m: v: lib.nameValuePair "ota-${m}" v) (
    image.edgeB.packages // image.vvx.packages
  );
  recoveries = lib.mapAttrs' (m: v: lib.nameValuePair "recovery-${m}" v) (
    image.edgeB.recoveryImages // image.vvx.recoveryImages
  );
  vvxLoaderPackages = lib.mapAttrs' (m: v: lib.nameValuePair "loader-${m}" v) image.vvx.loaders;
  vvxRootfs =
    lib.mapAttrs' (m: v: lib.nameValuePair "rootfs-tree-${m}" v) image.vvx.rootfsTree
    // lib.mapAttrs' (m: v: lib.nameValuePair "rootfs-${m}" v) image.vvx.rootfs;
in
{
  packages = {
    kernel-bcmring = kernel;
    kernel-d80 = kernelD80;
    kernel-edge-b = kernelEdgeB;
    kernel-vvx = kernelVvx;
    kernel-t5x = kernelT5x;
    boot-d80 = image.d80.bootImage;
    recovery-d80 = image.d80.recoveryImage;
    rootfs-tree-d80 = image.d80.rootfsTree;
    rootfs-d80 = image.d80.rootfs;
    ota-d80 = image.d80.package;
    eff-d80 = image.d80.eff;
    rootfs-tree-edge-b = image.edgeB.rootfsTree;
    rootfs-edge-b = image.edgeB.rootfs;
    loader-edge-b = image.edgeB.loader;
    rootfs-tree-t5x = image.t5x.rootfsTree;
    rootfs-t5x = image.t5x.rootfs;
    rom-t5x = image.t5x.rom;
    kernel-source = kernel.source;
    brush-bcmring = userland.brush;
    coreutils-bcmring = userland.coreutils;
    sed-bcmring = userland.sed;
    brush-d80 = userlandD80.brush;
    coreutils-d80 = userlandD80.coreutils;
    sed-d80 = userlandD80.sed;
    brush-edge-b = userlandEdgeB.brush;
    coreutils-edge-b = userlandEdgeB.coreutils;
    sed-edge-b = userlandEdgeB.sed;
    opendeskphone-bcmring = workspace.opendeskphone;
    inherit (workspace)
      opendeskphone-d80
      opendeskphone-edge-b
      opendeskphone-early
      opendeskphone-recovery
      opendeskphone-edge-b-recovery
      opendeskphone-vvx
      opendeskphone-vvx-recovery
      opendeskphone-image
      odp-edge-b-migrate
      odp-vvx-migrate
      odp-vvx-ramboot
      odp-t5x-early
      odp-t5x-install
      ;
    asterisk-modules = asterisk.modules;
    vinetic-dsp = vineticDsp;
    dvf99-css-firmware = dvf99CssFirmware;
    rootfs-tree-bcmring = image.rootfsTree;
    rootfs-bcmring = image.rootfs;
    all = farm "opendeskphone-${workspace.version}" (
      lib.attrValues image.effs
      ++ [
        image.d80.eff
        image.t5x.rom
        wifiAdapter
      ]
      ++ lib.attrValues image.edgeB.packages
      ++ lib.attrValues image.vvx.packages
      ++ lib.attrValues smol
    );
    default = image.effs.d60;
    inherit web;
    wifi-adapter = wifiAdapter;
    test-inputs = testInputs;
  }
  // kernels
  // effs
  // packages
  // recoveries
  // vvxLoaderPackages
  // vvxRootfs
  // boot
  // smol
  // lib.optionalAttrs (apps != null) { inherit apps; };

  # `tests` compares against the D40 and D60 stock firmware images
  # (vendor-firmware.nix), and runs the main role against Asterisk with
  # res_open_dpma (asterisk.nix).
  # Each VVX model's OTA package: its loader, kernels, recovery image, root
  # file system and its size check, the DSP image that its device trees
  # name, migration program, and RAM-boot module.
  checks = lib.mapAttrs' (m: v: lib.nameValuePair "ota-${m}" v) image.vvx.packages // {
    inherit (workspace) tests clippy;
    kernel-bcmring = kernel;
    kernel-d80 = kernelD80;
    kernel-edge-b = kernelEdgeB;
    kernel-vvx = kernelVvx;
    kernel-t5x = kernelT5x;
    # The ROM checks the sizes of its root file system and kernel images.
    rom-t5x = image.t5x.rom;
    brush-bcmring = userland.brush;
    coreutils-bcmring = userland.coreutils;
    sed-bcmring = userland.sed;
    # Each of the three firmware binaries is checked for the touch skin as
    # it is built: the first must not have it, and the others must
    # (workspace.nix).
    opendeskphone-bcmring = workspace.opendeskphone;
    inherit (workspace) opendeskphone-vvx opendeskphone-d80;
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
