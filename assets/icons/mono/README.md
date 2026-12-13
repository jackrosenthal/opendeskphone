# Mono skin icons

The Poly Edge B series has a 132x64 screen with one bit a pixel.  Its skin draws icons from the one-bit PNG files here, pixel for pixel, where the other skins mostly scale the SVG icons.  Black is the icon, and white or transparent is clear.  The phone draws an icon in the color of the text beside it, so the icon turns white in a selected row.

- `status/`: a picture of every icon in `../status`, by the same name, at most 7 pixels tall: for the 9-pixel rows, the status bar, and the call screens.
- `tab/`: taller pictures, at most 11 pixels, of the icons in the line-key tabs and the call cards.
- `app/`: the app icons of `../app`, at most 9 by 7, for the rows of the Applications menu.
- `art/`: the boot screen's mark.
- `large-gray/`: pictures for the large gray skin only.

The gray skins of the Digium phones draw a few icons from these pictures too, where a picture is about as large as the SVG icon's drawing at that skin's size: the icons of the line-key tabs (`GRAY_PICTURES` in `crates/opendeskphone-ui/build.rs`).

The build fails when an icon has no picture here, or when a picture has a pixel neither black nor white.

## Sources

These are glyphs of the bitmap font Cozette 1.30.0 (<https://github.com/the-moonwitch/Cozette>), under the MIT License (`LICENSE-Cozette.txt`).  The pictures marked * have one row fewer than the glyph, to fit the rows, and those marked † add an arrow beside the glyph:

| Picture | Code point |
| --- | --- |
| `status/brightness.png` | U+F185 |
| `status/calendar.png`, `app/calendar.png` | U+F073 |
| `status/calllog.png`, `app/calllog.png` | U+F03A |
| `status/clock.png` | U+F017 |
| `status/contacts.png`, `app/contacts.png` * | U+F007 |
| `status/dnd.png` | U+F056 |
| `status/forward.png`, `app/forward.png` | U+F064 |
| `status/headset.png` * | U+F025 |
| `status/hold.png` | U+F04C |
| `status/info.png`, `app/info.png` | U+F05A |
| `status/lightup.png`, `app/lightup.png` * | U+F835 |
| `status/ok.png` | U+2714 |
| `status/registered.png` | U+F111 |
| `status/ring.png` | U+F0F3 |
| `status/settings.png`, `app/settings.png` | U+F013 |
| `status/speaker.png` | U+F028 |
| `status/warning.png` | U+F071 |
| `tab/phone.png`, `tab/phone-in.png` †, `tab/phone-out.png` † | U+1F4DE |

The other pictures were drawn for Open Desk Phone.
