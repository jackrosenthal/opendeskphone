---
title: "Phone models"
---

`tools/phone-models` builds the 3D models that the homepage turns, as binary glTF files in `docs/public/phones/`.  The models carry no maker's name or mark.

```sh
cd tools/phone-models
cargo run --release              # writes ../../docs/public/phones/
cargo run --release -- --out DIR
```

The tool is a separate workspace, as `tools/installer` is: its dependencies stay out of the firmware's `Cargo.lock` and the Nix build.

The homepage draws the models with three.js: `docs/src/scripts/turntable.ts`, which `docs/src/components/PhoneTurntable.astro` places on the page.  Rebuild the models after a change to a panel's layout in `web/src/lib/phones.ts` or `assets/vvx-front-panels.json`, or to the idle screen.

## Phones

The Edge B10 and B20 share the B30's body, without the two line keys right of the display.  The VVX 101 shares the VVX 201's body, the VVX 310 the VVX 300's, and the VVX 410 the VVX 400's.

- **Geometry:** the panels follow `web/src/lib/phones.ts`, corrected against front photographs.  The D80 is measured from a front photograph, and the Edge B30 from a front render of the B10 and B20, sized by the jacks in a photograph of the back.  The VVX models are built from `assets/vvx-front-panels.json`, in millimeters, which the Screen page's drawing also reads; any entry of the JSON builds.  The colors, the side profile, the stand's angle, and the handset's shape follow the RE notes for each layout, from photographs without a scale, to about 3 mm.
- **Stands:** after photographs of the stands.  Every stand is narrower than the body and behind the body's lower edge, so that from the front the body hides the stand.
- **Idle screen:** drawn by the phone's UI (`opendeskphone-ui`) on the HAL simulator, with the snapshot test's accounts, keys, and time.
- **The Edge B30's cradle:** after a B10 owner's description, and measured as the web interface's **Screen** page's drawing measures the cradle.

## ATAs

`src/ata.rs` models the HT502 and the GXW4008, each measured from photographs taken with a rule beside the case, and sized to the datasheet's dimensions.  The HT503 shares the HT502's case, and the GXW4004 the GXW4008's.

- **HT502:** 115 by 75 mm and 25 mm high: a silver shell, chamfered around the top, on a dark base, with five light pipes across the front chamfer and the LEDs' legends below them.  The back holds the WAN and LAN jacks, the reset button, the power jack, and two FXS jacks, labeled in a black panel.
- **GXW4008:** 230 by 135 mm and 35 mm high: a black case with vents along the sides, a silver bezel over the front with the LEDs and their legends behind a smoked window, and the ports in a silver plate at the back: the LAN and WAN jacks, the reset button, the power jack, the console's D connector, the LINE jack, and eight FXS jacks.  Underneath are two keyhole slots for hanging the gateway on a wall.

The LEDs are unlit.  The legends and labels are printed in Roboto.

## Every model

- **Materials:** glTF's metallic-roughness model, with clear coat on the glossy parts.
- **Marks:** the models carry no maker's name or mark.
