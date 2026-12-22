# The voice DSP firmware.  It is proprietary, so it is never in the
# repository.  There are three variants:
#
# - `old` and `new`, `dspapp1107_lcc.bin` for the old family (D40, D45,
#   D50, and D70) and the new family (D60, D62, and D65).  Each is a file
#   in the root file system of the vendor's stock firmware, at
#   /lib/firmware/dspapp1107_lcc.bin, and every model of a family carries
#   the same file.
# - `vvx.<image>`, the VVX series' images, which a model's root file system
#   carries as /lib/firmware/polycom-vpm-<image>.bin, named by the first
#   eight hexadecimal digits of the image's SHA-256.  Stock carries each
#   image inside its application, `polyapp`, in the `.sip.ld` of the models
#   that run the image; some hold several images, by `index`.  `vvxImages`
#   is the image of each model.
#
# The build takes each from a stock image that Nix downloads
# (vendor-firmware.nix): the image is taken apart with our own
# `opendeskphone-image`, and the firmware is kept.  Nothing is done by
# hand.
#
# The extraction is a fixed-output derivation, so the file is pinned by the
# hash here, and a store that already holds it needs neither the stock image
# nor the network.  The hashes are those of the files in stock release
# 2_9_26 (old family) and 2_9_28 (new family), and of the images in Poly UC
# Software 5.9.8 (VVX).
#
# `opendeskphone-image` is the host tool, built from the workspace by itself;
# the `opendeskphone` package and the images that carry this firmware are not
# among its inputs, so nothing here depends on what it feeds.
{
  lib,
  runCommand,
  opendeskphone-image,
  stock, # vendor-firmware.nix
}:
let
  variant =
    {
      family,
      model, # the stock image it is taken from
      sha256,
    }:
    runCommand "dspapp1107_lcc-${family}-family.bin"
      {
        nativeBuildInputs = [ opendeskphone-image ];
        outputHashMode = "flat";
        outputHashAlgo = "sha256";
        outputHash = sha256;
      }
      ''
        opendeskphone-image jffs2 extract ${stock.parts.${model}}/rootfs.jffs2 rootfs > extract.log
        # Stock has it executable; a flat fixed output is a plain file.
        install -m 0644 rootfs/lib/firmware/dspapp1107_lcc.bin $out
      '';
in
{
  old = variant {
    family = "old";
    model = "D40";
    sha256 = "4a0ecb6a11ae1a23a3c485f21f1f3c7d17c398a28e2f0beb8645bc2ebcf6ea4b";
  };
  new = variant {
    family = "new";
    model = "D60";
    sha256 = "1dbb68e82e8ab6db913639813bc6bd099aeca5f0e0adae77d6e8ccb46c0c371c";
  };
  vvx =
    lib.mapAttrs
      (
        image:
        {
          member,
          index,
          sha256,
        }:
        runCommand "polycom-vpm-${image}.bin"
          {
            nativeBuildInputs = [ opendeskphone-image ];
            outputHashMode = "flat";
            outputHashAlgo = "sha256";
            outputHash = sha256;
          }
          ''
            opendeskphone-image vvx dsp-image ${stock.polycom.${member}} --index ${toString index} --out $out
          ''
      )
      {
        eb0a0804 = {
          member = "3111-46157-002";
          index = 0;
          sha256 = "eb0a08044959d600f17b4b92d088e0ce57cea0827b1ac27f3837d95b64c5784c";
        };
        "6f6e5988" = {
          member = "3111-40450-001";
          index = 1;
          sha256 = "6f6e5988dbb2261012fe43396088716637245c95d11a0a202b7bb0c44da00cd9";
        };
        "00b9ee00" = {
          member = "3111-40450-001";
          index = 0;
          sha256 = "00b9ee0054074efd008551928c85e878cc58992ebc712ad3ccb674cba21c98c1";
        };
        "73192830" = {
          member = "3111-48300-001";
          index = 1;
          sha256 = "7319283066c1354782f6caa2e2df37357936a886b812f1c7e2f6dfced2779bb4";
        };
        "0233d5c9" = {
          member = "3111-48820-001";
          index = 1;
          sha256 = "0233d5c91bef2950870c0d7231cccbea399bb812db2da518b6664b1e42980bbe";
        };
        "39dcfee0" = {
          member = "3111-48820-001";
          index = 0;
          sha256 = "39dcfee0af6eaa820d55469b1bb40586fd51fb51c9d28e9e58228b265b926655";
        };
        "2ada8b0b" = {
          member = "3111-44500-001";
          index = 2;
          sha256 = "2ada8b0b46299e7e6a3e82754fd53b582e21b157f2f9a731d0f2569c86f99eec";
        };
        "8042658e" = {
          member = "3111-44500-001";
          index = 3;
          sha256 = "8042658ecccbbbb5fcb1ec172948c61b92a9bbff1bfd358d4c84c84b13c988c8";
        };
      };

  vvxImages = {
    vvx101 = "6f6e5988";
    vvx150 = "00b9ee00";
    vvx201 = "6f6e5988";
    vvx250 = "0233d5c9";
    vvx300 = "eb0a0804";
    vvx301 = "73192830";
    vvx310 = "eb0a0804";
    vvx311 = "73192830";
    vvx350 = "39dcfee0";
    vvx400 = "eb0a0804";
    vvx401 = "73192830";
    vvx410 = "eb0a0804";
    vvx411 = "73192830";
    vvx450 = "39dcfee0";
    vvx500 = "2ada8b0b";
    vvx600 = "8042658e";
  };
}
