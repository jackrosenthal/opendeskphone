# The firmware of the ESP32-C3 Wi-Fi adapter (wifi-adapter/), its own cargo
# workspace, built for riscv32imc-unknown-none-elf twice: with the phone link
# on UART1, and with the link on USB-Serial-JTAG for testing on a
# workstation.  `$out` holds the two ELF images, which espflash flashes, the
# partition table they are flashed with, the app image of the first, which
# the phones carry to update the adapter with, and a flash image of the
# first, which releases carry for a board's first flash.
{
  lib,
  rust,
  rustPlatform,
  espflash,
}:
let
  root = ../.;
  target = "riscv32imc-unknown-none-elf";
  release = dir: "${dir}/${target}/release/opendeskphone-wifi-adapter";
in
(rust.buildCargo {
  pname = "opendeskphone-wifi-adapter";
  version = "3.2.0";
  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      (root + "/wifi-adapter")
      # The protocol crate inherits its package fields from the firmware
      # workspace.
      (root + "/Cargo.toml")
      (root + "/crates/opendeskphone-espwifi")
    ];
  };
  cargoRoot = "wifi-adapter";
  cargoDeps = rustPlatform.importCargoLock { lockFile = root + "/wifi-adapter/Cargo.lock"; };
  inherit target;
  commands = [
    [
      "build"
      "--release"
    ]
    [
      "build"
      "--release"
      "--no-default-features"
      "--features"
      "link-usb"
      "--target-dir"
      "target/usb"
    ]
  ];
  postInstall = ''
    install -m 0644 ${release "target"} $out/opendeskphone-wifi-adapter.elf
    install -m 0644 ${release "target/usb"} $out/opendeskphone-wifi-adapter-usb.elf
    install -m 0644 partitions.csv $out/partitions.csv
  '';
}).overrideAttrs (old: {
  nativeBuildInputs = old.nativeBuildInputs ++ [ espflash ];
  # The app image goes into an app slot unchanged, hash and all, so the
  # image is made once nothing more changes the ELF image the app image
  # comes from.
  postFixup = ''
    HOME=$TMPDIR espflash save-image --chip esp32c3 --flash-size 4mb \
      --partition-table $out/partitions.csv \
      $out/opendeskphone-wifi-adapter.elf $out/opendeskphone-wifi-adapter.bin
    # The bootloader, the partition table, and the app from offset 0, with
    # otadata blank, so that the board starts the app.
    HOME=$TMPDIR espflash save-image --chip esp32c3 --flash-size 4mb --merge --skip-padding \
      --partition-table $out/partitions.csv \
      $out/opendeskphone-wifi-adapter.elf $out/opendeskphone-wifi-adapter-flash.bin
  '';
})
