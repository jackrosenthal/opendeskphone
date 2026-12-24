// Drawings of each model's front panel, as data for pages/Screen.tsx.
//
// Reference material (kept outside the repository), by model:
// - D40, D45: retailer top-view and front photographs of a D40; Digium
//   "Welcome to the Digium D40 IP Phone" quick reference (613-00018B)
//   drawing; the D40/D45 photograph in the Digium phones datasheet.  No
//   photograph of a D45 by itself was found; the datasheet shows one body
//   for both.
// - D50: retailer front photograph and the datasheet photograph.
// - D70: retailer front photograph of a D70 with text keys, and photographs
//   at an angle of D70s with icon keys.
// - D60, D62: retailer front photograph of a D60; retailer photograph of a
//   D62 with its lamps lit.
// - D65: retailer top-view photographs, with and without the handset;
//   "Digium D6X Series IP Phone Quick Start Guide" (613-00026) drawing.
// - D80: none.  The D80's drawing is schematic until references are
//   added: an upright touchscreen (800x1280) in a plain black body, the
//   handset in a cradle at the body's left, and no keys and no lamps (the
//   D80 has neither).  Its proportions, its colors, and where its handset
//   is are not the phone's.
// - Edge B10, B20: HP's front render of the two, which share it (the
//   copy measured is B&H Photo's at 1500 pixels, on its B30 listing but
//   with two line keys); HP's render at an angle; B&H Photo's views of a
//   B30 from the left side, on its desk stand and on its wall mount, and
//   from the back.  Poly's "Poly Edge B Series IP Phones" user guide
//   (PVOS Lite 1.0.0, 3725-49315-001A), figure 1, names the keys.
// - Edge B30: Onedirect's front render and its render at an angle, and
//   HP's render at an angle, all with four line keys.  The right line keys
//   mirror the left about the display's middle; the rest is the B10's.
// - Edge B cradle: a B10 in hand, for what the seated handset hides: two
//   pockets for the handset's ends, and a regular hexagonal grille
//   centered in the cradle.
// - VVX: assets/vvx-front-panels.json, in millimeters, measured from the
//   quick start guides' drawings and from front photographs squared to
//   the face, for every VVX from the 101 to the 600.
// - T5x: assets/yealink-front-panels.json, in millimeters, measured from
//   the user guide's front drawings and from front photographs squared to
//   the face, for the T54W, T57W, T53W, and T53C.
// - Sizes: the datasheet's displays (D40, D45, D50: 3.5 inch, 240x120;
//   D70: 4.5 inch, 320x160) and the phones' widths (D40/D45 8.25 inches,
//   D50 10.5 inches, D70 12.5 inches).
//
// What those show, and this file follows:
// - Old family (D40, D45, D50, D70): charcoal body; a silver display
//   housing with rounded corners that rises above the body's top edge;
//   teal soft keys and silver line keys on the housing, each joined to the
//   display by a printed line; silver headset, speaker, and mute keys
//   carrying icons drawn turned; black dial and feature keys.  D40/D45/D50
//   feature keys carry words (Msgs, Transfer, Redial, Hold, Conf, Info);
//   the D70's carry icons.  The check key is the center of the navigation
//   pad.  The D40, D45, and D50 share one housing; the D70's is larger, for
//   the D70's larger display.
// - New family (D60, D62, D65): black, in two panels: a glossy upper panel
//   with the display, the silver line and soft keys, and the logo; a matte
//   lower panel with the keys.  Every legend is an icon.  The navigation
//   pad is one disc with no center key; check and X share a bar above it.
// - Both families: the dial keys (and the old family's headset, speaker,
//   and mute keys) have straight sides and top and bottom edges that bow
//   outward.  Each digit stands below the space for letters, also on the
//   1 key, which has no letters; the star and pound sit in the middle of
//   their keys, and so does the new family's 0.  The old family's 0 has
//   OPER above it, placed like the other digits.  A handset in a legend is
//   a C-shaped handle with a separate cap at each end.
// - Edge B series (B10, B20, B30): a dark gray body, the handset at its left, and
//   two panels right of the handset.  The glossy black upper panel has the
//   display; the gray line keys beside it, each with a green lamp between
//   key and display; a gray bar of four soft keys under it; and the gray
//   Page key, three dots, right of the soft keys.  The lighter matte lower
//   panel has round dark keys: Back and Home either side of a navigation
//   ring around a silver Select key; Hold, Transfer, and the volume rocker
//   left of the dial pad; and Headset, Speaker, and Mute right of it, each
//   in a lamp ring.  The status lamp is a red bar in the body's top edge.
//   Legends are thin line icons, and each digit stands above its letters.
//   The handset is a thick bar with rounded long edges, straight sides, a
//   squarish earpiece end that rises past the body's top, and a rounder
//   mouthpiece end, from whose middle the cord leaves straight down.  The
//   handset's two ends rest in pockets at the cradle's top and bottom; the
//   flat base between them holds a grille of Y-shaped holes in a regular
//   hexagon with pointed ends, whose rightmost column shows beside the
//   handset.
// - VVX 300 and 400 series: a charcoal console right of a gray cradle,
//   with side rails (silver on the 400 series) and a raised panel around
//   the display.  Black keys in gray rims carry white legends; six line
//   keys each side on the 400 series (three on the 300 series), each with
//   a lamp at its inner end and a groove to the display.  Headset,
//   Speaker, and Mute light whole.  The grille is a rounded triangle of
//   slots, point down.
// - VVX 500 and 600: the bowed body, black, with wide silver rails; a black
//   column of glass over the display and a glossy keypad panel; Home,
//   Headset, Speaker, and Mute on the right rail in light gray rings.
// - VVX 150, 250, 350, and 450: a black rectangular body; a glossy display
//   panel with printed leaders from the line keys, and a matte keypad
//   panel; dial keys in dark wells; a ring split on the diagonals; Mute a
//   triangle in the corner a groove cuts off; a grille of round holes.
// - VVX 101 and 201: the bowed body, black, with a display strip (silver on
//   the 201) down to the display.
// - T5x (T54W, T57W, T53W, T53C): a slate body whose upper right is cut away
//   for a black glass display, which tilts on a neck; a brushed silver
//   strip along the bottom.  Light gray dial keys carry each digit left of
//   its letters; the other keys are dark, with white legends.  All but
//   the T57W have line keys with a lamp at the inner end and bent leaders to
//   the display, and round arrow keys at the rim of a silver disc.  Headset,
//   Speaker, and Mute light whole.  The grille is a disc of oval holes.
//
// Not established from the references: the printed lines from the line
// keys to the display on the new family (none is visible, so none is
// drawn); a D62's page key (drawn without, like the D60); the Edge B
// series' pockets, which the seated handset covers in every photograph
// (their rims follow the handset's outline, since the front render shades
// the base beside the handset the same at the ends as between them, and
// their inner ends are placed where the side views show the handset
// meeting the face); where the Edge B series' LCD is in its window (the
// renders paste a picture there, which is taken as the LCD).
//
// Every phone is drawn flat, as seen straight on: where the only
// photograph is at an angle (D50, D70), positions follow the front-on
// drawings and the family's common grid.  The Edge B series' front render is
// square to the face (its edges are parallel, its keys round and evenly
// spaced), so the face's parts are measured from it, the cradle included.
// The handset is off the face: the side views put it about 100 units in
// front of the face, so the front render enlarges it, to 0.255 of the
// body's width, and about 300 behind the back, so the back view shrinks
// it, to 0.238.  Split by those depths, the two give 0.25, and put its
// middle 0.19 of the body's width from the left edge: margins of 0.064
// and 0.062, where the front render shows 0.057 and 0.065.
// Lengthwise, the side views, farther from the handset than from the
// body's left side, show its ends 7.4% of the face's height past the top
// edge and 2.6% short of the bottom, and the front render 11.9% and 1.1%;
// the handset is drawn between, at 9.6% and 1.7%.  The grille is sized so
// that its right side holds the five holes the front render shows beside
// the handset.  No maker's name or mark is drawn.
//
// Units are those of the reference photograph each family was measured
// from; the page scales the drawing.

import {
  vvx101,
  vvx150,
  vvx201,
  vvx250,
  vvx300,
  vvx301,
  vvx310,
  vvx311,
  vvx350,
  vvx400,
  vvx401,
  vvx410,
  vvx411,
  vvx450,
  vvx500,
  vvx600,
} from "../../../assets/vvx-front-panels.json";
import { t53c, t53w, t54w, t57w } from "../../../assets/yealink-front-panels.json";
import { Model } from "../gen/opendeskphone/v1/model_pb";
import { Key_Kind as K, type Key } from "../gen/opendeskphone/v1/screen_pb";

/// A key as the ScreenService names it: its kind, and its index where the
/// kind has several keys.
export type KeyId = Pick<Key, "kind" | "index" | "module">;

/// The key of a kind (and of an index, where the kind has several keys).
export const key = (kind: K, index = 0): KeyId => ({ kind, index, module: 0 });

export const sameKey = (a: KeyId, b: KeyId) =>
  a.kind === b.kind && a.index === b.index && a.module === b.module;

export type Legend =
  | { icon: string }
  | { text: string }
  /// Dial pad: letters above the digit.  A key with `letters` (empty on
  /// the 1 key) has its digit below the space for letters; a key without
  /// has its digit in the middle.  With `under` (the Edge B series), the letters
  /// are under the digit, and the type is light.  With `beside` (the T5x
  /// series), the letters are right of the digit, on the digit's baseline.
  | { digit: string; letters?: string; under?: boolean; beside?: boolean };

export type PanelKey = {
  key: KeyId;
  /// What the key is called, when the panel prints a name other than the
  /// key's usual one (the Edge B series' More and Home).
  name?: string;
  cx: number;
  cy: number;
  w: number;
  h: number;
  /// Corner radius; half the height for an oval, large for a round key.
  r: number;
  fill: string;
  /// Legend color.
  ink?: string;
  legend?: Legend;
  /// Legend size, in units.
  size?: number;
  /// The key has a lamp behind it, which lights the whole key, or the
  /// lamp `led`.
  lamp?: boolean;
  /// A lamp of its own beside or around the key (the Edge B series'), and
  /// color when dark; even-odd, so a ring is two circles.
  led?: { d: string; off: string };
  /// No outline of its own: part of a larger drawn control (the new
  /// family's navigation disc; halves of a bar).
  bare?: boolean;
  /// The top and bottom edges bow outward by this much at the middle; the
  /// sides are straight, and `r` rounds the corners.
  arch?: number;
  /// Outline, in place of the box (the VVX's triangles and ring quarters);
  /// (cx, cy) then places the legend.
  d?: string;
};

export type Shape = { d: string; fill: string; stroke?: string; opacity?: number; gloss?: boolean };

export type Panel = {
  viewBox: [number, number, number, number];
  /// Factor from units to CSS pixels at which the display is 1:1 with the
  /// phone's own pixels times `pixelScale`.
  unit: number;
  /// The page keeps the whole drawing within the window's height (D80,
  /// whose screen stands upright and would otherwise run off the bottom).
  fitHeight?: boolean;
  /// The picture is smoothed when scaled, not drawn as blocks of pixels
  /// (D80, whose screen is shown smaller than its pixels).
  smooth?: boolean;
  /// Body parts, back to front, under the keys.
  shapes: Shape[];
  /// Printed guide lines: x1, y1, x2, y2.
  lines: [number, number, number, number][];
  lineColor: string;
  display: { x: number; y: number; w: number; h: number };
  side?: { x: number; y: number; w: number; h: number };
  /// Message waiting lamp: outline, and its color when dark.
  mwi?: { d: string; off: string };
  handset: {
    x: number;
    y: number;
    w: number;
    h: number;
    fill: string;
    print?: string;
    /// Corner radius; 0.36 of the width without.
    r?: number;
    /// Outline, in place of the rounded rectangle and its bevel.
    d?: string;
    /// A smooth cord, in place of the coiled one.
    cord?: { d: string; w: number };
    /// How far left the handset moves when lifted; its width and 14 more
    /// without.
    lift?: number;
  };
  /// Speaker grille in the cradle, under the handset.
  grille?: { cx: number; cy: number; rx: number; ry: number };
  keys: PanelKey[];
};

const rect = (x: number, y: number, w: number, h: number, r: number) =>
  `M${x + r} ${y}H${x + w - r}Q${x + w} ${y} ${x + w} ${y + r}V${y + h - r}Q${x + w} ${y + h} ${x + w - r} ${y + h}H${x + r}Q${x} ${y + h} ${x} ${y + h - r}V${y + r}Q${x} ${y} ${x + r} ${y}Z`;

/// Outline of a key with straight sides and top and bottom edges that bow
/// outward by `a` at the middle (each edge a parabola), within the box
/// (x, y, w, h), with corners rounded by `r`.
export function archedRect(
  x: number,
  y: number,
  w: number,
  h: number,
  r: number,
  a: number,
): string {
  // The top edge from (x, y + a) through (x + w/2, y) to (x + w, y + a):
  // a quadratic with its control point at (x + w/2, y - a).  The part
  // between t0 and t1 is again a quadratic.
  const t0 = r / w;
  const t1 = 1 - t0;
  const edge = (yEnd: number, yCtl: number) => {
    const at = (t: number) => [
      x + w * t,
      (1 - t) * (1 - t) * yEnd + 2 * t * (1 - t) * yCtl + t * t * yEnd,
    ];
    const slope = (t: number) => 2 * (1 - t) * (yCtl - yEnd) + 2 * t * (yEnd - yCtl);
    const [ax, ay] = at(t0);
    const [bx, by] = at(t1);
    const c = [ax + ((t1 - t0) * w) / 2, ay + ((t1 - t0) * slope(t0)) / 2];
    return { ax, ay, bx, by, c };
  };
  const top = edge(y + a, y - a);
  const bot = edge(y + h - a, y + h + a);
  return (
    `M${x} ${y + a + r}Q${x} ${y + a} ${top.ax} ${top.ay}Q${top.c[0]} ${top.c[1]} ${top.bx} ${top.by}Q${x + w} ${y + a} ${x + w} ${y + a + r}` +
    `V${y + h - a - r}Q${x + w} ${y + h - a} ${bot.bx} ${bot.by}Q${bot.c[0]} ${bot.c[1]} ${bot.ax} ${bot.ay}Q${x} ${y + h - a} ${x} ${y + h - a - r}Z`
  );
}

/// The letters on each dial key; the 1 key has a row for letters with none
/// in it, and the 0 (new family), star, and pound keys have no row.
const letters: Record<string, string> = {
  "1": "",
  "2": "ABC",
  "3": "DEF",
  "4": "GHI",
  "5": "JKL",
  "6": "MNO",
  "7": "PQRS",
  "8": "TUV",
  "9": "WXYZ",
};
const digits = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "*", "0", "#"];
/// The key of a dial-pad legend.
const dialKey = (d: string): KeyId =>
  d === "*" ? key(K.STAR) : d === "#" ? key(K.POUND) : key(K.DIGIT, Number(d));

/// A dial key's legend: the star is drawn, centered; the others are type.
/// The old family prints OPER above the 0.
const dialLegend = (d: string, old = false): Legend =>
  d === "*" ? { icon: "asterisk" } : { digit: d, letters: old && d === "0" ? "OPER" : letters[d] };

// ------------------------------------------------------------ new family

const BLACK = "#17181a";
const SILVER = "#d3d6d9";

function newFamily(lineKeys: number, pageKey: boolean): Panel {
  const keys: PanelKey[] = [];
  const white = "#f2f3f4";

  // Line keys: silver ovals right of the display, staggered.
  const linePos = [
    [655, 168],
    [697, 190],
    [655, 215],
    [697, 240],
    [655, 265],
    [697, 289],
  ];
  for (let i = 0; i < lineKeys; i++) {
    keys.push({
      key: key(K.LINE, i + 1),
      cx: linePos[i][0],
      cy: linePos[i][1],
      w: 30,
      h: 16,
      r: 8,
      fill: SILVER,
      lamp: true,
    });
  }
  // D65: one silver rocker under the line keys, as wide as the two columns
  // of line keys together, pages the rapid-dial keys: the left half is the
  // previous page, the right half the next.  The halves are drawn as one
  // control (`rocker`, below); each half is a key of its own.
  const rocker = {
    x0: Math.min(...linePos.map((p) => p[0])) - 15,
    x1: Math.max(...linePos.map((p) => p[0])) + 15,
    cy: 327,
    h: 16,
  };
  const rockerMid = (rocker.x0 + rocker.x1) / 2;
  if (pageKey) {
    keys.push({
      key: key(K.BLF_PAGE_LEFT),
      cx: (rocker.x0 + rockerMid) / 2,
      cy: rocker.cy,
      w: rockerMid - rocker.x0,
      h: rocker.h,
      r: 6,
      fill: SILVER,
      bare: true,
    });
    keys.push({
      key: key(K.BLF_PAGE_RIGHT),
      cx: (rockerMid + rocker.x1) / 2,
      cy: rocker.cy,
      w: rocker.x1 - rockerMid,
      h: rocker.h,
      r: 6,
      fill: SILVER,
      bare: true,
    });
  }
  // The rocker's print: a triangle toward each end (the icons page-left and
  // page-right, 11 units, 11 units in from the end) and a fine line across
  // the middle, where the rocker pivots.
  const triangle = (cx: number, pts: [number, number][]) =>
    "M" +
    pts
      .map(([x, y]) => `${cx - 5.5 + (x * 11) / 24} ${rocker.cy - 5.5 + (y * 11) / 24}`)
      .join("L") +
    "Z";
  const rockerShapes: Shape[] = pageKey
    ? [
        {
          d: rect(rocker.x0, rocker.cy - rocker.h / 2, rocker.x1 - rocker.x0, rocker.h, 6),
          fill: SILVER,
          stroke: "#00000066",
        },
        {
          d: `M${rockerMid} ${rocker.cy - rocker.h / 2}V${rocker.cy + rocker.h / 2}`,
          fill: "none",
          stroke: "#9aa1a8",
        },
        {
          d: triangle(rocker.x0 + 11, [
            [17, 4.5],
            [6, 12],
            [17, 19.5],
          ]),
          fill: "#69727d",
        },
        {
          d: triangle(rocker.x1 - 11, [
            [7, 4.5],
            [18, 12],
            [7, 19.5],
          ]),
          fill: "#69727d",
        },
      ]
    : [];

  // Soft keys: silver ovals under the display.
  const softX = [355, 427, 500, 573];
  softX.forEach((cx, i) =>
    keys.push({ key: key(K.SOFT, i + 1), cx, cy: 378, w: 42, h: 15, r: 7.5, fill: SILVER }),
  );

  // Headset, speaker, mute: silver ovals with gray icons.
  const audio: [K, string, number][] = [
    [K.HEADSET, "headset", 462],
    [K.SPEAKER, "speaker", 514],
    [K.MUTE, "mute", 566],
  ];
  audio.forEach(([kind, icon, cy]) =>
    keys.push({
      key: key(kind),
      cx: 327,
      cy,
      w: 46,
      h: 22,
      r: 11,
      fill: SILVER,
      ink: "#69727d",
      legend: { icon },
      size: 18,
      lamp: true,
    }),
  );

  // Dial pad: black keys, white print.
  digits.forEach((d, i) =>
    keys.push({
      key: dialKey(d),
      cx: 409 + (i % 3) * 59,
      cy: 462 + Math.floor(i / 3) * 51.5,
      w: 46,
      h: 35,
      r: 3,
      arch: 1.9,
      fill: BLACK,
      ink: white,
      legend: dialLegend(d),
      size: 15.5,
    }),
  );
  // Volume: one black bar under the dial pad.
  keys.push({
    key: key(K.VOLUME_DOWN),
    cx: 438,
    cy: 670,
    w: 62,
    h: 20,
    r: 3,
    fill: BLACK,
    ink: white,
    legend: { icon: "minus" },
    size: 14,
    bare: true,
  });
  keys.push({
    key: key(K.VOLUME_UP),
    cx: 500,
    cy: 670,
    w: 62,
    h: 20,
    r: 3,
    fill: BLACK,
    ink: white,
    legend: { icon: "plus" },
    size: 14,
    bare: true,
  });

  // Check and X: the two ends of one bar above the pad.
  keys.push({
    key: key(K.SELECT),
    cx: 623,
    cy: 446,
    w: 46,
    h: 20,
    r: 3,
    fill: BLACK,
    ink: white,
    legend: { icon: "check" },
    size: 13,
    bare: true,
  });
  keys.push({
    key: key(K.CANCEL),
    cx: 669,
    cy: 446,
    w: 46,
    h: 20,
    r: 3,
    fill: BLACK,
    ink: white,
    legend: { icon: "x" },
    size: 12,
    bare: true,
  });
  // Navigation: one disc, four directions, no center key.
  const nav: [K, string, number, number][] = [
    [K.UP, "up", 648, 490],
    [K.LEFT, "left", 624, 514],
    [K.RIGHT, "right", 672, 514],
    [K.DOWN, "down", 648, 538],
  ];
  nav.forEach(([kind, icon, cx, cy]) =>
    keys.push({
      key: key(kind),
      cx,
      cy,
      w: 26,
      h: 26,
      r: 13,
      fill: BLACK,
      ink: white,
      legend: { icon },
      size: 14,
      bare: true,
    }),
  );
  // Messages, transfer, redial, hold: black ovals, white icons.
  const feat: [K, string, number, number][] = [
    [K.MESSAGES, "msgs", 610, 590],
    [K.TRANSFER, "xfer", 688, 590],
    [K.REDIAL, "redial", 610, 637],
    [K.HOLD, "hold", 688, 637],
  ];
  feat.forEach(([kind, icon, cx, cy]) =>
    keys.push({
      key: key(kind),
      cx,
      cy,
      w: 56,
      h: 25,
      r: 12.5,
      fill: BLACK,
      ink: white,
      legend: { icon },
      size: 17,
    }),
  );

  return {
    viewBox: [-176, 44, 950, 760],
    unit: 480 / 303,
    shapes: [
      // Cradle wing, left of the two panels; vertical outer edge.
      { d: "M276 170H88Q62 170 62 196V674Q62 700 88 700H276Z", fill: "#2b2d30" },
      // Upper cup the earpiece rests in, with the hook switch.
      { d: "M92 172H234V226Q234 264 196 264H130Q92 264 92 226Z", fill: "#1c1d20" },
      { d: rect(152, 246, 22, 9, 2), fill: "#0c0d0e" },
      // Lower arch the mouthpiece rests in.
      { d: "M98 700V642Q98 568 164 568Q230 568 230 642V700Z", fill: "#1c1d20" },
      // Upper panel: glossy black.
      {
        d: "M290 112H736Q758 112 758 134V412H268V134Q268 112 290 112Z",
        fill: "#0e0f11",
        gloss: true,
      },
      // Lower panel: matte.
      { d: "M268 410H758V693Q758 715 736 715H290Q268 715 268 693Z", fill: "#2a2c2f" },
      // The page rocker, drawn whole on every D65; each half works where
      // the phone reports that half's key.
      ...rockerShapes,
      // The joined bars and the navigation disc.
      { d: rect(407, 660, 124, 20, 10), fill: BLACK, stroke: "#050506" },
      { d: "M469 662V678", fill: "none", stroke: "#3a3c40" },
      { d: rect(600, 436, 92, 20, 10), fill: BLACK, stroke: "#050506" },
      { d: "M646 438V454", fill: "none", stroke: "#3a3c40" },
      { d: "M648 477a37 37 0 1 0 .01 0Z", fill: BLACK, stroke: "#050506" },
    ],
    // A printed tick above each soft key, up to the display.
    lines: softX.map((cx) => [cx, 334, cx, 366]),
    lineColor: "#5d6066",
    display: { x: 312, y: 155, w: 303, h: 303 * (272 / 480) },
    // A strip in the top edge of the upper panel, near the right corner.
    mwi: { d: rect(678, 112, 28, 6, 1), off: "#b9bdc2" },
    handset: { x: 50, y: 63, w: 174, h: 669, fill: "#222326" },
    grille: { cx: 164, cy: 410, rx: 62, ry: 62 },
    keys,
  };
}

// ------------------------------------------------------------ old family

const CHARCOAL = "#34373c";
const KEY = "#17181b";
const HOUSING_KEY = "#eceef0";
const TEAL = "#5f9db8";
const OLD_SILVER = "#d5d8db";
/// The D50's label card: rows alternately white and solid light gray.
const PAPER_WHITE = "#fbfbfc";
const PAPER_GRAY = "#c4c8cd";

/// A key and the name of its legend: an icon, or a word in `words`.
type Labeled = [K, string];

type Old = {
  lineKeys: number;
  /// Feature key rows under the pad; three columns on the D50 and D70.
  features: Labeled[][];
  /// Words (D40, D45, D50) or icons (D70) on the feature keys.
  words: boolean;
  top?: Labeled[];
  beside?: Labeled;
  wing?: "paper" | "display";
};

const words: Record<string, string> = {
  msgs: "Msgs",
  xfer: "Transfer",
  redial: "Redial",
  hold: "Hold",
  conf: "Conf",
  info: "Info",
};

/// Where the parts of each body are, from the front photographs.  The
/// housing's left edge is at 300 on every model.
type OldLayout = {
  /// The handset (x, y, width, length) and the cradle's top and bottom
  /// edges.
  handset: [number, number, number, number];
  cradle: [number, number];
  /// The body: left edge, top edge, right edge, the bottom corners' height, and how far the bottom edge
  /// bows down between them.  `wingRise`: how much higher the rapid-dial
  /// section's bottom-right corner is; `wingDrop`: how much lower the
  /// section's top-right corner is.
  body: {
    xl: number;
    top: number;
    xr: number;
    yb: number;
    bow: number;
    wingRise?: number;
    wingDrop?: number;
  };
  /// The housing: right edge; how much higher the top corners are than
  /// the D40's; how much the top edge arches; and the bottom edge, at the
  /// ends of the corners and (the curve's control point) in the middle.
  housing: { hr: number; lift: number; arch: number; y1: number; yc: number };
  display: { x: number; y: number; w: number; h: number };
  bezel: [number, number, number, number];
  /// Soft keys: height and size.
  soft: [number, number, number];
  /// The two columns of line keys, and the first key's height and the step.
  lineX: [number, number];
  lineY?: [number, number];
  /// Headset, speaker, and mute: x, first y, step, size.
  side: [number, number, number, number, number];
  /// Dial pad: first key's middle, pitch across and down, key size.
  dial: [number, number, number, number, number, number];
  /// Volume bar: middle and width.
  volume: [number, number, number];
  /// Columns of the keys right of the pad.
  fx: number[];
  /// Top row (D70): height and key size.
  top?: [number, number, number];
  /// Navigation pad: middle, step from the middle to the arrows (across,
  /// down), the
  /// cancel key's offset from the middle, key size, and ring radius.
  nav: {
    x: number;
    y: number;
    step: [number, number];
    cancel: [number, number];
    size: number;
    ring: number;
  };
  /// The key beside the pad (D70): middle.
  beside?: [number, number];
  /// Feature keys: first row's height, step, key size.
  feature: [number, number, number, number];
  /// The rapid-dial section (D70): the second display's x offset from the
  /// housing, top, and width; the keys' x offset and size; the page keys'
  /// distance below the display and size.
  wing?: {
    dx: number;
    y: number;
    w: number;
    keyX: number;
    key: [number, number];
    pageY: number;
    page: [number, number];
    pageX: [number, number];
  };
};

const D40_DISPLAY = { x: 340, y: 200, w: 196, h: 98 };

const layouts: Record<"D40" | "D50" | "D70", OldLayout> = {
  // The body's sides are close to the housing's.
  D40: {
    handset: [106, 96, 152, 512],
    cradle: [232, 598],
    body: { xl: 284, top: 212, xr: 680, yb: 598, bow: 16 },
    housing: { hr: 664, lift: 0, arch: 6, y1: 348, yc: 378 },
    display: D40_DISPLAY,
    bezel: [326, 188, 224, 122],
    soft: [338, 36, 15],
    lineX: [577, 610],
    side: [334, 402, 50, 37, 28],
    dial: [394, 402, 47, 40, 37, 29],
    volume: [442, 566, 112],
    fx: [568, 636],
    nav: { x: 590, y: 430, step: [32, 30], cancel: [34, -32], size: 23, ring: 40 },
    feature: [503, 40, 48, 24],
  },
  // The D40's housing.  The keys sit further left under the housing than
  // on the D40, to make room for three columns of smaller feature keys,
  // the middle column under the navigation pad.
  D50: {
    handset: [106, 96, 152, 512],
    cradle: [232, 598],
    body: { xl: 279, top: 212, xr: 853, yb: 598, bow: 16, wingRise: 14 },
    housing: { hr: 664, lift: 0, arch: 6, y1: 348, yc: 378 },
    display: D40_DISPLAY,
    bezel: [326, 188, 224, 122],
    soft: [338, 36, 15],
    lineX: [577, 610],
    side: [313, 402, 50, 37, 28],
    dial: [373, 402, 47, 40, 37, 29],
    volume: [421, 566, 112],
    fx: [528, 589, 650],
    nav: { x: 589, y: 430, step: [32, 30], cancel: [34, -32], size: 23, ring: 40 },
    feature: [503, 40, 44, 20],
  },
  // From a front photograph of a D70 (one photograph pixel is 1.083
  // units): a 4.5-inch display (the D40's: 3.5 inches) in a larger housing
  // that rises higher, with a stronger arch; square dial keys; the
  // navigation pad's middle halfway between the first and second columns
  // of keys right of it; a second display and small rapid-dial keys in a
  // section whose top falls toward the right.
  D70: {
    handset: [124.5, 28, 145, 576],
    cradle: [127, 526.5],
    body: { xl: 284, top: 107, xr: 995.4, yb: 584, bow: 46, wingRise: 0, wingDrop: 17 },
    housing: { hr: 799.4, lift: 86.3, arch: 18.4, y1: 326, yc: 387 },
    display: { x: 359.5, y: 139, w: 282, h: 141 },
    bezel: [337, 115, 321, 179],
    soft: [312.6, 38, 17],
    lineX: [685.6, 720.3],
    lineY: [144, 20.4],
    side: [351.4, 404, 56, 36, 26],
    dial: [425, 402.5, 47.5, 45, 35, 33],
    volume: [470.5, 586, 103],
    fx: [594, 658, 723],
    top: [384.6, 42, 22],
    nav: { x: 626, y: 460.5, step: [35, 35], cancel: [36.8, -35.7], size: 20, ring: 44.7 },
    beside: [723, 491.3],
    feature: [531, 40, 42, 23],
    wing: {
      dx: 16.2,
      y: 210.7,
      w: 103,
      keyX: 150.6,
      key: [25, 13],
      pageY: 28.5,
      page: [36, 16],
      pageX: [0.24, 0.74],
    },
  },
};

function oldFamily(v: Old, L: OldLayout): Panel {
  const keys: PanelKey[] = [];
  const white = "#f2f3f4";
  const { display: d } = L;
  const { hr, lift } = L.housing;
  const [bx, by, bw, bh] = L.bezel;
  const [hsx, hsy, hsw, hsh] = L.handset;

  // Line keys on the housing, right of the display, staggered; a printed
  // line runs from each to the display bezel.
  const lines: [number, number, number, number][] = [];
  const [y0, step] = L.lineY ?? [
    v.lineKeys > 2 ? 204 : 214,
    v.lineKeys > 4 ? 15 : v.lineKeys > 2 ? 19 : 17,
  ];
  for (let i = 0; i < v.lineKeys; i++) {
    const cx = L.lineX[i % 2];
    const cy = y0 + i * step;
    keys.push({
      key: key(K.LINE, i + 1),
      cx,
      cy,
      w: 27,
      h: 14,
      r: 7,
      fill: HOUSING_KEY,
      lamp: true,
    });
    lines.push([bx + bw, cy, cx - 13.5, cy]);
  }

  // Soft keys: teal, under the display's quarters, each with a line up to
  // the bezel.
  const [softY, softW, softH] = L.soft;
  const softX = [0, 1, 2, 3].map((i) => d.x + (d.w * (i + 0.5)) / 4);
  softX.forEach((cx, i) => {
    keys.push({ key: key(K.SOFT, i + 1), cx, cy: softY, w: softW, h: softH, r: 5, fill: TEAL });
    lines.push([cx, by + bh - 2, cx, softY - softH / 2]);
  });

  // Headset, speaker, mute: silver keys, shaped like the dial keys, with
  // dark icons.
  const [sx, sy0, sstep, sw, sh] = L.side;
  const audio: Labeled[] = [
    [K.HEADSET, "headset-turned"],
    [K.SPEAKER, "speaker-turned"],
    [K.MUTE, "mute-turned"],
  ];
  audio.forEach(([kind, icon], i) =>
    keys.push({
      key: key(kind),
      cx: sx,
      cy: sy0 + i * sstep,
      w: sw,
      h: sh,
      r: 3.5,
      arch: 1.3,
      fill: OLD_SILVER,
      ink: "#555b63",
      legend: { icon },
      size: 20,
      lamp: true,
    }),
  );

  // Dial pad.
  const [dx0, dy0, ddx, ddy, dw, dh] = L.dial;
  digits.forEach((dg, i) =>
    keys.push({
      key: dialKey(dg),
      cx: dx0 + (i % 3) * ddx,
      cy: dy0 + Math.floor(i / 3) * ddy,
      w: dw,
      h: dh,
      r: 3,
      arch: 1.4,
      fill: KEY,
      ink: white,
      legend: dialLegend(dg, true),
      size: 12.9,
    }),
  );
  // Volume: one bar.
  const [vx, vy, vw] = L.volume;
  keys.push({
    key: key(K.VOLUME_DOWN),
    cx: vx - vw / 4,
    cy: vy,
    w: vw / 2,
    h: 16,
    r: 3,
    fill: KEY,
    ink: white,
    legend: { icon: "minus" },
    size: 11,
    bare: true,
  });
  keys.push({
    key: key(K.VOLUME_UP),
    cx: vx + vw / 4,
    cy: vy,
    w: vw / 2,
    h: 16,
    r: 3,
    fill: KEY,
    ink: white,
    legend: { icon: "plus" },
    size: 11,
    bare: true,
  });

  // Right of the dial pad.
  const { fx, nav: n } = L;
  if (v.top && L.top) {
    const [ty, tw, th] = L.top;
    v.top.forEach(([kind, icon], i) =>
      keys.push({
        key: key(kind),
        cx: fx[i],
        cy: ty,
        w: tw,
        h: th,
        r: 4,
        fill: KEY,
        ink: white,
        legend: { icon },
        size: 16,
      }),
    );
  }
  // Navigation: five round keys, check in the center; X above and right.
  const nav: [K, string, number, number][] = [
    [K.UP, "up", n.x, n.y - n.step[1]],
    [K.CANCEL, "x", n.x + n.cancel[0], n.y + n.cancel[1]],
    [K.LEFT, "left", n.x - n.step[0], n.y],
    [K.SELECT, "check", n.x, n.y],
    [K.RIGHT, "right", n.x + n.step[0], n.y],
    [K.DOWN, "down", n.x, n.y + n.step[1]],
  ];
  nav.forEach(([kind, icon, cx, cy]) =>
    keys.push({
      key: key(kind),
      cx,
      cy,
      w: n.size,
      h: n.size,
      r: n.size / 2,
      fill: KEY,
      ink: white,
      legend: { icon },
      size: (11 * n.size) / 23,
    }),
  );
  if (v.beside && L.beside && L.top)
    keys.push({
      key: key(v.beside[0]),
      cx: L.beside[0],
      cy: L.beside[1],
      w: L.top[1],
      h: L.top[2],
      r: 4,
      fill: KEY,
      ink: white,
      legend: { icon: v.beside[1] },
      size: 16,
    });
  const [fy, fstep, fw, fh] = L.feature;
  v.features.forEach((row, r) =>
    row.forEach(([kind, id], i) =>
      keys.push({
        key: key(kind),
        cx: fx[i],
        cy: fy + r * fstep,
        w: fw,
        h: fh,
        r: 4,
        fill: KEY,
        ink: white,
        legend: v.words ? { text: words[id] } : { icon: id },
        size: v.words ? 9.5 : 16,
      }),
    ),
  );

  const hl = 300; // housing left edge
  // The rapid-dial section (D50, D70) starts at the housing's right edge.
  // Outline of body and rapid-dial section together.  The sides are
  // vertical; the bottom edge bows downward.
  const { xl, top: bt, yb, bow } = L.body;
  const xr = L.body.xr;
  const rise = L.body.wingRise ?? 14;
  const drop = L.body.wingDrop ?? 0;
  // Bottom edge: one quadratic from (xl, yb) to (xr, yb), bowed by `bow`.
  // The curve runs between the rounded bottom corners.
  const cl = xl + 20;
  // On the D50 and D70 the curve belongs to the main body alone and ends
  // where the rapid-dial section begins.
  const cr = v.wing ? hr : xr - 20;
  // The bottom edge from `xa` back to the left corner: a quadratic bowed
  // by `bow` between the corners.
  const bottomTo = (xa: number) => {
    const t = (xa - cl) / (cr - cl);
    const cy = yb + 2 * bow * t;
    return `Q${(cl + xa) / 2} ${cy} ${cl} ${yb}Q${xl} ${yb} ${xl} ${yb - 20}`;
  };
  const [ct, cb] = L.cradle;
  const cx0 = hsx - 8;
  const shapes: Shape[] = [
    // Cradle wing under the handset.
    { d: rect(cx0, ct, 200, cb - ct, 24), fill: "#2b2e32" },
    // Upper cup the earpiece rests in, with the hook switch.
    { d: rect(cx0 + 18, ct + 12, 136, 72, 24), fill: "#1f2124" },
    { d: rect(cx0 + 76, ct + 64, 20, 9, 2), fill: "#0e0f10" },
    // Lower cup the mouthpiece rests in.
    { d: rect(cx0 + 18, cb - 100, 136, 88, 28), fill: "#1f2124" },
    // Body.
    {
      d: v.wing
        ? // Body and rapid-dial section as one outline: the section's
          // bottom edge is straight, from the end of the body's curve to a
          // rounded bottom-right corner.
          `M${xl + 24} ${bt}H${hr}L${xr - 24} ${bt + drop}Q${xr} ${bt + drop} ${xr} ${bt + drop + 24}V${yb - rise - 24}Q${xr} ${yb - rise - 2} ${xr - 22} ${yb - rise}L${hr} ${yb}${bottomTo(hr)}V${bt + 24}Q${xl} ${bt} ${xl + 24} ${bt}Z`
        : `M${xl + 24} ${bt}H${xr - 24}Q${xr} ${bt} ${xr} ${bt + 24}V${yb - 20}Q${xr} ${yb} ${cr} ${yb}${bottomTo(cr)}V${bt + 24}Q${xl} ${bt} ${xl + 24} ${bt}Z`,
      fill: CHARCOAL,
    },
  ];
  // Rapid-dial section: part of the body's own surface (drawn in the body
  // outline above), directly right of the silver housing, holding ten
  // keys beside a label window (D50) or a second display (D70).
  let side: Panel["side"];
  let vbRight = xr + 28;
  if (v.wing) {
    const wx = hr;
    if (v.wing === "paper") {
      // D50: ten label rows behind a narrow window, alternately white and
      // solid light gray, a small key beside each row.
      const rowH = 24.3;
      const wy = 268;
      shapes.push({ d: rect(wx + 20, wy - 3, 90, 10 * rowH + 6, 2), fill: "#08090a" });
      for (let i = 0; i < 10; i++) {
        shapes.push({
          d: rect(wx + 23, wy + i * rowH, 84, rowH, 0),
          fill: i % 2 ? PAPER_GRAY : PAPER_WHITE,
        });
        keys.push({
          key: key(K.BLF, i + 1),
          cx: wx + 139,
          cy: wy + (i + 0.5) * rowH,
          w: 27,
          h: 14,
          r: 5.5,
          fill: HOUSING_KEY,
          lamp: true,
        });
      }
    } else if (L.wing) {
      // D70: second display (ten entries and a page row), a key beside
      // each entry, two teal page keys under the display.
      const g = L.wing;
      const sw = g.w;
      const sh = sw * (357 / 113);
      const sy = g.y;
      side = { x: wx + g.dx, y: sy, w: sw, h: sh };
      shapes.push({ d: rect(wx + g.dx - 4, sy - 4, sw + 8, sh + 8, 2), fill: "#08090a" });
      for (let i = 0; i < 10; i++) {
        keys.push({
          key: key(K.BLF, i + 1),
          cx: wx + g.keyX,
          cy: sy + (i + 0.5) * (sh / 11),
          w: g.key[0],
          h: g.key[1],
          r: g.key[1] / 2,
          fill: HOUSING_KEY,
          lamp: true,
        });
      }
      const pages: [K, number][] = [
        [K.BLF_PAGE_LEFT, wx + g.dx + sw * g.pageX[0]],
        [K.BLF_PAGE_RIGHT, wx + g.dx + sw * g.pageX[1]],
      ];
      pages.forEach(([kind, cx]) => {
        keys.push({
          key: key(kind),
          cx,
          cy: sy + sh + g.pageY,
          w: g.page[0],
          h: g.page[1],
          r: 5,
          fill: TEAL,
        });
        lines.push([cx, sy + sh + 5, cx, sy + sh + g.pageY - g.page[1] / 2]);
      });
    }
    vbRight = xr + 24;
  }
  const mid = (hl + hr) / 2;
  // The housing's bottom edge bows downward between rounded corners: a
  // quadratic from (hr - rb, y1) to (hl + rb, y1), and at each corner a
  // quadratic whose control point is where the side meets the bottom
  // edge's tangent, so that the corner joins both smoothly.
  const rb = 20;
  const { y1, yc, arch } = L.housing;
  const yk = y1 - (rb * (yc - y1)) / (hr - rb - mid);
  const T = (y: number) => y - lift;
  const nv = L.nav;
  const [vbx, vby] = L.volume;
  shapes.push(
    // Silver display housing, rising above the body's top edge: arched
    // top edge, rounded corners, bowed bottom edge.
    {
      d: `M${hl} ${T(182)}Q${hl} ${T(162)} ${hl + 22} ${T(160)}Q${mid} ${T(160 - 2 * arch)} ${hr - 22} ${T(160)}Q${hr} ${T(162)} ${hr} ${T(182)}V${yk - rb}Q${hr} ${yk} ${hr - rb} ${y1}Q${mid} ${yc} ${hl + rb} ${y1}Q${hl} ${yk} ${hl} ${yk - rb}Z`,
      fill: "#c9ccd0",
      gloss: true,
      stroke: "#9da1a6",
    },
    // Display bezel.
    { d: rect(bx, by, bw, bh, 10), fill: "#2b2d2f" },
    // The volume bar and the ring around the pad.
    { d: rect(vbx - vw / 2, vby - 8, vw, 16, 7), fill: KEY, stroke: "#0b0c0d" },
    { d: `M${vbx} ${vby - 6}V${vby + 6}`, fill: "none", stroke: "#3a3c40" },
    {
      d: `M${nv.x} ${nv.y - nv.ring}a${nv.ring} ${nv.ring} 0 1 0 .01 0Z`,
      fill: "none",
      stroke: "#26282c",
    },
  );

  const vbTop = Math.min(76, hsy - 20, T(160 - 2 * arch) - 14);
  const vbBottom = hsy + hsh + 84;
  return {
    viewBox: [-98, vbTop, vbRight + 98, vbBottom - vbTop],
    unit: (v.wing === "display" ? 320 : 240) / d.w,
    shapes,
    lines,
    lineColor: "#8b9097",
    display: d,
    side,
    // The lamp is the housing's top-right corner itself: a smoked lens
    // that follows the corner along the top and down the right edge.
    mwi: {
      d: `M${hr - 38} ${T(159)}L${hr - 22} ${T(160)}Q${hr} ${T(162)} ${hr} ${T(182)}V${T(188)}H${hr - 38}Z`,
      off: "#8e94a2",
    },
    handset: { x: hsx, y: hsy, w: hsw, h: hsh, fill: "#303338", print: "HDVoice" },
    // Vertical slots beside the housing, as in the quick reference drawing.
    grille: { cx: cx0 + 86, cy: ct + 168, rx: 40, ry: 58 },
    keys,
  };
}

// ------------------------------------------------------------------- D80

/// The D80, schematic (see the top of this file).  The display is 400 by
/// 640 units, half the screen's pixels each way.
function d80(): Panel {
  const display = { x: 300, y: 96, w: 400, h: 640 };
  const handset = { x: 74, y: 76, w: 150, h: 700, fill: "#222326" };
  return {
    // Room on the left for the handset lifted out of its cradle.
    viewBox: [-114, 26, 874, 834],
    unit: 800 / display.w,
    fitHeight: true,
    smooth: true,
    shapes: [
      // Cradle wing, left of the body.
      { d: rect(62, 110, 210, 640, 26), fill: "#2b2d30" },
      // Upper cup the earpiece rests in, with the hook switch.
      { d: rect(84, 126, 130, 96, 24), fill: "#1c1d20" },
      { d: rect(138, 198, 22, 9, 2), fill: "#0c0d0e" },
      // Lower cup the mouthpiece rests in.
      { d: rect(84, 630, 130, 104, 28), fill: "#1c1d20" },
      // Body: glossy black around the screen.
      { d: rect(266, 50, 468, 760, 30), fill: "#0e0f11", gloss: true },
    ],
    lines: [],
    lineColor: "none",
    display,
    handset,
    keys: [],
  };
}

// ---------------------------------------------------------------- Edge B

/// A circle, for `Shape` and `led`.
const circle = (cx: number, cy: number, r: number) =>
  `M${cx - r} ${cy}a${r} ${r} 0 1 0 ${2 * r} 0a${r} ${r} 0 1 0 ${-2 * r} 0Z`;

/// A Y-shaped hole of the Edge B series' grille: arms up and right, up and
/// left, and down, each `a` long and `w` wide with a round end.
const yHole = (cx: number, cy: number, a = 7, w = 4) =>
  [-30, 210, 90]
    .map((deg) => {
      const [ux, uy] = [Math.cos((deg * Math.PI) / 180), Math.sin((deg * Math.PI) / 180)];
      const [nx, ny] = [(-uy * w) / 2, (ux * w) / 2];
      const [tx, ty] = [cx + ux * a, cy + uy * a];
      const p = (x: number, y: number) => `${x.toFixed(1)} ${y.toFixed(1)}`;
      return `M${p(cx + nx, cy + ny)}L${p(tx + nx, ty + ny)}A${w / 2} ${w / 2} 0 0 0 ${p(tx - nx, ty - ny)}L${p(cx - nx, cy - ny)}Z`;
    })
    .join("");

/// A dial key's legend on the Edge B series: the digit above its letters (the 1 and
/// 0 keys have none, and their digits sit as if they had); the star and
/// pound in the middle.
const edgeBLegend = (d: string): Legend =>
  d === "*"
    ? { icon: "edge-b-star" }
    : d === "#"
      ? { digit: d, under: true }
      : { digit: d, letters: letters[d] ?? "", under: true };

/// The Edge B series (see the top of this file); `rightLineKeys` for the
/// B30's line keys 3 and 4.
function edgeB(rightLineKeys: boolean): Panel {
  const keys: PanelKey[] = [];
  const glass = "#050506";
  const rim = "#111113";
  const face = "#46464c";
  const gray = "#57565d";
  const ink = "#ececee";
  const display = { x: 651, y: 348, w: 317, h: 154 };
  const mid = display.x + display.w / 2;

  // Line keys, each with its lamp between it and the display; the B30's
  // right ones mirror the left.
  const lineX = [573.5, ...(rightLineKeys ? [2 * mid - 573.5] : [])];
  const ledX = [607, 2 * mid - 621];
  lineX.forEach((cx, c) =>
    [396.5, 441.5].forEach((cy, i) =>
      keys.push({
        key: key(K.LINE, 2 * c + i + 1),
        cx,
        cy,
        w: 47,
        h: 17,
        r: 8.5,
        fill: gray,
        lamp: true,
        led: { d: rect(ledX[c], cy - 0.5, 14, 5, 2), off: "#1c1d1f" },
      }),
    ),
  );

  // Soft keys: one bar, cut in four.
  const soft: [number, number][] = [
    [654, 734],
    [740, 809],
    [816, 884],
    [891, 972],
  ];
  soft.forEach(([x0, x1], i) =>
    keys.push({
      key: key(K.SOFT, i + 1),
      cx: (x0 + x1) / 2,
      cy: 557,
      w: x1 - x0,
      h: 19,
      r: 3,
      fill: gray,
      bare: true,
    }),
  );
  keys.push({
    key: key(K.BLF_PAGE_RIGHT),
    name: "More",
    cx: 1049,
    cy: 558.5,
    w: 46,
    h: 17,
    r: 8.5,
    fill: "#68676e",
    ink: "#26262a",
    legend: { icon: "edge-b-more" },
    size: 28,
  });

  // Navigation: four directions on a ring around the Select key, with
  // Back and Home either side.
  const nav = { x: 812, y: 720 };
  const arrows: [K, string, number, number][] = [
    [K.UP, "up", 0, -1],
    [K.LEFT, "left", -1, 0],
    [K.RIGHT, "right", 1, 0],
    [K.DOWN, "down", 0, 1],
  ];
  arrows.forEach(([kind, icon, dx, dy]) =>
    keys.push({
      key: key(kind),
      cx: nav.x + dx * 57,
      cy: nav.y + dy * 57,
      w: 30,
      h: 30,
      r: 15,
      fill: face,
      ink: "#85858b",
      legend: { icon },
      size: 11,
      bare: true,
    }),
  );
  keys.push({
    key: key(K.SELECT),
    cx: nav.x,
    cy: nav.y,
    w: 60,
    h: 60,
    r: 30,
    fill: "#a6a6a9",
    ink: "#5b5b60",
    legend: { icon: "edge-b-select" },
    size: 36,
  });

  // Round keys: center, face radius, icon, size.  Each sits in a dark rim
  // 3 units wide.
  const rows = [863, 957, 1050, 1144];
  const round: [K, number, number, number, string, number, string?][] = [
    [K.CANCEL, 692, nav.y, 25.5, "edge-b-back", 26],
    [K.MENU, 931, nav.y, 25.5, "edge-b-home", 26, "Home"],
    [K.HOLD, 574, rows[0], 27.5, "edge-b-hold", 34],
    [K.TRANSFER, 574, rows[1], 27.5, "edge-b-xfer", 34],
  ];
  const audio: [K, number, string][] = [
    [K.HEADSET, rows[0], "edge-b-headset"],
    [K.SPEAKER, rows[1], "edge-b-speaker"],
    [K.MUTE, rows[3], "edge-b-mute"],
  ];
  round.forEach(([kind, cx, cy, r, icon, size, name]) =>
    keys.push({
      key: key(kind),
      name,
      cx,
      cy,
      w: 2 * r,
      h: 2 * r,
      r,
      fill: face,
      ink,
      legend: { icon },
      size,
    }),
  );
  // Headset, Speaker, and Mute: the lamp is a ring in the key.
  audio.forEach(([kind, cy, icon]) =>
    keys.push({
      key: key(kind),
      cx: 1050,
      cy,
      w: 58,
      h: 58,
      r: 29,
      fill: face,
      ink,
      legend: { icon },
      size: 28,
      lamp: true,
      led: { d: circle(1050, cy, 28.5) + circle(1050, cy, 23.5), off: "#2b2b30" },
    }),
  );
  const dialX = [702, 813, 924];
  digits.forEach((d, i) =>
    keys.push({
      key: dialKey(d),
      cx: dialX[i % 3],
      cy: rows[Math.floor(i / 3)],
      w: 63,
      h: 63,
      r: 31.5,
      fill: face,
      ink,
      legend: edgeBLegend(d),
      size: 26,
    }),
  );

  // Volume: one rocker, + at the top and − at the bottom.
  const volume = { x: 548, y: 1020, w: 56, h: 158 };
  const volMid = volume.y + volume.h / 2;
  const vol: [K, string, number][] = [
    [K.VOLUME_UP, "edge-b-plus", 1052],
    [K.VOLUME_DOWN, "edge-b-minus", 1145],
  ];
  vol.forEach(([kind, icon, cy]) =>
    keys.push({
      key: key(kind),
      cx: volume.x + volume.w / 2,
      cy,
      w: volume.w,
      h: 2 * Math.abs(cy - volMid),
      r: 3,
      fill: face,
      ink,
      legend: { icon },
      size: 20,
      bare: true,
    }),
  );

  // The handset as seen straight on (the top of this file says how its
  // shape was found): straight sides, a squarish earpiece end with a
  // slight crown, and a rounder mouthpiece end, where the cord leaves.
  // The grille: Y-shaped holes in staggered rows 16 apart, in a regular
  // hexagon with pointed ends whose slanted edges run along the holes'
  // diagonals, so the five holes of its right side show beside the
  // handset, 32 apart.
  const [gx, gy] = [320.45, 658.5];
  const grille: string[] = [];
  for (let m = -9; m <= 9; m++) {
    const half = (Math.min(72, 144 - 16 * Math.abs(m)) * 27.75) / 16;
    for (let j = -7; j <= 7; j++) {
      const dx = (m % 2 ? 0 : 9.25) + 18.5 * j;
      if (Math.abs(dx) <= half) grille.push(yHole(gx + dx, gy + 16 * m));
    }
  }

  const hs = { x: 196, y: 94, w: 248, h: 1116 };
  const [x0, x1, y0, y1, hx] = [hs.x, hs.x + hs.w, hs.y, hs.y + hs.h, hs.x + hs.w / 2];
  const handset: Panel["handset"] = {
    ...hs,
    fill: "#2b2b2e",
    d: `M${x0} ${y0 + 124}C${x0} ${y0 + 55} ${x0 + 25} ${y0 + 4} ${x0 + 80} ${y0 + 3}
      Q${hx} ${y0 - 3} ${x1 - 80} ${y0 + 3}C${x1 - 25} ${y0 + 4} ${x1} ${y0 + 55} ${x1} ${y0 + 124}
      V${y1 - 124}C${x1} ${y1 - 49} ${x1 - 20} ${y1} ${x1 - 60} ${y1}
      H${x0 + 60}C${x0 + 20} ${y1} ${x0} ${y1 - 49} ${x0} ${y1 - 124}Z`,
    cord: { d: `M${hx} ${y1 - 4}V1345`, w: 12 },
    // Clear of the body's left edge.
    lift: x1 - 133 + 14,
  };
  // The handset's outline from `top` down to its mouthpiece end, `i` inside
  // it.
  const lowerEnd = (top: number, i: number) => {
    const [l, r, b] = [x0 + i, x1 - i, y1 - i];
    return `M${l} ${top + 24}Q${l} ${top} ${l + 24} ${top}H${r - 24}Q${r} ${top} ${r} ${top + 24}
      V${y1 - 124}C${r} ${b - 49} ${r - 20} ${b} ${r - 60} ${b}
      H${l + 60}C${l + 20} ${b} ${l} ${b - 49} ${l} ${y1 - 124}Z`;
  };
  return {
    // Room on the left for the handset lifted out of its cradle.
    viewBox: [-150, 30, 1302, 1310],
    // Twice the display's pixels: at one, 132 is too narrow to read.
    unit: (2 * 132) / display.w,
    shapes: [
      { d: rect(133, 193, 989, 1035, 36), fill: "#38383b" },
      // The pockets the handset's ends rest in: rims just inside the
      // handset's outline, so the seated handset hides them, and walls
      // down to floors inside the rims.  The grille is on the base between.
      { d: rect(x0 + 1, 201, hs.w - 2, 253, 24), fill: "#303033", stroke: "#2a2a2d" },
      { d: rect(x0 + 12, 215, hs.w - 24, 225, 18), fill: "#28282b" },
      { d: lowerEnd(956, 1), fill: "#303033", stroke: "#2a2a2d" },
      { d: lowerEnd(970, 12), fill: "#28282b" },
      { d: grille.join(""), fill: "#1a1a1c" },
      // Upper panel: glossy black.
      { d: "M505 614V278Q505 248 535 248H1082Q1112 248 1112 278V614Z", fill: glass, gloss: true },
      // Lower panel: matte, lighter than the body, and a step in its top
      // edge under the Page key.
      { d: "M505 614H1112V1176Q1112 1206 1082 1206H535Q505 1206 505 1176Z", fill: "#56555b" },
      { d: rect(1026, 614, 46, 5, 1), fill: "#141416" },
      // The soft keys' bar, and the cuts between the keys.
      { d: rect(654, 547.5, 318, 19, 9.5), fill: gray },
      ...soft.slice(1).map(([x0], i) => ({
        d: rect(soft[i][1], 545, x0 - soft[i][1], 23, 0),
        fill: glass,
      })),
      // The navigation ring and the rims of the round keys.
      { d: circle(nav.x, nav.y, 80), fill: rim },
      { d: circle(nav.x, nav.y, 72), fill: "#4a4a50" },
      { d: circle(nav.x, nav.y, 34), fill: rim },
      ...round.map(([, cx, cy, r]) => ({ d: circle(cx, cy, r + 3), fill: rim })),
      ...audio.map(([, cy]) => ({ d: circle(1050, cy, 32), fill: rim })),
      ...digits.map((_, i) => ({
        d: circle(dialX[i % 3], rows[Math.floor(i / 3)], 34.5),
        fill: rim,
      })),
      // The volume rocker, in its rim.
      {
        d: rect(volume.x - 3, volume.y - 3, volume.w + 6, volume.h + 6, volume.w / 2 + 3),
        fill: rim,
      },
      { d: rect(volume.x, volume.y, volume.w, volume.h, volume.w / 2), fill: face },
    ],
    lines: [],
    lineColor: "none",
    display,
    // The status lamp: a bar in the body's top edge.
    mwi: { d: rect(649, 224, 316, 12, 6), off: "#4b3d3e" },
    handset,
    keys,
  };
}

// ------------------------------------------------------------------- VVX

type Rect = [number, number, number, number];
type VvxKey = {
  id: string;
  rect: Rect;
  shape: string;
  corner_radius?: number | null;
  label?: string | null;
  letters?: string | null;
  icon?: string | null;
  well?: Rect | null;
  led: { where: "dot" | "lens" | "key" | "ring"; rect: Rect | null } | null;
};
type VvxData = {
  layout: string;
  body: {
    width: number;
    height: number;
    console: {
      rect: Rect;
      top_radius?: number;
      bottom_radius?: number;
      parting_inset?: number;
      side_rails?: Rect[];
    };
    cradle: {
      rect: Rect;
      hook_housing?: Rect;
      hook_pocket?: Rect;
      hookswitch: Rect;
      tab?: Rect;
      cup: Rect;
    };
    display_panel?: Rect;
    center_panel?: { rect: Rect; logo_band: Rect; keypad_panel: Rect };
    keypad_panel?: { rect: Rect; nav_well: Rect; nav_bar: Rect; mute_groove: Rect };
    leaders?: Rect[];
  };
  display: { window: Rect; resolution: [number, number]; active?: Rect; glass?: Rect };
  speaker_grille: {
    rect: Rect;
    holes?: {
      diameter: number;
      first: [number, number];
      pitch: [number, number];
      columns: number;
      rows: number;
      stagger: boolean;
    };
  };
  mwi: { rect: Rect };
  handset: { rect: Rect; corner_radius: number };
  keys: VvxKey[];
};

/// What assets/vvx-front-panels.json leaves out, from the RE notes: the
/// body's color; the side rails' and the display panel's where they differ
/// from the body's; the rims around the keys; and whether grooves join the
/// line keys to the display panel.
type VvxTrim = { body: string; rails?: string; panel?: string; rims?: boolean; grooves?: boolean };

const VVX_CHARCOAL = "#2f3034";
const VVX_BLACK = "#202124";
const VVX_SILVER = "#a9adb2";

/// By entry, then by layout.
const vvxTrims: Record<string, VvxTrim> = {
  vvx300: { body: VVX_CHARCOAL, rims: true, grooves: true },
  vvx400: { body: VVX_CHARCOAL, rails: VVX_SILVER, rims: true, grooves: true },
  vvx500: { body: VVX_BLACK, rails: VVX_SILVER },
  vvx600: { body: VVX_BLACK, rails: VVX_SILVER },
  vvx150: { body: VVX_BLACK },
  vvx250: { body: VVX_BLACK },
  vvx350: { body: VVX_BLACK },
  vvx450: { body: VVX_BLACK },
  vvx101: { body: VVX_BLACK, rims: true },
  vvx201: { body: VVX_BLACK, panel: VVX_SILVER, rims: true },
};

/// Units per millimeter: at one, the keys' outlines and the printed lines
/// would be as thick as the other drawings' are thin.
const VVX_MM = 4;

const vvxKeys: Record<string, K> = {
  home: K.MENU,
  back: K.CANCEL,
  nav_up: K.UP,
  nav_down: K.DOWN,
  nav_left: K.LEFT,
  nav_right: K.RIGHT,
  select: K.SELECT,
  dial_star: K.STAR,
  dial_pound: K.POUND,
  transfer: K.TRANSFER,
  messages: K.MESSAGES,
  hold: K.HOLD,
  headset: K.HEADSET,
  speaker: K.SPEAKER,
  mute: K.MUTE,
  vol_down: K.VOLUME_DOWN,
  vol_up: K.VOLUME_UP,
};

/// Each icon of the JSON as a legend icon, and the icon's size
/// (millimeters).
const vvxIcons: Record<string, [string, number]> = {
  home: ["vvx-home", 6],
  "chevron-up": ["vvx-up", 3.4],
  "chevron-down": ["vvx-down", 3.4],
  "chevron-left": ["vvx-left", 3.4],
  "chevron-right": ["vvx-right", 3.4],
  dot: ["vvx-dot", 2.2],
  square: ["vvx-square", 4.4],
  transfer: ["vvx-xfer", 6.6],
  envelope: ["vvx-msgs", 6],
  hold: ["vvx-hold", 6.6],
  headset: ["vvx-headset", 5],
  speaker: ["vvx-speaker", 5],
  "mic-slash": ["vvx-mute", 6.4],
};
/// Legends of the keys whose label is drawn.
const vvxLabels: Record<string, [string, number]> = {
  "*": ["asterisk", 3.4],
  "-": ["minus", 2.6],
  "+": ["plus", 2.6],
};

/// A rectangle with each corner rounded by its own radius: top left, top
/// right, bottom right, bottom left.
const rect4 = (x: number, y: number, w: number, h: number, [a, b, c, d]: number[]) =>
  `M${x + a} ${y}H${x + w - b}Q${x + w} ${y} ${x + w} ${y + b}V${y + h - c}Q${x + w} ${y + h} ${x + w - c} ${y + h}H${x + d}Q${x} ${y + h} ${x} ${y + h - d}V${y + a}Q${x} ${y} ${x + a} ${y}Z`;

/// A convex polygon with its corners rounded by `r`.
function roundedPolygon(pts: [number, number][], r: number): string {
  const n = pts.length;
  const cuts = pts.map((v, i) => {
    const [p, q] = [pts[(i + n - 1) % n], pts[(i + 1) % n]];
    const lp = Math.hypot(p[0] - v[0], p[1] - v[1]);
    const lq = Math.hypot(q[0] - v[0], q[1] - v[1]);
    const u = [(p[0] - v[0]) / lp, (p[1] - v[1]) / lp];
    const w = [(q[0] - v[0]) / lq, (q[1] - v[1]) / lq];
    const half = Math.acos(Math.min(1, u[0] * w[0] + u[1] * w[1])) / 2;
    const t = Math.min(r / Math.tan(half), lp / 2, lq / 2);
    return { v, a: [v[0] + u[0] * t, v[1] + u[1] * t], b: [v[0] + w[0] * t, v[1] + w[1] * t] };
  });
  return `${cuts.map((c, i) => `${i ? "L" : "M"}${c.a[0]} ${c.a[1]}Q${c.v[0]} ${c.v[1]} ${c.b[0]} ${c.b[1]}`).join("")}Z`;
}

/// The outline of a key of `shape` in the box (x, y, w, h), with corner
/// radius `r`, grown by `g`.  A triangle has its right angle at the bottom
/// right.
function vvxOutline(shape: string, [x, y, w, h]: Rect, r: number, g = 0): string {
  if (shape === "circle") return circle(x + w / 2, y + h / 2, w / 2 + g);
  if (shape === "triangle") {
    const l = Math.hypot(w, h);
    return roundedPolygon(
      [
        [x + w + g, y + h - ((w + g) * h + g * l) / w],
        [x + w + g, y + h + g],
        [x - (g * l + g * w) / h, y + h + g],
      ],
      r + g,
    );
  }
  return rect(x - g, y - g, w + 2 * g, h + 2 * g, Math.min(r + g, h / 2 + g, w / 2 + g));
}

/// A part of a ring around (cx, cy) between radii r0 and r1, from angle a0
/// to a1 (radians, clockwise from the right).
function wedge(cx: number, cy: number, r0: number, r1: number, a0: number, a1: number): string {
  const p = (r: number, a: number) => `${cx + r * Math.cos(a)} ${cy + r * Math.sin(a)}`;
  return `M${p(r1, a0)}A${r1} ${r1} 0 0 1 ${p(r1, a1)}L${p(r0, a1)}A${r0} ${r0} 0 0 0 ${p(r0, a0)}Z`;
}

/// A VVX front panel (see the top of this file) from its entry in
/// assets/vvx-front-panels.json.  The body is bowed (its console's top and
/// bottom edges are arcs) or a rounded rectangle; the cradle has a hook
/// housing or a hook pocket; a center panel or a keypad panel, and a
/// grille of slots or of holes, are drawn where the entry has them.
function vvx(data: VvxData, trim: VvxTrim, unit: number): Panel {
  const s = VVX_MM;
  const sc = (r: Rect) => r.map((v) => v * s) as Rect;
  const body = data.body;
  const con = body.console;
  const [bw, bh] = [body.width * s, body.height * s];
  const [cx0, cy0, cw, ch] = sc(con.rect);
  const cx1 = cx0 + cw;
  const mid = cx0 + cw / 2;
  const bowed = con.top_radius !== undefined && con.bottom_radius !== undefined;
  const [rt, rb] = [(con.top_radius ?? 0) * s, (con.bottom_radius ?? 0) * s];
  /// The console's top and bottom edges: arcs, the top's apex at cy0, or
  /// straight.
  const top = (x: number) => (bowed ? cy0 + rt - Math.sqrt(rt * rt - (x - mid) ** 2) : cy0);
  const bottom = (x: number) =>
    bowed ? cy0 + ch - rb + Math.sqrt(rb * rb - (x - mid) ** 2) : cy0 + ch;
  const topEdge = (x0: number, x1: number) =>
    bowed ? `M${x0} ${top(x0)}A${rt} ${rt} 0 0 1 ${x1} ${top(x1)}` : `M${x0} ${cy0}H${x1}`;
  /// The flat body's corners.
  const bodyR = 2 * s;
  /// A panel across the console from the top edge down to y1 (without y1,
  /// to the bottom edge), its lower corners rounded by `r`; on the flat
  /// body, a corner at the body's corner follows the body's.
  const band = (x0: number, x1: number, y1?: number, r = 0) => {
    if (!bowed) {
      const at = (x: number) => (Math.abs(x - bw) < s ? bodyR : 0);
      const y = y1 ?? cy0 + ch;
      const low = (x: number) => (y1 === undefined ? at(x) : r);
      return rect4(x0, cy0, x1 - x0, y - cy0, [at(x0), at(x1), low(x1), low(x0)]);
    }
    if (y1 === undefined)
      return `${topEdge(x0, x1)}V${bottom(x1)}A${rb} ${rb} 0 0 1 ${x0} ${bottom(x0)}Z`;
    return `${topEdge(x0, x1)}V${y1 - r}Q${x1} ${y1} ${x1 - r} ${y1}H${x0 + r}Q${x0} ${y1} ${x0} ${y1 - r}Z`;
  };

  const RIM = "#4b4d51";
  const RAIL_RIM = "#cfd2d5";
  const KEY = "#161719";
  const CRADLE = "#343539";
  const DARK = "#2a2b2f";
  const shapes: Shape[] = [];

  // The cradle: behind the bowed console, or sunk in the flat body.
  const cradle = body.cradle;
  const [ax, ay, aw, ah] = sc(cradle.rect);
  if (bowed) {
    shapes.push({ d: rect(ax, ay, aw, ah, 3 * s), fill: CRADLE });
  } else {
    shapes.push({ d: rect(0, 0, bw, bh, bodyR), fill: trim.body });
    shapes.push({ d: rect4(ax, ay, aw, ah, [bodyR, 0, 0, bodyR]), fill: CRADLE });
    shapes.push({ d: `M${ax + aw} ${ay}V${ay + ah}`, fill: "none", stroke: "#1c1d20" });
  }
  if (cradle.hook_housing) shapes.push({ d: rect(...sc(cradle.hook_housing), 4 * s), fill: DARK });
  if (cradle.hook_pocket) {
    const [x, y, w, h] = sc(cradle.hook_pocket);
    shapes.push({ d: rect4(x, y, w, h, [0, 0, 4 * s, 4 * s]), fill: DARK });
  }
  if (cradle.tab)
    shapes.push({ d: rect(...sc(cradle.tab), 1.5 * s), fill: "#2e2f33", stroke: "#1e1f22" });
  shapes.push({ d: rect(...sc(cradle.hookswitch), 1.2 * s), fill: "#202124" });

  // The grille: holes in rows, every other row shifted half a column and
  // one hole short; or a rounded triangle, point down and sides bowed in,
  // of slots that run along its outline.
  const [gx, gy, gw, gh] = sc(data.speaker_grille.rect);
  const holes = data.speaker_grille.holes;
  if (holes) {
    const [hx0, hy0] = holes.first.map((v) => v * s);
    const [px, py] = holes.pitch.map((v) => v * s);
    const d = Array.from({ length: holes.rows }, (_, row) => {
      const shift = holes.stagger && row % 2 === 1;
      return Array.from({ length: holes.columns - (shift ? 1 : 0) }, (_, col) =>
        circle(hx0 + (col + (shift ? 0.5 : 0)) * px, hy0 + row * py, (holes.diameter * s) / 2),
      ).join("");
    }).join("");
    shapes.push({ d, fill: "#111214" });
  } else {
    const [gcx, gcy] = [gx + gw / 2, gy + gh / 2];
    const triangle = (k: number, reverse: boolean) => {
      const v: [number, number][] = [
        [-0.58, -0.46],
        [0.58, -0.46],
        [0, 0.6],
      ].map(([x, y]) => [gcx + x * gw * k, gcy - 0.08 * gh + (y + 0.08) * gh * k]);
      if (reverse) v.reverse();
      const at = (a: [number, number], b: [number, number], t: number) =>
        `${a[0] + (b[0] - a[0]) * t} ${a[1] + (b[1] - a[1]) * t}`;
      const t = 0.36;
      const c = [gcx, gcy - 0.08 * gh] as const;
      const sides = v
        .map((p, i) => {
          const n = v[(i + 1) % 3];
          const prev = v[(i + 2) % 3];
          const ctl: [number, number] = [
            c[0] + ((p[0] + n[0]) / 2 - c[0]) * 0.9,
            c[1] + ((p[1] + n[1]) / 2 - c[1]) * 0.9,
          ];
          const start = i === 0 ? `M${at(p, prev, t)}` : "";
          return `${start}Q${p[0]} ${p[1]} ${at(p, n, t)}Q${ctl[0]} ${ctl[1]} ${at(n, p, t)}`;
        })
        .join("");
      return `${sides}Z`;
    };
    const ribs = Array.from({ length: 7 }, (_, i) => {
      const k = 1 - (i + 1) * 0.12;
      return triangle(k + 0.065, false) + triangle(k, true);
    }).join("");
    shapes.push({ d: triangle(1, false), fill: "#111214" }, { d: ribs, fill: CRADLE });
  }

  // The cup: on the bowed body a tongue, narrow and round at the top,
  // widening to the bottom; on the flat body a rounded pocket.
  const [kx, ky, kw, kh] = sc(cradle.cup);
  const kr = 3 * s;
  shapes.push({
    d: bowed
      ? `M${kx} ${ky + kh - kr}C${kx} ${ky + kh * 0.35} ${kx + kw * 0.2} ${ky} ${kx + kw / 2} ${ky}` +
        `C${kx + kw * 0.8} ${ky} ${kx + kw} ${ky + kh * 0.35} ${kx + kw} ${ky + kh - kr}` +
        `Q${kx + kw} ${ky + kh} ${kx + kw - kr} ${ky + kh}H${kx + kr}Q${kx} ${ky + kh} ${kx} ${ky + kh - kr}Z`
      : rect(kx, ky, kw, kh, 8 * s),
    fill: DARK,
  });

  // The bowed console's outline, its corners rounded.
  const rc = 5 * s;
  if (bowed) {
    shapes.push({
      d:
        `M${cx0} ${top(cx0) + rc}Q${cx0} ${top(cx0)} ${cx0 + rc} ${top(cx0 + rc)}` +
        `A${rt} ${rt} 0 0 1 ${cx1 - rc} ${top(cx1 - rc)}Q${cx1} ${top(cx1)} ${cx1} ${top(cx1) + rc}` +
        `V${bottom(cx1) - rc}Q${cx1} ${bottom(cx1)} ${cx1 - rc} ${bottom(cx1 - rc)}` +
        `A${rb} ${rb} 0 0 1 ${cx0 + rc} ${bottom(cx0 + rc)}Q${cx0} ${bottom(cx0)} ${cx0} ${bottom(cx0) - rc}Z`,
      fill: trim.body,
    });
  }
  // A rail's ends follow the edges, kept clear of the rounded corners.
  /// How far the rounded corner drops below the edge, `d` in from the side.
  const corner = (d: number) => (d < rc ? rc - Math.sqrt(rc * rc - (rc - d) ** 2) : 0);
  const rails = (con.side_rails ?? []).map(sc);
  for (const [x, y, w, h] of rails) {
    const [outer, inner] =
      x < mid ? [Math.max(x, cx0 + 0.5 * s), x + w] : [Math.min(x + w, cx1 - 0.5 * s), x];
    const inset = (x: number, by: number) => by * s + corner(Math.min(x - cx0, cx1 - x));
    const t = (x: number, by: number) => Math.max(y, top(x) + inset(x, by));
    const b = (x: number, by: number) => Math.min(y + h, bottom(x) - inset(x, by));
    shapes.push({
      d: `M${outer} ${t(outer, 1.6)}L${inner} ${t(inner, 0.6)}L${inner} ${b(inner, 0.6)}L${outer} ${b(outer, 1.6)}Z`,
      fill: trim.rails ?? trim.body,
    });
  }
  if (con.parting_inset !== undefined) {
    const inset = con.parting_inset * s;
    shapes.push({
      d: [cx0 + inset, cx1 - inset]
        .map((x) => `M${x} ${top(x) + 1.2 * s}V${bottom(x) - 1.2 * s}`)
        .join(""),
      fill: "none",
      stroke: "#1c1d20",
    });
  }

  // The center column (VVX 500 and 600): the logo band, the glass, and the
  // keypad panel, all black.
  const center = body.center_panel;
  if (center) {
    const [x, , w] = sc(center.rect);
    const [, ly, , lh] = sc(center.logo_band);
    shapes.push({ d: band(x, x + w), fill: "#141517" });
    shapes.push({ d: `M${x} ${ly + lh}H${x + w}`, fill: "none", stroke: "#2b2c30" });
    shapes.push({ d: rect(...sc(center.keypad_panel), 1.5 * s), fill: "#0d0e0f", gloss: true });
  }
  // The keypad panel (VVX 150, 250, 350, and 450): the bar under Back and
  // Home, the well under the navigation ring, and the groove that cuts off
  // the corner Mute sits in.
  const keypad = body.keypad_panel;
  if (keypad) {
    const [x, y, w, h] = sc(keypad.rect);
    shapes.push({ d: rect4(x, y, w, h, [0, 0, x + w >= bw - s ? bodyR : 0, 0]), fill: "#26272a" });
    const [nx, ny, nw, nh] = sc(keypad.nav_bar);
    shapes.push({ d: rect(nx, ny, nw, nh, 2 * s), fill: "#161719" });
    const [wx, wy, ww] = sc(keypad.nav_well);
    shapes.push({ d: circle(wx + ww / 2, wy + ww / 2, ww / 2), fill: "#161719" });
    const [mx, my, mw, mh] = sc(keypad.mute_groove);
    shapes.push({ d: `M${mx} ${my + mh}L${mx + mw} ${my}`, fill: "none", stroke: "#111214" });
  }
  // The display panel: raised around the display, or the strip down to the
  // display.
  const panel = body.display_panel && sc(body.display_panel);
  if (panel) {
    const [px, py, pw, ph] = panel;
    shapes.push({
      d: band(px, px + pw, py + ph, 3 * s),
      fill: trim.panel ?? "#202124",
      gloss: true,
    });
  }
  const [wx, wy, ww, wh] = sc(data.display.window);
  shapes.push({ d: rect(wx, wy, ww, wh, 0.6 * s), fill: "#0b0c0d" });
  if (data.display.glass)
    shapes.push({ d: rect(...sc(data.display.glass), 0.6 * s), fill: "#08090a", gloss: true });
  const [resX, resY] = data.display.resolution;
  const [dx, dy, dw, dh] = data.display.active
    ? sc(data.display.active)
    : [wx, wy + (wh - (ww * resY) / resX) / 2, ww, (ww * resY) / resX];

  // The navigation ring around Select: the ring's outer radius reaches the
  // navigation keys' outer edges.
  const select = data.keys.find((k) => k.id === "select");
  const [scx, scy, sr] = select
    ? (([x, y, w]) => [x + w / 2, y + w / 2, w / 2])(sc(select.rect))
    : [0, 0, 0];
  const navKeys = data.keys.filter((k) => k.id.startsWith("nav_"));
  const ringR = Math.max(
    0,
    ...navKeys.map((k) => {
      const [x, y, w, h] = sc(k.rect);
      return Math.max(scy - y, y + h - scy, scx - x, x + w - scx);
    }),
  );
  const onRail = (x: number) => rails.some(([rx, , rw]) => rx <= x && x <= rx + rw);

  const keys: PanelKey[] = [];
  for (const k of data.keys) {
    const box = sc(k.rect);
    const [x, y, w, h] = box;
    const line = /^line(\d+)$/.exec(k.id);
    const soft = /^soft(\d)$/.exec(k.id);
    const digit = /^dial_(\d)$/.exec(k.id);
    const id: KeyId = line
      ? key(K.LINE, Number(line[1]))
      : soft
        ? key(K.SOFT, Number(soft[1]))
        : digit
          ? key(K.DIGIT, Number(digit[1]))
          : key(vvxKeys[k.id]);
    const r = k.shape === "circle" ? w / 2 : (k.corner_radius ?? 0) * s;
    const bare = ["ring-quarter", "ring-quarter-x", "rocker-half"].includes(k.shape);
    let [lx, ly] = [x + w / 2, y + h / 2];
    let d: string | undefined;
    if (k.shape === "triangle") {
      d = vvxOutline(k.shape, box, r);
      [lx, ly] = [x + w * 0.68, y + h * 0.68];
    } else if (k.shape === "ring-quarter-x") {
      const a = Math.atan2(ly - scy, lx - scx);
      d = wedge(scx, scy, sr + 0.9 * s, ringR, a - Math.PI / 4, a + Math.PI / 4);
    }
    const icon = k.icon ? vvxIcons[k.icon] : k.label ? vvxLabels[k.label] : undefined;
    const legend: Legend | undefined = icon
      ? { icon: icon[0] }
      : k.label
        ? { digit: k.label, letters: k.letters ?? undefined }
        : undefined;
    // A chevron on a key of its own (Back) is larger than on the ring.
    let size = icon && icon[1] * s;
    if (size && !bare && k.shape !== "triangle")
      size = Math.min(k.icon?.startsWith("chevron") ? 5.4 * s : size, 0.62 * Math.min(w, h));
    const led = k.led;
    let ledD: string | undefined;
    if (led?.where === "dot" && led.rect) {
      const [ex, ey, ew] = sc(led.rect);
      ledD = circle(ex + ew / 2, ey + ew / 2, ew / 2);
    } else if (led?.where === "lens" && led.rect) {
      const [ex, ey, ew, eh] = sc(led.rect);
      ledD = rect(ex, ey, ew, eh, eh / 2);
    } else if (led?.where === "ring") {
      ledD = vvxOutline(k.shape, box, r, 1.3 * s) + vvxOutline(k.shape, box, r, 0.3 * s);
    }
    keys.push({
      key: id,
      name: k.id === "home" ? "Home" : k.id === "back" ? "Back" : undefined,
      cx: lx,
      cy: ly,
      w,
      h,
      r,
      d,
      fill: KEY,
      ink:
        k.shape === "ring-quarter"
          ? "#8a8d92"
          : ["headset", "speaker", "mute"].includes(k.id)
            ? "#c3c6ca"
            : "#f2f3f4",
      legend,
      size,
      lamp: !!led,
      led: ledD ? { d: ledD, off: "#5a5d61" } : undefined,
      bare,
    });
    if (k.well) shapes.push({ d: vvxOutline(k.shape, sc(k.well), r, 0), fill: "#0e0f10" });
    else if (!bare && led?.where !== "ring" && (trim.rims || onRail(lx)))
      shapes.push({ d: vvxOutline(k.shape, box, r, 0.5 * s), fill: onRail(lx) ? RAIL_RIM : RIM });
  }

  if (select && ringR > 0) {
    if (trim.rims) shapes.push({ d: circle(scx, scy, ringR + 0.5 * s), fill: RIM });
    shapes.push({ d: circle(scx, scy, ringR), fill: KEY });
    shapes.push({ d: circle(scx, scy, sr + 0.9 * s), fill: "#0a0a0b" });
    if (navKeys.some((k) => k.shape === "ring-quarter-x"))
      shapes.push({
        d: [1, 3, 5, 7]
          .map((i) => {
            const [c, n] = [Math.cos((i * Math.PI) / 4), Math.sin((i * Math.PI) / 4)];
            return `M${scx + c * (sr + 0.9 * s)} ${scy + n * (sr + 0.9 * s)}L${scx + c * ringR} ${scy + n * ringR}`;
          })
          .join(""),
        fill: "none",
        stroke: "#000",
      });
  }
  // The volume rocker, across or upright, split between its halves.
  const vol = keys.filter((k) => k.key.kind === K.VOLUME_DOWN || k.key.kind === K.VOLUME_UP);
  if (vol.length === 2) {
    const v0 = Math.min(...vol.map((k) => k.cx - k.w / 2));
    const v1 = Math.max(...vol.map((k) => k.cx + k.w / 2));
    const u0 = Math.min(...vol.map((k) => k.cy - k.h / 2));
    const u1 = Math.max(...vol.map((k) => k.cy + k.h / 2));
    const across = v1 - v0 > u1 - u0;
    const vr = Math.min(v1 - v0, u1 - u0) / 2;
    if (trim.rims || onRail(v0))
      shapes.push({
        d: rect(v0 - 0.5 * s, u0 - 0.5 * s, v1 - v0 + s, u1 - u0 + s, vr + 0.5 * s),
        fill: onRail(v0) ? RAIL_RIM : RIM,
      });
    shapes.push({ d: rect(v0, u0, v1 - v0, u1 - u0, vr), fill: KEY });
    const split = across
      ? Math.max(...vol.map((k) => k.cx - k.w / 2))
      : Math.max(...vol.map((k) => k.cy - k.h / 2));
    shapes.push({
      d: across
        ? `M${split} ${u0 + 0.8 * s}V${u1 - 0.8 * s}`
        : `M${v0 + 0.8 * s} ${split}H${v1 - 0.8 * s}`,
      fill: "none",
      stroke: "#3a3c40",
    });
  }

  // Printed leaders from the line keys to the window, or grooves from the
  // line keys to the display panel.
  const leaders = body.leaders?.map(sc);
  const lines: [number, number, number, number][] = leaders
    ? leaders.map(([x, y, w, h]) =>
        w > h ? [x, y + h / 2, x + w, y + h / 2] : [x + w / 2, y, x + w / 2, y + h],
      )
    : trim.grooves && panel
      ? keys
          .filter((k) => k.key.kind === K.LINE)
          .map((k) =>
            k.cx < mid
              ? [k.cx + k.w / 2, k.cy, panel[0], k.cy]
              : [panel[0] + panel[2], k.cy, k.cx - k.w / 2, k.cy],
          )
      : [];

  const [hx, hy, hw, hh] = sc(data.handset.rect);
  const [mx, my, mw, mh] = sc(data.mwi.rect);
  // Room left of the cradle for the lifted handset, and below the body
  // for the cord.
  const x0 = hx - hw - 14 - 18 * s;
  const y0 = Math.min(hy, 0) - 8 * s;
  return {
    viewBox: [x0, y0, bw + 5.5 * s - x0, Math.max(bh + 9 * s, hy + hh + 0.5 * hw) - y0],
    unit,
    shapes,
    lines,
    lineColor: leaders ? "#55585c" : "#1b1c1e",
    display: { x: dx, y: dy, w: dw, h: dh },
    mwi: { d: rect(mx, my, mw, mh, Math.min(mw, mh) / 2), off: "#4d3436" },
    handset: { x: hx, y: hy, w: hw, h: hh, r: data.handset.corner_radius * s, fill: "#1e1f21" },
    keys,
  };
}

/// One scale for every VVX, so that each draws at its true size: the VVX
/// 400's display 1:1 with the display's pixels.
const vvxUnit = vvx400.display.resolution[0] / (vvx400.display.active[2] * VVX_MM);
/// The panel of an entry of assets/vvx-front-panels.json, named `name`.
const vvxPanel = (name: string, entry: unknown): Panel => {
  const data = entry as VvxData;
  return vvx(data, vvxTrims[name] ?? vvxTrims[data.layout], vvxUnit);
};

// ------------------------------------------------------------------- T5x

type T5xKey = {
  id: string;
  rect: number[];
  corner_radius: number;
  label?: string;
  letters?: string;
  icon?: string;
  /// The lamp's lens; `lit` for a key that lights whole.
  led?: number[];
  lit?: boolean;
};
type T5xData = {
  body: {
    width: number;
    height: number;
    cradle: { width: number; top: number };
    /// The body's top edge right of the cradle, under the display.
    step: number;
    corner_radius: number;
    strip: number[];
  };
  screen: { rect: number[]; corner_radius: number; neck: number[]; neck_silver?: boolean };
  cradle: {
    pocket: number[];
    hookswitch: number[];
    tab: number[];
    grille: { center: number[]; radius: number };
    cup: number[];
  };
  display: { active: number[] };
  mwi: { rect: number[] };
  handset: { rect: number[] };
  nav?: { center: number[]; radius: number };
  leaders?: number[][][];
  keys: T5xKey[];
};

const t5xKeys: Record<string, K> = { ...vvxKeys, redial: K.REDIAL };

/// Each icon or label of the JSON as a legend icon, and the icon's size
/// (millimeters).
const t5xIcons: Record<string, [string, number]> = {
  "triangle-up": ["t5x-up", 5],
  "triangle-down": ["t5x-down", 5],
  "triangle-left": ["t5x-left", 5],
  "triangle-right": ["t5x-right", 5],
  x: ["x", 2.8],
  headset: ["vvx-headset", 5.4],
  "mic-slash": ["vvx-mute", 5.6],
  envelope: ["t5x-msgs", 5.8],
  hold: ["vvx-hold", 6.2],
  redial: ["t5x-redial", 5.8],
  transfer: ["t5x-xfer", 6.6],
  speaker: ["vvx-speaker", 6],
  "-": ["minus", 2.4],
  "+": ["plus", 2.4],
};

/// The centers of the cradle grille's holes: concentric rings around one
/// hole, each with six more holes than the ring inside.
const t5xHoles = ([cx, cy]: number[], radius: number): [number, number][] =>
  Array.from({ length: 6 }, (_, ring) =>
    Array.from({ length: Math.max(1, ring * 6) }, (_, i): [number, number] => {
      const [r, a] = [(ring * radius) / 5.6, (i * Math.PI) / (3 * Math.max(1, ring))];
      return [cx + r * Math.sin(a), cy - r * Math.cos(a)];
    }),
  ).flat();

/// A T5x front panel (see the top of this file) from its entry in
/// assets/yealink-front-panels.json, at the VVX drawings' scale.
function t5x(data: T5xData): Panel {
  const s = VVX_MM;
  const sc = (r: number[]) => r.map((v) => v * s) as Rect;
  const { body, screen, cradle } = data;
  const [w, h, step, cw, top] = [
    body.width,
    body.height,
    body.step,
    body.cradle.width,
    body.cradle.top,
  ].map((v) => v * s);
  const r = body.corner_radius * s;
  const SLATE = "#464d58";
  const DEEP = "#333942";
  const DARK = "#262b32";
  const KEY = "#363d46";

  const [kx, ky, kw, kh] = sc(cradle.pocket);
  const [sx, sy, sw, sh] = sc(screen.rect);
  const [nx, nw] = screen.neck.map((v) => v * s);
  const [tx, ty, tw, th] = sc(body.strip);
  const shapes: Shape[] = [
    {
      d: rect(nx, sy + sh - 4 * s, nw, step - sy - sh + 6 * s, s),
      fill: screen.neck_silver ? "#b4b9be" : "#191d22",
    },
    {
      d:
        `M${r} ${top}H${cw - r}Q${cw} ${top} ${cw} ${top + r}V${step - 5 * s}Q${cw} ${step} ${cw + 5 * s} ${step}` +
        `H${w - r}Q${w} ${step} ${w} ${step + r}V${h - r}Q${w} ${h} ${w - r} ${h}H${r}Q0 ${h} 0 ${h - r}V${top + r}Q0 ${top} ${r} ${top}Z`,
      fill: SLATE,
    },
    { d: rect(kx, ky, kw, kh, 4 * s), fill: DEEP },
    { d: rect(...sc(cradle.tab), 1.5 * s), fill: SLATE, stroke: DARK },
    { d: rect(...sc(cradle.hookswitch), 1.5 * s), fill: DARK },
    {
      d: t5xHoles(cradle.grille.center, cradle.grille.radius)
        .map(([x, y]) => rect((x - 0.9) * s, (y - 1.4) * s, 1.8 * s, 2.8 * s, 0.9 * s))
        .join(""),
      fill: DARK,
    },
    { d: rect4(...sc(cradle.cup), [15 * s, 15 * s, 3 * s, 3 * s]), fill: DEEP },
    { d: rect4(tx, ty, tw, th, [s, s, 5.5 * s, 5.5 * s]), fill: "#d9dbdd" },
    { d: rect(sx, sy, sw, sh, screen.corner_radius * s), fill: "#3e4247" },
    { d: rect(sx + s, sy + s, sw - 2 * s, sh - 2 * s, 4.2 * s), fill: "#08090a", gloss: true },
  ];
  if (data.nav) {
    const [cx, cy] = data.nav.center.map((v) => v * s);
    shapes.push({ d: circle(cx, cy, data.nav.radius * s), fill: "#dbe2e6", stroke: DARK });
  }

  const keys = data.keys.map((k): PanelKey => {
    const box = sc(k.rect);
    const [x, y, kw, kh] = box;
    const numbered = /^(line|soft|dial_)(\d+)$/.exec(k.id);
    const kind = { line: K.LINE, soft: K.SOFT, dial_: K.DIGIT }[numbered?.[1] ?? ""];
    const dial = k.id.startsWith("dial_");
    const bare = k.id.startsWith("vol_");
    const r = k.corner_radius * s;
    if (dial) shapes.push({ d: rect(x, y + 0.9 * s, kw, kh, r), fill: "#eef1f3", stroke: DARK });
    const icon = t5xIcons[k.icon ?? k.label ?? ""];
    let legend: Legend | undefined;
    if (dial) legend = { digit: k.label ?? "", letters: k.letters, beside: true };
    else if (icon) legend = { icon: icon[0] };
    else if (k.label) legend = { text: k.label };
    return {
      key: kind === undefined ? key(t5xKeys[k.id]) : key(kind, Number(numbered?.[2])),
      cx: x + (bare ? kw * (k.id === "vol_down" ? 0.24 : 0.76) : kw / 2),
      cy: y + kh / 2,
      w: kw,
      h: kh,
      r,
      d: bare ? rect(...box, r) : undefined,
      fill: dial ? "#c4ccd3" : kind === undefined ? KEY : "#3f434d",
      ink: dial ? "#14171c" : "#f2f3f4",
      legend,
      size: (icon?.[1] ?? 3.4) * s,
      lamp: !!k.led || k.lit,
      led: k.led && { d: rect(...sc(k.led), 0.5 * s), off: "#757a7b" },
      bare,
    };
  });

  // The volume rocker: one bar, with a wedge between its two legends.
  const vol = data.keys.filter((k) => k.id.startsWith("vol_")).map((k) => sc(k.rect));
  const [vx, vy, , vh] = vol[0];
  const vw = vol[1][0] + vol[1][2] - vx;
  shapes.push(
    { d: rect(vx, vy, vw, vh, 1.6 * s), fill: KEY, stroke: DARK },
    {
      d: `M${vx + vw * 0.32} ${vy + vh * 0.62}L${vx + vw * 0.68} ${vy + vh * 0.3}V${vy + vh * 0.62}Z`,
      fill: "#f2f3f4",
    },
  );

  const [hx, hy, hw, hh] = sc(data.handset.rect);
  const x0 = hx - hw - 14 - 14 * s;
  const y0 = Math.min(0, hy) - 6 * s;
  const [ha, hb] = [2 * s, 4 * s];
  return {
    viewBox: [x0, y0, w + 5 * s - x0, h + 14 * s - y0],
    unit: vvxUnit,
    shapes,
    lines: (data.leaders ?? []).flatMap((points) =>
      points.slice(1).map(([x, y], i): [number, number, number, number] => {
        const [px, py] = points[i];
        return [px * s, py * s, x * s, y * s];
      }),
    ),
    lineColor: "#d5d8db",
    display: (([x, y, w, h]) => ({ x, y, w, h }))(sc(data.display.active)),
    mwi: { d: rect(...sc(data.mwi.rect), 0.4 * s), off: "#8d9196" },
    handset: {
      x: hx,
      y: hy,
      w: hw,
      h: hh,
      fill: "#4d5562",
      // Narrower toward the mouthpiece.
      d:
        `M${hx + hb} ${hy}H${hx + hw - hb}Q${hx + hw} ${hy} ${hx + hw} ${hy + hb}L${hx + hw - ha} ${hy + hh - hb}Q${hx + hw - ha} ${hy + hh} ${hx + hw - ha - hb} ${hy + hh}` +
        `H${hx + ha + hb}Q${hx + ha} ${hy + hh} ${hx + ha} ${hy + hh - hb}L${hx} ${hy + hb}Q${hx} ${hy} ${hx + hb} ${hy}Z`,
    },
    keys,
  };
}

const two: Labeled[][] = [
  [
    [K.MESSAGES, "msgs"],
    [K.TRANSFER, "xfer"],
  ],
  [
    [K.REDIAL, "redial"],
    [K.HOLD, "hold"],
  ],
];
const three: Labeled[][] = [
  [
    [K.MESSAGES, "msgs"],
    [K.TRANSFER, "xfer"],
    [K.CONFERENCE, "conf"],
  ],
  [
    [K.REDIAL, "redial"],
    [K.HOLD, "hold"],
    [K.INFO, "info"],
  ],
];

export const panels: Partial<Record<Model, Panel>> = {
  [Model.D40]: oldFamily({ lineKeys: 2, features: two, words: true }, layouts.D40),
  [Model.D45]: oldFamily({ lineKeys: 2, features: two, words: true }, layouts.D40),
  [Model.D50]: oldFamily({ lineKeys: 4, features: three, words: true, wing: "paper" }, layouts.D50),
  [Model.D70]: oldFamily(
    {
      lineKeys: 6,
      features: three,
      words: false,
      top: [
        [K.APPS, "apps"],
        [K.CONTACTS, "dir"],
        [K.MENU, "menu"],
      ],
      beside: [K.STATUS, "status"],
      wing: "display",
    },
    layouts.D70,
  ),
  [Model.D60]: newFamily(2, false),
  [Model.D62]: newFamily(2, false),
  [Model.D65]: newFamily(6, true),
  [Model.D80]: d80(),
  [Model.B10]: edgeB(false),
  [Model.B20]: edgeB(false),
  [Model.B30]: edgeB(true),
  [Model.VVX300]: vvxPanel("vvx300", vvx300),
  [Model.VVX310]: vvxPanel("vvx310", vvx310),
  [Model.VVX400]: vvxPanel("vvx400", vvx400),
  [Model.VVX410]: vvxPanel("vvx410", vvx410),
  [Model.VVX301]: vvxPanel("vvx301", vvx301),
  [Model.VVX311]: vvxPanel("vvx311", vvx311),
  [Model.VVX401]: vvxPanel("vvx401", vvx401),
  [Model.VVX411]: vvxPanel("vvx411", vvx411),
  [Model.VVX250]: vvxPanel("vvx250", vvx250),
  [Model.VVX350]: vvxPanel("vvx350", vvx350),
  [Model.VVX450]: vvxPanel("vvx450", vvx450),
  [Model.VVX101]: vvxPanel("vvx101", vvx101),
  [Model.VVX150]: vvxPanel("vvx150", vvx150),
  [Model.VVX201]: vvxPanel("vvx201", vvx201),
  [Model.VVX500]: vvxPanel("vvx500", vvx500),
  [Model.VVX600]: vvxPanel("vvx600", vvx600),
  [Model.T54]: t5x(t54w),
  [Model.T54W]: t5x(t54w),
  [Model.T57]: t5x(t57w),
  [Model.T57W]: t5x(t57w),
  [Model.T53]: t5x(t53w),
  [Model.T53W]: t5x(t53w),
  [Model.T53C]: t5x(t53c),
};
