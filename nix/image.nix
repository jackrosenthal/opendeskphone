# Boot images, the root file system, and the per-model EFFs.  Every step is one
# call of the `opendeskphone-image` tool; the root file system's contents are
# listed here and laid out with plain installs.
#
# The D40 thru D70 share one root file system, a JFFS2 image for their NAND
# flash, and an EFF with an OTA container of the kernel and that image.  The
# D80 has its own (`d80` below): a SquashFS image for its eMMC, an Android
# boot image (the kernel, with a ramdisk that offers a rescue shell and then
# mounts the root), a recovery image (the same kernel with the recovery for
# its ramdisk), and an Android OTA package of the three, which is also what
# its EFF carries.  The Poly Edge B series (`edgeB` below) shares a SquashFS
# image for UBI, and each model has a kernel uImage, a recovery uImage, and
# an Open Desk Phone OTA package of the three, the loader, and the migration
# program.  The Polycom VVX series (`vvx` below) is built the same way, with
# the firmware binary, shell, and utilities of the D40 thru D70.  The
# Yealink T5x series (`t5x` below) has one SquashFS image and one `.rom`
# file for every model, with the firmware binary, shell, and utilities of
# the D80.
{
  lib,
  runCommand,
  fetchurl,
  squashfsTools,
  cpio,
  xz,
  opendeskphone-image,
  kernel,
  kernelD80,
  kernelEdgeB,
  kernelEdgeBRecovery, # kernelEdgeB with the recovery in its initramfs
  kernelVvx,
  kernelVvxRecovery, # kernelVvx with the recovery in its initramfs
  kernelT5x,
  opendeskphone,
  opendeskphone-d80,
  opendeskphone-edge-b,
  opendeskphone-vvx,
  odp-edge-b-migrate,
  edgeBLoader, # edge-b-boot0
  odp-vvx-migrate,
  vvxLoaders, # vvx-boot0, by model
  odp-t5x-install,
  t5xStub, # t5x-stub
  opendeskphone-recovery,
  recoveryUserland, # brush and a coreutils of few applets, for the D80's ramdisks
  d80Firmware,
  userlandD80, # brush, coreutils, and sed built for the D80
  userlandEdgeB, # the same for the Edge B series
  brush,
  coreutils,
  applets,
  sed,
  dspFirmware,
  dvf99CssFirmware,
  wifiAdapter,
  cacert,
  wireless-regdb,
  opusTones, # the ringtones and alarm tones in Opus, for the T5x
  apps ? null,
  version, # e.g., "3.4.4"
}:
let
  # Stock-style version string: 3_2_0.
  wireVersion = lib.replaceStrings [ "." ] [ "_" ] version;

  models = {
    d40 = {
      name = "D40";
      family = "old";
    };
    d45 = {
      name = "D45";
      family = "old";
    };
    d50 = {
      name = "D50";
      family = "old";
    };
    d70 = {
      name = "D70";
      family = "old";
    };
    d60 = {
      name = "D60";
      family = "new";
    };
    d62 = {
      name = "D62";
      family = "new";
    };
    d65 = {
      name = "D65";
      family = "new";
    };
  };

  # zImage + the model's DTB, padded, header-patched for boot2 (load address
  # 0x02000000).  The tool fails when the result does not fit the 2 MiB
  # k0/k1 slot.
  kernelImage =
    model: info:
    runCommand "kernel-${model}-${version}" { nativeBuildInputs = [ opendeskphone-image ]; } ''
      mkdir -p $out
      opendeskphone-image kernel-image \
        --model ${model} \
        --zimage ${kernel}/zImage \
        --dtb ${kernel}/dtbs/${kernel.boards.${model}}.dtb \
        --load 0x02000000 \
        --out $out/kernel.bin
    '';

  # A root file system tree: the firmware binary, the shell and the
  # utilities, a kernel's modules, the apps, and the sounds.  `firmware`
  # is the commands that put the family's firmware files under
  # $out/lib/firmware.
  tree =
    {
      name,
      dphone,
      kernel,
      firmware,
      brush,
      coreutils,
      sed,
      # The ELF header's flags word of every program: the ABI version, and
      # whether floating point values are passed in the floating point
      # unit's registers.
      elfFlags,
      # The directories of the alarm tones and the ringtones, and the
      # tones' suffix.
      alarmTones ? ../assets/alarm-tones,
      ringtones ? ../assets/ringtones,
      toneSuffix ? "wav",
    }:
    runCommand name { } ''
    mkdir -p $out/{bin,sbin,etc/opendeskphone,lib/firmware,usr/share/opendeskphone/apps}
    mkdir -p $out/{dev,proc,sys,tmp,run,var,nvdata,root}

    install -m 0755 ${dphone}/bin/dphone $out/sbin/init
    ln -s ../sbin/init $out/bin/dphone
    # System commands `dphone` provides under its own name.
    for c in mount umount insmod rmmod lsmod modprobe reboot poweroff halt dmesg ps; do
      ln -s ../sbin/init $out/bin/$c
    done

    install -m 0755 ${brush}/bin/brush $out/bin/brush
    ln -s brush $out/bin/sh
    install -m 0755 ${coreutils}/bin/coreutils $out/bin/coreutils
    for a in ${lib.escapeShellArgs applets}; do
      ln -s coreutils $out/bin/$a
    done
    ln -s test "$out/bin/["
    install -m 0755 ${sed}/bin/sed $out/bin/sed

    cp -r ${kernel}/lib/modules $out/lib/modules

    ${firmware}

    ${lib.optionalString (
      apps != null
    ) "cp -r ${apps}/. $out/usr/share/opendeskphone/apps/ && chmod -R u+w $out/usr/share/opendeskphone/apps"}

    # The alarm clock's tones, with their notice and license, which must go
    # wherever the tones go (assets/alarm-tones/NOTICE).
    install -d $out/usr/share/opendeskphone/alarm-tones
    install -m 0644 ${alarmTones}/*.${toneSuffix} ${alarmTones}/NOTICE \
      ${alarmTones}/LICENSE-Apache-2.0.txt $out/usr/share/opendeskphone/alarm-tones/

    # The built-in ringtones, likewise.
    install -d $out/usr/share/opendeskphone/ringtones
    install -m 0644 ${ringtones}/*.${toneSuffix} ${ringtones}/NOTICE \
      ${ringtones}/LICENSE-Apache-2.0.txt $out/usr/share/opendeskphone/ringtones/

    # The base trust bundle (Mozilla's certificate authorities for TLS
    # servers), at the path stock keeps its own.  `dphone` builds
    # `/nvdata/certs/certs.crt` from it and the provisioned certificates.
    # This is nixpkgs' plain PEM bundle, the kind stock ships;
    # `ca-bundle.crt` repeats each certificate as an OpenSSL
    # `TRUSTED CERTIFICATE` block, which rustls does not read, and adds the
    # authorities for e-mail only.
    install -D -m 0644 ${cacert}/etc/ssl/certs/ca-no-trust-rules-bundle.crt $out/usr/share/ssl/certs/cacert.pem
    grep -q -e '-----BEGIN CERTIFICATE-----' $out/usr/share/ssl/certs/cacert.pem
    ! grep -q -e '-----BEGIN TRUSTED CERTIFICATE-----' $out/usr/share/ssl/certs/cacert.pem

    printf 'root:x:0:0:root:/nvdata/root:/bin/brush\n' > $out/etc/passwd
    printf 'root:x:0:\ntty:x:5:\n' > $out/etc/group
    printf '/bin/brush\n/bin/sh\n' > $out/etc/shells
    # The interactive shells' defaults: the prompt, aliases, and the tab
    # completion of `dphone`.
    install -m 0644 ${./rootfs/etc/bash.bashrc} $out/etc/bash.bashrc
    # The operating system's name and version, as os-release(5) has them:
    # the file under /usr/lib, and /etc/os-release a relative link to it.
    mkdir -p $out/usr/lib
    printf '%s\n' \
      'NAME="Open Desk Phone"' \
      'ID=opendeskphone' \
      'VERSION_ID=${version}' \
      'PRETTY_NAME="Open Desk Phone ${version}"' \
      > $out/usr/lib/os-release
    ln -s ../usr/lib/os-release $out/etc/os-release

    # What the kernel starts must be there and must be a program for the
    # phone: a root without it boots to "No working init found", and only
    # a phone would say so.  /sbin/init, and the shell the kernel falls
    # back to, each a nonempty executable ELF file: 32-bit, little-endian,
    # for ARM (machine 40).
    for program in sbin/init bin/sh; do
      file=$(realpath -e $out/$program)
      case $file in $out/*) ;; *) echo "$program leads out of the root: $file" >&2; exit 1 ;; esac
      test -s "$file" -a -x "$file"
      test "$(od -An -tx1 -N6 "$file" | tr -d ' \n')" = 7f454c460101
      test "$(od -An -tu2 -j18 -N2 "$file" | tr -d ' \n')" = 40
    done
    # Every program is built for this family's processor: an image must
    # not mix the two.
    for program in sbin/init bin/brush bin/coreutils bin/sed; do
      test "$(od -An -tx4 -j36 -N4 $out/$program | tr -d ' \n')" = ${elfFlags}
    done
  '';

  # The root file system tree of the D40 thru D70.  It is the same for
  # every one of them: both DSP firmware variants are present, each in its
  # family's directory, and the init role points the kernel's firmware
  # loader at the right one.  The Wi-Fi adapter's app image is what `dphone`
  # keeps an adapter on (crates/opendeskphone-net/src/espwifi.rs).
  rootfsTree = tree {
    name = "opendeskphone-rootfs-tree-${version}";
    dphone = opendeskphone;
    inherit
      kernel
      brush
      coreutils
      sed
      ;
    # EABI version 5, soft-float.
    elfFlags = "05000200";
    firmware = ''
      install -D -m 0644 ${dspFirmware.old} $out/lib/firmware/old-family/dspapp1107_lcc.bin
      install -D -m 0644 ${dspFirmware.new} $out/lib/firmware/new-family/dspapp1107_lcc.bin
      install -D -m 0644 ${wifiAdapter}/opendeskphone-wifi-adapter.bin \
        $out/lib/firmware/opendeskphone/wifi-adapter-esp32c3.bin
    '';
  };

  # JFFS2 image of the tree: little-endian, 128 KiB erase blocks, all files
  # owned by root.
  rootfs = runCommand "opendeskphone-rootfs-${version}.jffs2" { nativeBuildInputs = [ opendeskphone-image ]; } ''
    opendeskphone-image jffs2 build ${rootfsTree} $out \
      --mtime 0 \
      --node dev/console:c:5:1:600 \
      --node dev/null:c:1:3:666
  '';

  eff =
    model: info:
    runCommand "${wireVersion}_${info.name}_firmware.eff" { nativeBuildInputs = [ opendeskphone-image ]; } ''
      opendeskphone-image image build \
        --model ${info.name} \
        --version ${wireVersion} \
        --kernel ${kernelImage model info}/kernel.bin \
        --rootfs-image ${rootfs} \
        --mtime 0 \
        --out $out
    '';

  # The D80.  Its eMMC keeps the stock partitions (the table is in
  # crates/opendeskphone-image/src/d80.rs): the boot image goes to the
  # first, the recovery image to the second, the root file system to the
  # stock `/system`, and nvdata is the stock `/cache`.  `/data` is left as
  # it is.
  d80 = rec {
    # The firmware binary, the shell, and the utilities built for the
    # D80, its kernel's modules, and the firmware files its kernel loads,
    # under the names the mainline drivers ask for
    # (docs/src/content/docs/dev-guide/kernel.md).
    rootfsTree = tree {
      name = "opendeskphone-d80-rootfs-tree-${version}";
      dphone = opendeskphone-d80;
      kernel = kernelD80;
      inherit (userlandD80) brush coreutils sed;
      # EABI version 5, hard-float.
      elfFlags = "05000400";
      firmware = ''
        install -D -m 0644 ${d80Firmware.zl38040} $out/lib/firmware/zl38040.fw
        install -D -m 0644 ${d80Firmware.wifi} $out/lib/firmware/brcm/brcmfmac43430a0-sdio.bin
        install -D -m 0644 ${d80Firmware.wifiNvram} $out/lib/firmware/brcm/brcmfmac43430a0-sdio.txt
        install -D -m 0644 ${d80Firmware.bluetooth} $out/lib/firmware/brcm/BCM4343A0.hcd
        install -D -m 0644 -t $out/lib/firmware ${wireless-regdb}/lib/firmware/regulatory.db{,.p7s}
      '';
    };

    # SquashFS image of the tree, as the kernel mounts it read-only from
    # mmcblk0p5 (`root=` in kernel/configs/d80_defconfig): every file owned
    # by root, every time zero.  It needs no device nodes: the kernel
    # mounts devtmpfs on /dev before it starts init.
    rootfs = runCommand "opendeskphone-d80-rootfs-${version}.squashfs" { nativeBuildInputs = [ squashfsTools ]; } ''
      # mksquashfs takes its times from the options, and refuses both.
      unset SOURCE_DATE_EPOCH
      mksquashfs ${rootfsTree} $out -all-root -noappend -no-xattrs -no-progress \
        -comp xz -b 131072 -mkfs-time 0 -all-time 0
    '';

    # A ramdisk for the D80's kernel: `init` as `/init`, and for its root
    # shell on a serial port the shell and a few utilities.  `/init` is
    # also each of `links` in /bin, which it runs as when started so.  The
    # program mounts `/dev` itself, so the archive needs no device nodes.
    # Every file is owned by root and dated zero, and the archive is
    # compressed as the kernel unpacks it (XZ with a CRC-32).
    ramdiskTree =
      {
        name,
        init,
        links,
        dirs,
      }:
      runCommand "opendeskphone-d80-${name}-tree-${version}" { } ''
        mkdir -p $out/{bin,dev,proc,sys,tmp,etc,${lib.concatStringsSep "," dirs}}
        install -m 0755 ${init} $out/init
        for a in ${lib.escapeShellArgs links}; do
          ln -s ../init $out/bin/$a
        done
        install -m 0755 ${recoveryUserland.brush}/bin/brush $out/bin/brush
        ln -s brush $out/bin/sh
        install -m 0755 ${recoveryUserland.coreutils}/bin/coreutils $out/bin/coreutils
        for a in ${lib.escapeShellArgs recoveryUserland.applets}; do
          ln -s coreutils $out/bin/$a
        done
        printf 'root:x:0:0:root:/tmp:/bin/sh\n' > $out/etc/passwd
        printf 'root:x:0:\n' > $out/etc/group
        # Programs for the D80's processor, as in its root file system.
        for program in init bin/brush bin/coreutils; do
          test "$(od -An -tx1 -N6 $out/$program | tr -d ' \n')" = 7f454c460101
          test "$(od -An -tx4 -j36 -N4 $out/$program | tr -d ' \n')" = 05000400
        done
      '';
    ramdisk =
      name: tree:
      runCommand "opendeskphone-d80-${name}-${version}.cpio.xz"
        {
          nativeBuildInputs = [
            cpio
            xz
          ];
        }
        ''
          cp -r ${tree} tree
          chmod -R u+w tree
          cd tree
          find . -exec touch -h -d @0 {} +
          find . -mindepth 1 -print0 | LC_ALL=C sort -z \
            | cpio --null --create --format=newc --owner=0:0 --reproducible --quiet \
            | xz --check=crc32 --lzma2=dict=1MiB -9e --threads=1 > $out
        '';

    # The boot image's ramdisk (`boot-init` of crates/opendeskphone-recovery):
    # for one second it listens on the debug console and the EHS port for
    # Ctrl-R, and runs a root shell on the port that sent it; then it mounts
    # the root file system named by `root=` on /root and runs its init.
    bootTree = ramdiskTree {
      name = "boot";
      init = "${opendeskphone-recovery}/bin/boot-init";
      links = [
        "reboot"
        "mount"
        "umount"
      ];
      dirs = [ "root" ];
    };
    bootRamdisk = ramdisk "boot" bootTree;

    # The Android boot image for mmcblk0p1: the kernel with its devicetree
    # after it, and the boot ramdisk, whose `/init` the kernel runs in place
    # of mounting the root file system.  The tool fails when the result does
    # not fit the 8 MiB partition.
    bootImage = runCommand "boot-d80-${version}.img" { nativeBuildInputs = [ opendeskphone-image ]; } ''
      opendeskphone-image d80 boot-image \
        --kernel ${kernelD80}/zImage-dtb \
        --ramdisk ${bootRamdisk} \
        --cmdline "$(sed -n 's/^CONFIG_CMDLINE="\(.*\)"$/\1/p' ${kernelD80}/config)" \
        --out $out
    '';

    # The recovery's ramdisk: the recovery program as `/init`
    # (crates/opendeskphone-recovery), which restarts the phone under the
    # name `reboot`.
    recoveryTree = ramdiskTree {
      name = "recovery";
      init = "${opendeskphone-recovery}/bin/recovery";
      links = [ "reboot" ];
      dirs = [ "cache" ];
    };
    recoveryRamdisk = ramdisk "recovery" recoveryTree;

    # The recovery image for mmcblk0p2: the same kernel, with the recovery
    # for its ramdisk.  The kernel runs a ramdisk's `/init` before it looks
    # at `root=`, so the command line is the boot image's.  The tool fails
    # when the result does not fit the 8 MiB partition.
    recoveryImage = runCommand "recovery-d80-${version}.img" { nativeBuildInputs = [ opendeskphone-image ]; } ''
      opendeskphone-image d80 boot-image \
        --kernel ${kernelD80}/zImage-dtb \
        --ramdisk ${recoveryRamdisk} \
        --cmdline "$(sed -n 's/^CONFIG_CMDLINE="\(.*\)"$/\1/p' ${kernelD80}/config)" \
        --out $out
    '';

    # The Android OTA package that writes the boot image and the root file
    # system; this is what a recovery installs.  It also carries the
    # recovery image, which `dphone` writes before restarting into the
    # recovery.  It is signed with the tool's default key from `keys` in
    # this repository, which is not a secret.
    package = runCommand "${wireVersion}_D80_firmware.zip" { nativeBuildInputs = [ opendeskphone-image ]; } ''
      opendeskphone-image d80 package \
        --boot ${bootImage} \
        --recovery ${recoveryImage} \
        --rootfs ${rootfs} \
        --update-binary ${d80Firmware.updateBinary} \
        --version ${wireVersion} \
        --out $out
    '';

    # The package in the stock envelope, followed by the image's
    # signature, which the stock updater verifies before handing the
    # package to the recovery.  Signed with the same default key as the
    # package.
    eff = runCommand "${wireVersion}_D80_firmware.eff" { nativeBuildInputs = [ opendeskphone-image ]; } ''
      opendeskphone-image eff pack ${package} $out --model D80 --version ${wireVersion}
    '';
  };

  # The Poly Edge B10, B20, and B30.  The loader boots a kernel uImage from
  # `kernel_a` or `kernel_b`, and the kernel mounts the root file system
  # from the UBI volume `rootfs_a` or `rootfs_b` through ubiblock.  Each
  # model's Open Desk Phone OTA package installs both into the slot that is
  # not running, its recovery image into `recovery`, and the loader.  The
  # package also carries the program that moves a phone from its stock
  # firmware to the loader and the recovery system, which the installer runs
  # on the phone.
  edgeB = rec {
    models = {
      b10 = "B10";
      b20 = "B20";
      b30 = "B30";
    };

    # One root file system for every model.
    rootfsTree = tree {
      name = "opendeskphone-edge-b-rootfs-tree-${version}";
      dphone = opendeskphone-edge-b;
      kernel = kernelEdgeB;
      inherit (userlandEdgeB) brush coreutils sed;
      # EABI version 5, soft-float.
      elfFlags = "05000200";
      firmware = ''
        install -D -m 0644 ${dvf99CssFirmware}/dvf99-css.elf $out/lib/firmware/dvf99-css.elf
      '';
    };

    # SquashFS image of the tree, as the D80's, and the kernel's devtmpfs
    # likewise stands in for device nodes.  The build fails when the image
    # does not fit a root file system volume: 331 LEBs of 126,976 bytes.
    rootfs =
      runCommand "opendeskphone-edge-b-rootfs-${version}.squashfs"
        { nativeBuildInputs = [ squashfsTools ]; }
        ''
          unset SOURCE_DATE_EPOCH
          mksquashfs ${rootfsTree} $out -all-root -noappend -no-xattrs -no-progress \
            -comp zstd -Xcompression-level 22 -b 131072 -mkfs-time 0 -all-time 0
          size=$(stat -c %s $out)
          max=$((331 * 126976))
          if [ "$size" -gt "$max" ]; then
            echo "the root file system is $size bytes; a volume holds $max" >&2
            exit 1
          fi
        '';

    # The zImage of `kernel` with the model's DTB appended, as a uImage,
    # named `name`.  The tool fails when the image does not fit a kernel
    # partition.
    uImages =
      kernel: name:
      lib.mapAttrs (
        model: modelName:
        runCommand (name model modelName) { nativeBuildInputs = [ opendeskphone-image ]; } ''
          opendeskphone-image edge-b kernel-image \
            --model ${modelName} \
            --version ${version} \
            --zimage ${kernel}/zImage \
            --dtb ${kernel}/dtbs/${kernel.boards."edge-${model}"}.dtb \
            --out $out
        ''
      ) models;
    kernelImages = uImages kernelEdgeB (model: _: "kernel-${model}-${version}.uimage");
    # The recovery image, for the `recovery` partition or an XMODEM boot.
    recoveryImages = uImages kernelEdgeBRecovery (model: _: "recovery-${model}-${version}.uimage");

    packages = lib.mapAttrs (
      model: name:
      runCommand "${wireVersion}_${name}_firmware.zip" { nativeBuildInputs = [ opendeskphone-image ]; } ''
        opendeskphone-image package \
          --model ${name} \
          --version ${version} \
          --image kernel.uimage partition:kernel:slotted ${kernelImages.${model}} \
          --image rootfs.squashfs volume:rootfs:slotted ${rootfs} \
          --image recovery.uimage partition:recovery ${recoveryImages.${model}} \
          --image edge-b-boot0.bin loader ${edgeBLoader}/edge-b-boot0.bin \
          --image odp-edge-b-migrate migration-program ${odp-edge-b-migrate}/bin/odp-edge-b-migrate \
          --out $out
      ''
    ) models;

    # A package of the loader alone, for loader development.
    loader =
      runCommand "${wireVersion}_EDGE_B_loader.zip" { nativeBuildInputs = [ opendeskphone-image ]; }
        ''
          opendeskphone-image package \
            ${lib.concatMapStringsSep " " (name: "--model ${name}") (lib.attrValues models)} \
            --version ${version} \
            --image edge-b-boot0.bin loader ${edgeBLoader}/edge-b-boot0.bin \
            --out $out
        '';
  };

  # The Polycom VVX series.  The loader boots as the Edge
  # B's does, from `kernel_a`, `kernel_b`, or `recovery`, and the kernel
  # mounts `rootfs_a` or `rootfs_b` through ubiblock.  The package's loader
  # goes first: over stock, the updater writes the loader before any slot.
  vvx = rec {
    models = {
      vvx101 = "VVX101";
      vvx150 = "VVX150";
      vvx201 = "VVX201";
      vvx250 = "VVX250";
      vvx300 = "VVX300";
      vvx301 = "VVX301";
      vvx310 = "VVX310";
      vvx311 = "VVX311";
      vvx350 = "VVX350";
      vvx400 = "VVX400";
      vvx401 = "VVX401";
      vvx410 = "VVX410";
      vvx411 = "VVX411";
      vvx450 = "VVX450";
      vvx500 = "VVX500";
      vvx600 = "VVX600";
    };

    # Each model's board variants, by the suffix of their device trees'
    # names.  A variant's kernel image goes into the model's package, and
    # the updater installs the image on those boards in place of
    # `kernel.uimage`.  `swapped`: the boards with Speaker and Headset
    # swapped.  `fx03056`: the VVX 500's boards with the VVX 400's panel.
    variants = {
      vvx250 = [ "swapped" ];
      vvx350 = [ "swapped" ];
      vvx450 = [ "swapped" ];
      vvx500 = [ "fx03056" ];
    };

    # The Wi-Fi dongle of the VVX 250, 350, 401, 411, and 450, an RTL8821AU.
    rtw8821aFirmware = fetchurl {
      url = "https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/rtw88/rtw8821a_fw.bin?h=20261124";
      name = "rtw8821a_fw.bin";
      hash = "sha256-RpPs5lUETZb4G9Pz6NsU3DUrSTIZxP0KdXiKb72erDw=";
    };

    # The VVX 600's Bluetooth controller, a CC256x or a WL127x: hci_ll
    # loads the file that the controller's version names.
    tiBluetoothFirmware = [
      (fetchurl {
        url = "https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/ti-connectivity/TIInit_6.6.15.bts?h=20261124";
        name = "TIInit_6.6.15.bts";
        hash = "sha256-+hAX3hk/5inF/dgDessli8EIO9QsbEWemrc9N/L10KE=";
      })
      (fetchurl {
        url = "https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/ti-connectivity/TIInit_7.2.31.bts?h=20261124";
        name = "TIInit_7.2.31.bts";
        hash = "sha256-k3EeEe7+g1c5wArV0GYr8wBqM12bpW7C2SX1AM3Htec=";
      })
    ];

    # A root file system for each DSP image, with the D40 thru D70's shell
    # and utilities, and the image as the firmware that the device trees of
    # the models that run the image name.  The image's Opus image, if it
    # has one, goes beside it.
    rootfsTrees = lib.mapAttrs (
      image: dsp:
      let
        opus = dspFirmware.vvxOpusImages.${image} or null;
      in
      tree {
        name = "opendeskphone-vvx-${image}-rootfs-tree-${version}";
        dphone = opendeskphone-vvx;
        kernel = kernelVvx;
        inherit brush coreutils sed;
        # EABI version 5, soft-float.
        elfFlags = "05000200";
        firmware = ''
          install -D -m 0644 ${dsp} $out/lib/firmware/polycom-vpm-${image}.bin
          ${lib.optionalString (opus != null) ''
            install -D -m 0644 ${dspFirmware.vvxOpus.${opus}} $out/lib/firmware/polycom-vpm-${opus}.bin
          ''}
          install -D -m 0644 ${rtw8821aFirmware} $out/lib/firmware/rtw88/rtw8821a_fw.bin
          ${lib.concatMapStrings (f: ''
            install -D -m 0644 ${f} $out/lib/firmware/ti-connectivity/${f.name}
          '') tiBluetoothFirmware}
          install -D -m 0644 -t $out/lib/firmware ${wireless-regdb}/lib/firmware/regulatory.db{,.p7s}
        '';
      }
    ) dspFirmware.vvx;

    # As the Edge B's.  Each model's package checks that the image fits
    # the model's root file system volume.
    rootfses = lib.mapAttrs (
      image: tree:
      runCommand "opendeskphone-vvx-${image}-rootfs-${version}.squashfs"
        { nativeBuildInputs = [ squashfsTools ]; }
        ''
          unset SOURCE_DATE_EPOCH
          mksquashfs ${tree} $out -all-root -noappend -no-xattrs -no-progress \
            -comp zstd -Xcompression-level 22 -b 131072 -mkfs-time 0 -all-time 0
        ''
    ) rootfsTrees;

    # By model.
    rootfsTree = lib.mapAttrs (model: _: rootfsTrees.${dspFirmware.vvxImages.${model}}) models;
    rootfs = lib.mapAttrs (model: _: rootfses.${dspFirmware.vvxImages.${model}}) models;

    # A root file system volume's LEBs of 126,976 bytes: 372 in the 128 MiB
    # of flash of the VVX 101, 150, and 201, and 512 in the others' 256 MiB.
    rootLebs =
      model:
      if
        lib.elem model [
          "vvx101"
          "vvx150"
          "vvx201"
        ]
      then
        372
      else
        512;

    # The tool fails when the image does not fit its partition.
    uImage =
      kernel: flags: name: model: dtb:
      runCommand name { nativeBuildInputs = [ opendeskphone-image ]; } ''
        opendeskphone-image vvx kernel-image ${flags} \
          --model ${models.${model}} \
          --version ${version} \
          --zimage ${kernel}/zImage \
          --dtb ${kernel}/dtbs/${dtb}.dtb \
          --out $out
      '';
    uImages =
      kernel: flags: name:
      lib.mapAttrs (model: _: uImage kernel flags (name model) model kernel.boards.${model}) models;
    kernelImages = uImages kernelVvx "" (model: "kernel-${model}-${version}.uimage");
    recoveryImages = uImages kernelVvxRecovery "--recovery" (
      model: "recovery-${model}-${version}.uimage"
    );
    # By model, then by variant.
    variantKernelImages = lib.mapAttrs (
      model: _:
      lib.genAttrs (variants.${model} or [ ]) (
        variant:
        uImage kernelVvx "" "kernel-${model}-${variant}-${version}.uimage" model
          "${kernelVvx.boards.${model}}-${variant}"
      )
    ) models;
    variantImageArgs =
      model:
      lib.concatStringsSep " " (
        lib.mapAttrsToList (
          variant: image: "--image kernel-${variant}.uimage partition:kernel:slotted@${variant} ${image}"
        ) variantKernelImages.${model}
      );

    packages = lib.mapAttrs (
      model: name:
      runCommand "${wireVersion}_${name}_firmware.zip" { nativeBuildInputs = [ opendeskphone-image ]; } ''
        size=$(stat -c %s ${rootfs.${model}})
        max=$((${toString (rootLebs model)} * 126976))
        if [ "$size" -gt "$max" ]; then
          echo "the root file system is $size bytes; a volume of the ${name} holds $max" >&2
          exit 1
        fi
        for dtb in ${kernelVvx}/dtbs/${kernelVvx.boards.${model}}{,-*}.dtb; do
          [ -e "$dtb" ] || continue
          if ! grep -aq polycom-vpm-${dspFirmware.vvxImages.${model}}.bin "$dtb"; then
            echo "$dtb names no polycom-vpm-${dspFirmware.vvxImages.${model}}.bin" >&2
            exit 1
          fi
        done
        opendeskphone-image package \
          --model ${name} \
          --version ${version} \
          --image vvx-boot0.img loader ${vvxLoaders.${model}}/vvx-boot0.img \
          --image kernel.uimage partition:kernel:slotted ${kernelImages.${model}} \
          ${variantImageArgs model} \
          --image rootfs.squashfs volume:rootfs:slotted ${rootfs.${model}} \
          --image recovery.uimage partition:recovery ${recoveryImages.${model}} \
          --image odp-vvx-migrate migration-program ${odp-vvx-migrate}/bin/odp-vvx-migrate \
          --out $out
      ''
    ) models;

    # A package of the model's loader alone.
    loaders = lib.mapAttrs (
      model: name:
      runCommand "${wireVersion}_${name}_loader.zip" { nativeBuildInputs = [ opendeskphone-image ]; } ''
        opendeskphone-image package \
          --model ${name} \
          --version ${version} \
          --image vvx-boot0.img loader ${vvxLoaders.${model}}/vvx-boot0.img \
          --out $out
      ''
    ) models;
  };

  # The Yealink T5x series.  The stock boot loader starts the kernel, whose
  # initramfs mounts the root file system from the bank's UBI volume `odp`.
  # The phone assembles the bank's uImage from the ROM's entry stub and
  # zImage, and the device tree of its model.
  t5x = rec {
    # Wi-Fi and Bluetooth firmware from linux-firmware, at the paths there,
    # and its licenses.  odp-t5x-install copies the rest, which may not be
    # redistributed, from the phone's stock firmware to /config.  Files there
    # win over these, of which the board, patch, and settings files are for a
    # phone whose /config was erased.
    linuxFirmware =
      path: hash:
      fetchurl {
        url = "https://git.kernel.org/pub/scm/linux/kernel/git/firmware/linux-firmware.git/plain/${path}?h=20261124";
        name = baseNameOf path;
        inherit hash;
      };
    wirelessFirmware = lib.mapAttrs linuxFirmware {
      # Not board-2.bin, which ath10k prefers to stock's board.bin.
      "ath10k/QCA9377/hw1.0/board.bin" = "sha256-En012C7bRiePMMRIy8pmTXVf8NX+1XtkmVnNvEIIx2g=";
      "ath10k/QCA9377/hw1.0/firmware-sdio-5.bin" = "sha256-AXtK5721gh7LQ5+/ltGYQhpXkmkY8lE9tfvW2cAd6+Y=";
      "mediatek/mt7601u.bin" = "sha256-RRGx2EDiKuor9f3KQZyRwNlMv7KRuaxPi+bZEA0acEY=";
      "qca/nvm_00230302.bin" = "sha256-OppHIgZdpnHCets6jqpsk99Hh93eSQsKL5ksx80ZzCs=";
      "qca/rampatch_00230302.bin" = "sha256-8PgAO4+P0ZILo003BZ6dHQH6/qG4qUna64LTpygp7I0=";
      "rtl_bt/rtl8821cs_fw.bin" = "sha256-O6ou6qQ8lZBUaHpndx50Nec7L/Pnnft2USHYt9xxk5E=";
      "rtw88/rtw8821c_fw.bin" = "sha256-LvQJvEGFSfzylAYd0Mrh/CL9naebYFJJULJd4Ycy8/A=";
    }
    // {
      # A symbolic link there.
      "rtl_bt/rtl8821cs_config.bin" =
        linuxFirmware "rtl_bt/rtl8761b_config.bin" "sha256-bd6xXyNYgFPgDLCNJViL18+Y1g+pPZR47870roBkp6w=";
    };
    wirelessLicenses = lib.mapAttrs linuxFirmware {
      "LICENSES/LICENCE.ralink_a_mediatek_company_firmware" = "sha256-hWg1K1fzV0+dWydTzbfG5esreegvu5ybplZpR0Z+9Qg=";
      "LICENSES/LICENCE.rtlwifi_firmware.txt" = "sha256-phNRZltPJk9sYxNk+FuQfY+PQfizaVM+9AIXZfnzti4=";
      "LICENSES/LICENSE.QualcommAtheros_ath10k" = "sha256-M3pVECE417qhQ+5KTGyRaT4BE/7ONdOAsqEhCejCOz8=";
      "LICENSES/NOTICE.qca" = "sha256-YAJ24JksjlqFMA1gX7LbYTL/zyoh3c/Q6FZqGeD0kcM=";
      "ath10k/QCA9377/hw1.0/notice_ath10k_firmware-sdio-5.txt" = "sha256-f+8n8zyV7WgMIYCe2s3ZBzbtPJA+bCJOty+UfDXphWw=";
    };

    rootfsTree = tree {
      name = "opendeskphone-t5x-rootfs-tree-${version}";
      dphone = opendeskphone-d80;
      kernel = kernelT5x;
      inherit (userlandD80) brush coreutils sed;
      # EABI version 5, hard-float.
      elfFlags = "05000400";
      # Stock firmware holds the whole ROM in RAM while it installs it.
      alarmTones = "${opusTones}/alarm-tones";
      ringtones = "${opusTones}/ringtones";
      toneSuffix = "opus";
      firmware = ''
        ${lib.concatStrings (
          lib.mapAttrsToList (path: file: ''
            install -D -m 0644 ${file} $out/lib/firmware/${path}
          '') wirelessFirmware
        )}
        # The mount point of stock's configuration volume.
        mkdir $out/config
        ${lib.concatStrings (
          lib.mapAttrsToList (path: file: ''
            install -D -m 0644 ${file} $out/usr/share/licenses/linux-firmware/${baseNameOf path}
          '') wirelessLicenses
        )}
        install -D -m 0644 -t $out/lib/firmware ${wireless-regdb}/lib/firmware/regulatory.db{,.p7s}
      '';
    };

    # As the Edge B's.  The ROM's build checks the size.
    rootfs =
      runCommand "opendeskphone-t5x-rootfs-${version}.squashfs" { nativeBuildInputs = [ squashfsTools ]; }
        ''
          unset SOURCE_DATE_EPOCH
          mksquashfs ${rootfsTree} $out -all-root -noappend -no-xattrs -no-progress \
            -comp zstd -Xcompression-level 22 -b 131072 -mkfs-time 0 -all-time 0
        '';

    dtbs = lib.concatStringsSep " " (
      lib.mapAttrsToList (board: dtb: "--dtb ${board}=${kernelT5x}/dtbs/${dtb}.dtb") kernelT5x.boards
    );
    rom =
      runCommand "${wireVersion}_T5X_firmware.rom" { nativeBuildInputs = [ opendeskphone-image ]; }
        ''
          opendeskphone-image t5x rom \
            --version ${version} \
            --tool ${odp-t5x-install}/bin/odp-t5x-install \
            --stub ${t5xStub}/t5x-stub.bin \
            --zimage ${kernelT5x}/zImage \
            ${dtbs} \
            --rootfs ${rootfs} \
            --out $out
        '';
  };
in
{
  inherit
    models
    rootfsTree
    rootfs
    d80
    edgeB
    vvx
    t5x
    ;
  kernelImages = lib.mapAttrs kernelImage models;
  effs = lib.mapAttrs eff models;
}
