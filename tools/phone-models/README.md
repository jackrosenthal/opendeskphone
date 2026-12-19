# phone-models

Builds the 3D models of the D40, D50, D60, D65, D70, D80, and Edge B30 phones and of the HT502 and GXW4008 ATAs that the documentation's homepage turns: one binary glTF file per model in `docs/public/phones/`, and `models.json`, which lists the models in the order the homepage shows them, the phones first.

```sh
cd tools/phone-models
cargo run --release              # writes ../../docs/public/phones/
cargo run --release -- --out DIR
```

The tool is a workspace of its own, as `apps/` is: the tool's dependencies stay out of the firmware's `Cargo.lock` and the Nix build.

## Phones

The Edge B10 and B20 share the B30's body, without the two line keys right of the display.

- **Geometry**, generated from each front panel's data (`src/panel.rs`: after `web/src/lib/phones.ts`, corrected against front photographs; the D80 measured from a front photograph; the Edge B30 measured from a front render of the B10 and B20 and sized by the jacks in a photograph of the back): the body, the display, the keys with rounded edges, the handset, the coiled cord, and the stand.  The stands follow photographs of the stands: the D60, D65, and D80 stand on one tent, one bent sheet of two plates meeting at a ridge a little above the back's middle (the front plate against the back, with two slots; each plate open in its lower part, between two side bars, and ending in a rail along the desk with a rubber foot at each end); the D40, D50, and D70 stand on a base plate with an A-frame on it, two open rectangular frames meeting at a ridge, the front frame against the back; the Edge B30 stands on one leg, a blade clipped onto a rail across the back and dropping nearly upright to the desk.  Every stand is narrower than the body and behind the body's lower edge, so that from the front the body hides the stand.
- **The idle screen** on the display, drawn by the phone's UI (`opendeskphone-ui`) on the HAL simulator with the snapshot test's accounts, keys, and time.  The D60 shows the Tides theme, the D65 the Harbor theme, the D80 the Aurora theme, and the gray displays the LCD's ink and backlight.
- **The Edge B30's cradle**, after a B10 owner's description and measured as the Screen page's drawing measures it: the handset's ends rest in two pockets, and a regular hexagon of Y-shaped grille holes sits centered between the pockets.
- **The key legends**, drawn as SVG (`src/legends.rs`, icons after `web/src/lib/phoneIcons.tsx`) with Roboto Bold from `assets/fonts/` (Roboto Light on the Edge B30's dial keys), as one transparent print over the keys.

## ATAs

`src/ata.rs` models the HT502 and the GXW4008, each measured from photographs taken with a rule beside the case and sized to the datasheet's dimensions.  The HT503 shares the HT502's case, and the GXW4004 the GXW4008's.

- **HT502**, 115 by 75 mm and 25 mm high: a silver shell, chamfered around the top, on a dark base, with five light pipes across the front chamfer and the LEDs' legends below them.  The back holds the WAN and LAN jacks, the reset button, the power jack, and two FXS jacks, labeled in a black panel.
- **GXW4008**, 230 by 135 mm and 35 mm high: a black case with vents along the sides, a silver bezel over the front with the LEDs and their legends behind a smoked window, and the ports in a silver plate at the back: the LAN and WAN jacks, the reset button, the power jack, the console's D connector, the LINE jack, and eight FXS jacks.  Underneath are two keyhole slots for hanging the gateway on a wall.

The LEDs are unlit.  The legends and labels are printed in Roboto.

## Every model

- **Materials** in glTF's metallic-roughness model, with clear coat on the glossy parts.
- No maker's name or mark.

Vertices are quantized (`KHR_mesh_quantization`); each phone is 0.7 to 0.95 MB, and each ATA 0.15 to 0.35 MB.

## The homepage

The documentation site (`docs/`, Astro Starlight) draws the models with three.js: `docs/src/scripts/turntable.ts`, placed on the homepage by `docs/src/components/PhoneTurntable.astro`.  Rebuild the models after a change to a panel's layout in `web/src/lib/phones.ts` or to the idle screen.
