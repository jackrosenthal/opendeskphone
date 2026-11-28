# The firmware of the ESP32-C3 Wi-Fi adapter (wifi-adapter/), its own cargo
# workspace, built for riscv32imc-unknown-none-elf twice: with the phone link
# on UART1, and with the link on USB-Serial-JTAG for testing on a
# workstation.  `$out` holds the two ELF images, which espflash flashes.
{
  lib,
  rust,
  rustPlatform,
}:
let
  root = ../.;
  target = "riscv32imc-unknown-none-elf";
  release = dir: "${dir}/${target}/release/opendeskphone-wifi-adapter";
in
rust.buildCargo {
  pname = "opendeskphone-wifi-adapter";
  version = "3.1.0";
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
  '';
}
