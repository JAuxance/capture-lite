// Unmaps the private use area (U+E000–U+F8FF) from every cmap subtable of a
// TTF, so another font (icons) can supply those code points. Each PUA range
// is shrunk to its first code point, which is mapped to glyph 0 (missing).
const fs = require('fs');
const f = process.argv[2];
const b = fs.readFileSync(f);
const n = b.readUInt16BE(4); let cmap;
for (let i = 0; i < n; i++) { const r = 12 + i * 16; if (b.toString('latin1', r, r + 4) === 'cmap') cmap = b.readUInt32BE(r + 8); }
const done = new Set(); let count = 0;
for (let i = 0; i < b.readUInt16BE(cmap + 2); i++) {
  const off = cmap + b.readUInt32BE(cmap + 4 + i * 8 + 4);
  if (done.has(off)) continue; done.add(off);
  const fmt = b.readUInt16BE(off);
  if (fmt === 4) {
    const seg = b.readUInt16BE(off + 6) / 2, ends = off + 14, starts = ends + seg * 2 + 2, deltas = starts + seg * 2, ros = deltas + seg * 2;
    for (let s = 0; s < seg; s++) {
      const st = b.readUInt16BE(starts + s * 2), en = b.readUInt16BE(ends + s * 2);
      if (st >= 0xE000 && en <= 0xF8FF) { b.writeUInt16BE(st, ends + s * 2); b.writeUInt16BE((0x10000 - st) & 0xFFFF, deltas + s * 2); b.writeUInt16BE(0, ros + s * 2); count++; }
      else if (en >= 0xE000 && st <= 0xF8FF) throw new Error('segment straddles the PUA');
    }
  } else if (fmt === 12) {
    const ng = b.readUInt32BE(off + 12);
    for (let g = 0; g < ng; g++) {
      const r = off + 16 + g * 12, st = b.readUInt32BE(r), en = b.readUInt32BE(r + 4);
      if (st >= 0xE000 && en <= 0xF8FF) { b.writeUInt32BE(st, r + 4); b.writeUInt32BE(0, r + 8); count++; }
      else if (en >= 0xE000 && st <= 0xF8FF) throw new Error('group straddles the PUA');
    }
  }
}
fs.writeFileSync(f, b);
console.log(f, 'ranges unmapped:', count);
