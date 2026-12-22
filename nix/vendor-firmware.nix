# The vendors' stock firmware images.  They are proprietary, so they are
# never in the repository; Nix downloads each when something needs it, and
# checks it against the hash here.  The whole repository uses the D40's for
# the old family and the D60's for the new one, the D80's (below) only for
# an image for the D80, and five VVX images (below) only for their voice
# DSP firmware.  Two things need them:
#
# - An image build needs the voice DSP firmware, which is a file in the
#   stock root file system, or in the VVX's stock application
#   (dsp-firmware.nix).
# - The checks compare against them: the EFF/OTA round trips, the JFFS2
#   structure checks, and the stock `configmerge` (run under qemu-arm) that
#   our configuration merge must agree with.
#
# The downloads are fixed-output derivations: Nix looks for the result by
# its hash before it fetches.  A store that already holds an image builds
# without the network, whether or not the vendor still serves it.  To put a
# copy you have into the store by hand:
#
#   nix store add-file 2_9_28_D60_firmware.eff
#   nix store add-file 3111-46157-002.sip.ld
{
  lib,
  fetchurl,
  runCommand,
  opendeskphone-image, # the host tool (not the `opendeskphone` package: see dsp-firmware.nix)
}:
let
  # The releases the tests' expectations were taken from.
  images = {
    D40 = {
      version = "2_9_26";
      sha256 = "7b038b4fb03026cdb49bff3ec3809804912be6f6a591abd1d4ebc6a0e9ac9edd";
    };
    D60 = {
      version = "2_9_28";
      sha256 = "2e55006abb7e6e51979c2556865900b4d38afffd504fa8aaa360b08f59f6dd02";
    };
  };

  eff =
    model:
    { version, sha256 }:
    let
      name = "${version}_${model}_firmware.eff";
    in
    fetchurl {
      inherit name sha256;
      url = "https://phones.dl.sangoma.com/firmware/asterisk/${version}/${name}";
    };
  effs = lib.mapAttrs eff images;

  # The D80's stock image, for what an image for the D80 takes from it
  # (d80-firmware.nix).  Inside it is an Android OTA package, not a kernel
  # and a root file system image, so it is not among `images`, and the tests
  # do not read it.
  d80 = eff "D80" {
    version = "1_12_14";
    sha256 = "d64d386d4a9733e92d7aff37eb9251e857195c2e4352c972111c205144cbbbc2";
  };

  # The VVX images in Poly's UC Software 5.9.8 release that hold the DSP
  # images the models run, by the image's name in the release: the VVX
  # 400's, which the VVX 300, 310, and 410 share; the VVX 201's, which the
  # VVX 150 shares and which holds the VVX 101's DSP image too; the VVX
  # 301's, which the VVX 311, 401, and 411 share; the VVX 250's, which the
  # VVX 350 and 450 share; and the VVX 500's, which the VVX 600 shares.
  # Poly no longer serves the release from its original place,
  # https://downloads.polycom.com/voice/voip/uc/; the mirror holds each
  # image as the release's zip carries it.
  polycom =
    lib.mapAttrs
      (
        member: sha256:
        fetchurl {
          name = "${member}.sip.ld";
          urls = [
            "https://opendeskphone-vendor-firmware.s3.us-west-004.backblazeb2.com/polycom/uc/5.9.8/${member}.sip.ld"
            "https://f004.backblazeb2.com/file/opendeskphone-vendor-firmware/polycom/uc/5.9.8/${member}.sip.ld"
          ];
          inherit sha256;
        }
      )
      {
        "3111-46157-002" = "7a0ecd304179bb486edab14c531dceaab74cabfe78b99fb1d3a85ee5e04709d4";
        "3111-40450-001" = "ba35b888216d9a888e897d27db52d5f533c805511f8a14607c9590d1153a64b7";
        "3111-48300-001" = "688231a793f60e627ce2ef7e9712079bbc07ffa5706b289b077890a02b59bf5f";
        "3111-48820-001" = "c562cf189dfd772153b4e76d6ddb2cfe783c10d14670704acbcf3337982d2c71";
        "3111-44500-001" = "d52cac69b2eefc88ece8dc5bddd74d2a151d87f74812b99b7eeb37e5a17e0514";
      };

  # Each image taken apart with our own tool: DIR/kernel.bin and
  # DIR/rootfs.jffs2.
  parts = lib.mapAttrs (
    model: file:
    runCommand "stock-${lib.toLower model}-parts" { nativeBuildInputs = [ opendeskphone-image ]; } ''
      opendeskphone-image eff unpack ${file} firmware.ota
      opendeskphone-image ota unpack firmware.ota $out
    ''
  ) effs;
in
{
  inherit
    effs
    parts
    d80
    polycom
    ;

  # The files the tests read (test-inputs/vendor): one directory per
  # model, with the image and its root file system image.
  dir = runCommand "stock-firmware" { } (
    lib.concatStrings (
      lib.mapAttrsToList (model: file: ''
        mkdir -p $out/${model}
        ln -s ${file} $out/${model}/${file.name}
        ln -s ${parts.${model}}/rootfs.jffs2 $out/${model}/rootfs.jffs2
      '') effs
    )
  );

  # The stock D60 root file system as a directory (test-inputs/stock-rootfs),
  # for running its programs under qemu-arm.  Device nodes are left out.
  rootfs = runCommand "stock-d60-rootfs" { nativeBuildInputs = [ opendeskphone-image ]; } ''
    opendeskphone-image jffs2 extract ${parts.D60}/rootfs.jffs2 $out > extract.log
    test -x $out/app/bin/configmerge
  '';
}
