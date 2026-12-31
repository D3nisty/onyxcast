// Makes a font's equally wide digits (OpenType feature `tnum`) its normal
// ones, so running times and levels don't jump: Slint can't switch font
// features on. Only the character map changes.
//
//   node tools/tabular-digits.mjs <in.ttf> <out.ttf>
//
// The bundled Sofia Sans Semi Condensed was made with it from
// https://github.com/google/fonts/tree/main/ofl/sofiasanssemicondensed
import fs from "node:fs";

const [source, target] = process.argv.slice(2);
if (!target) {
  console.error("usage: node tools/tabular-digits.mjs <in.ttf> <out.ttf>");
  process.exit(2);
}
const font = fs.readFileSync(source);
const u16 = (o) => font.readUInt16BE(o);
const u32 = (o) => font.readUInt32BE(o);

const tables = {};
for (let i = 0; i < u16(4); i++) {
  const record = 12 + 16 * i;
  tables[font.toString("latin1", record, record + 4)] = {
    record,
    offset: u32(record + 8),
    length: u32(record + 12),
  };
}

/** The glyphs of a coverage table, in order. */
function coverage(o) {
  const glyphs = [];
  for (let i = 0; i < u16(o + 2); i++) {
    if (u16(o) === 1) {
      glyphs.push(u16(o + 4 + 2 * i));
    } else {
      const [first, last] = [u16(o + 4 + 6 * i), u16(o + 6 + 6 * i)];
      for (let g = first; g <= last; g++) glyphs.push(g);
    }
  }
  return glyphs;
}

/** What `tnum` replaces: glyph → glyph. */
function tabular() {
  const gsub = tables.GSUB.offset;
  const features = gsub + u16(gsub + 6);
  const lookups = gsub + u16(gsub + 8);
  const swaps = new Map();
  for (let i = 0; i < u16(features); i++) {
    const record = features + 2 + 6 * i;
    if (font.toString("latin1", record, record + 4) !== "tnum") continue;
    const feature = features + u16(record + 4);
    for (let j = 0; j < u16(feature + 2); j++) {
      const lookup = lookups + u16(lookups + 2 + 2 * u16(feature + 4 + 2 * j));
      for (let k = 0; k < u16(lookup + 4); k++) {
        let table = lookup + u16(lookup + 6 + 2 * k);
        let kind = u16(lookup);
        if (kind === 7) {
          kind = u16(table + 2);
          table += u32(table + 4);
        }
        if (kind !== 1) continue;
        coverage(table + u16(table + 2)).forEach((glyph, n) => {
          const to = u16(table) === 1 ? (glyph + u16(table + 4)) & 0xffff : u16(table + 6 + 2 * n);
          swaps.set(glyph, to);
        });
      }
    }
  }
  return swaps;
}

const swaps = tabular();
const cmap = tables.cmap.offset;
const done = new Set();
for (let i = 0; i < u16(cmap + 2); i++) {
  const sub = cmap + u32(cmap + 8 + 8 * i);
  if (done.has(sub)) continue;
  done.add(sub);
  if (u16(sub) === 4) {
    const n = u16(sub + 6) / 2;
    for (let s = 0; s < n; s++) {
      const [end, start] = [u16(sub + 14 + 2 * s), u16(sub + 16 + 2 * n + 2 * s)];
      if (end < 0x30 || start > 0x39) continue;
      if (start !== 0x30 || end !== 0x39) throw new Error("the digits share a segment with others");
      const delta = sub + 16 + 4 * n + 2 * s;
      if (u16(sub + 16 + 6 * n + 2 * s) !== 0) throw new Error("the digits use a glyph array");
      const to = [...Array(10).keys()].map((d) => swaps.get((0x30 + d + u16(delta)) & 0xffff));
      if (to.some((g, d) => g === undefined || g !== to[0] + d)) throw new Error(`no row of digits: ${to}`);
      font.writeUInt16BE((to[0] - 0x30) & 0xffff, delta);
    }
  } else {
    throw new Error(`character map of format ${u16(sub)}`);
  }
}

/** A table's checksum: its words added up. */
function checksum(o, length) {
  let sum = 0;
  for (let i = 0; i < length; i += 4) {
    let word = 0;
    for (let b = 0; b < 4; b++) word = word * 256 + (i + b < length ? font[o + i + b] : 0);
    sum = (sum + word) >>> 0;
  }
  return sum;
}
font.writeUInt32BE(checksum(cmap, tables.cmap.length), tables.cmap.record + 4);
const adjustment = tables.head.offset + 8;
font.writeUInt32BE(0, adjustment);
font.writeUInt32BE((0xb1b0afba - checksum(0, font.length)) >>> 0, adjustment);
fs.writeFileSync(target, font);
