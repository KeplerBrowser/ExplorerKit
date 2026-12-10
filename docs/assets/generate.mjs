// Draws the README's art in this folder, each in a dark and a light version:
//
// - hero-*.svg: the README's opening banner: the mark, the name, one line, and
//   halftone squares in two corners.
// - overview-*.svg: the "How it fits together" diagram.
//
// ExplorerKit has a look of its own: black, white and greys, Inter for words
// and JetBrains Mono for labels. The mark is a view (the square) placed in an
// app (the two corner brackets). The banner repeats that idea at full size:
// halftone squares fill its top-left and bottom-right corners, and the name
// sits in the middle. It stays quiet, because ExplorerKit is a framework, not
// a product. Text is converted to outlines, so the art looks the same
// everywhere. Inter and JetBrains Mono are under the SIL Open Font License 1.1.
//
// Edit this script, then regenerate. Don't hand-edit the SVG files. When the
// diagram's words change, update its alt text in the README too.
//
//   cd "$(mktemp -d)"
//   bun add fontkit@2.0.4
//   fonts=https://raw.githubusercontent.com/google/fonts/1179807583d55291a13604e30b6affd988d08bb4/ofl
//   curl -fsSL -o 'Inter[opsz,wght].ttf' "$fonts/inter/Inter%5Bopsz,wght%5D.ttf"
//   curl -fsSL -o 'JetBrainsMono[wght].ttf' "$fonts/jetbrainsmono/JetBrainsMono%5Bwght%5D.ttf"
//   bun /path/to/ExplorerKit/docs/assets/generate.mjs /path/to/ExplorerKit/docs/assets
//
// Dependencies and fonts are loaded from the current directory, so this
// repository needs no extra packages. The script checks each font's SHA-256
// before it draws, so the art can't change because a font file did.
import { createHash } from 'node:crypto';
import { createRequire } from 'node:module';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const cwd = process.cwd();
const require = createRequire(join(cwd, 'noop.js'));
const fontkit = require('fontkit');
const FONT_SUMS = {
  'Inter[opsz,wght].ttf': '29160a80ff49ddcab2c97711247e08b1fab27a484a329ce8b813d820dc559031',
  'JetBrainsMono[wght].ttf': '48715a42ec242c21e9f02692891e147d022299a52e48d5e413e1a942193ffeda',
};
function openFont(name) {
  const bytes = readFileSync(join(cwd, name));
  const sum = createHash('sha256').update(bytes).digest('hex');
  if (sum !== FONT_SUMS[name]) {
    console.error(`${name} has SHA-256 ${sum}, but the art is drawn from ${FONT_SUMS[name]}. Download the file named in this script's header.`);
    process.exit(1);
  }
  return fontkit.create(bytes);
}
const INTER = openFont('Inter[opsz,wght].ttf');
const MONO = openFont('JetBrainsMono[wght].ttf');

const n = (v) => Math.round(v * 100) / 100;

// Type. "display" is Inter at its largest optical size, for the largest words:
// the name and "Servo". "text" is Inter at its text size, for every other word.
// "mono" is JetBrains Mono, for labels.
const faces = new Map();
function face(family, weight) {
  const key = `${family[0]}${weight}`;
  if (!faces.has(key)) {
    faces.set(key, family === 'mono'
      ? MONO.getVariation({ wght: weight })
      : INTER.getVariation({ opsz: family === 'display' ? 32 : 14, wght: weight }));
  }
  return [key, faces.get(key)];
}

// Each glyph is outlined once per file, in <defs>, and every use points there.
let glyphs = new Map();
const COMMANDS = { moveTo: 'M', lineTo: 'L', quadraticCurveTo: 'Q', bezierCurveTo: 'C', closePath: 'Z' };
function outline(glyph) {
  return glyph.path.commands
    .map(({ command, args }) => COMMANDS[command] + args.map((a) => Math.round(a)).join(' '))
    .join('');
}

// Lays out `str` and returns its width and `svg(fill)`. `ls` is letter
// spacing in em. Glyphs are drawn in font units, flipped to SVG's y-down.
function text(str, { family = 'text', weight = 400, size, x = 0, y = 0, ls = 0, anchor = 'start', upper = false }) {
  const [key, font] = face(family, weight);
  const run = font.layout(upper ? str.toUpperCase() : str);
  const k = size / font.unitsPerEm;
  const uses = [];
  let advance = 0;
  run.glyphs.forEach((glyph, i) => {
    if (glyph.path.commands.length) {
      const id = `${key}-${glyph.id}`;
      if (!glyphs.has(id)) glyphs.set(id, outline(glyph));
      uses.push(`<use href="#${id}" x="${Math.round(advance)}"/>`);
    }
    advance += run.positions[i].xAdvance + (i < run.glyphs.length - 1 ? ls * font.unitsPerEm : 0);
  });
  const width = advance * k;
  const left = anchor === 'middle' ? x - width / 2 : anchor === 'end' ? x - width : x;
  return {
    width,
    svg: (fill) =>
      `<g fill="${fill}" transform="translate(${n(left)} ${n(y)}) scale(${n(k * 10000) / 10000} ${-n(k * 10000) / 10000})">${uses.join('')}</g>`,
  };
}

// Black, white and the greys between them. Nothing else.
const THEMES = {
  dark: {
    canvas: '#0A0A0A', ink: '#EDEDED', soft: '#A3A3A3', muted: '#8A8A8A',
    line: '#FFFFFF', lineOpacity: 0.1, panel: '#111111', well: '#171717',
    halftone: 0.2, link: '#525252', servoLine: 0.6,
  },
  light: {
    canvas: '#FAFAFA', ink: '#111111', soft: '#525252', muted: '#737373',
    line: '#000000', lineOpacity: 0.09, panel: '#FFFFFF', well: '#F5F5F5',
    halftone: 0.15, link: '#A3A3A3', servoLine: 0.8,
  },
};

function svgDoc(W, H, title, desc, t, body) {
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}" viewBox="0 0 ${W} ${H}" role="img" aria-labelledby="t d">
  <title id="t">${title}</title>
  <desc id="d">${desc}</desc>
  <!-- Generated by docs/assets/generate.mjs. Text is outlined from Inter and JetBrains Mono (SIL Open Font License 1.1). -->
  <defs>
    ${[...glyphs].map(([id, d]) => `<path id="${id}" d="${d}"/>`).join('')}
    <clipPath id="frame"><rect width="${W}" height="${H}" rx="20"/></clipPath>
  </defs>
  <g clip-path="url(#frame)">
    <rect width="${W}" height="${H}" fill="${t.canvas}"/>
    ${body}
  </g>
  <rect x="0.5" y="0.5" width="${W - 1}" height="${H - 1}" rx="19.5" fill="none" stroke="${t.line}" stroke-opacity="${t.lineOpacity}"/>
</svg>
`;
}

function roundRect(x, y, w, h, r) {
  return `M${n(x + r)} ${n(y)}H${n(x + w - r)}A${n(r)} ${n(r)} 0 0 1 ${n(x + w)} ${n(y + r)}V${n(y + h - r)}A${n(r)} ${n(r)} 0 0 1 ${n(x + w - r)} ${n(y + h)}H${n(x + r)}A${n(r)} ${n(r)} 0 0 1 ${n(x)} ${n(y + h - r)}V${n(y + r)}A${n(r)} ${n(r)} 0 0 1 ${n(x + r)} ${n(y)}Z`;
}

// ExplorerKit's mark: a view (the square) placed in an app (two corner
// brackets). `size` is the side of the square the mark fills.
function mark(x, y, size, fill) {
  const t = size * 0.12, arm = size * 0.46, r = size * 0.16, ri = r - t;
  const view = size * 0.44, o = (size - view) / 2;
  const corner = `M0 ${n(arm)}V${n(r)}A${n(r)} ${n(r)} 0 0 1 ${n(r)} 0H${n(arm)}V${n(t)}H${n(t + ri)}A${n(ri)} ${n(ri)} 0 0 0 ${n(t)} ${n(t + ri)}V${n(arm)}Z`;
  return `<g fill="${fill}"><path transform="translate(${n(x)} ${n(y)})" d="${corner}"/><path transform="translate(${n(x + size)} ${n(y + size)}) rotate(180)" d="${corner}"/><path d="${roundRect(x + o, y + o, view, view, size * 0.07)}"/></g>`;
}

// Halftone squares on a grid of `cell` pixels. `cover(x, y)` says how much of
// each cell is inked, from 0 to 1.
function halftone(x0, y0, w, h, cell, cover, fill, opacity) {
  const r1 = (v) => Math.round(v * 10) / 10;
  let d = '';
  for (let y = cell / 2; y < h; y += cell) {
    for (let x = cell / 2; x < w; x += cell) {
      const side = r1(cell * 0.8 * Math.sqrt(cover(x, y)));
      if (side >= 1) d += `M${r1(x0 + x - side / 2)} ${r1(y0 + y - side / 2)}h${side}v${side}h-${side}z`;
    }
  }
  return `<path d="${d}" fill="${fill}" fill-opacity="${opacity}"/>`;
}
const smooth = (e) => {
  const v = Math.min(1, Math.max(0, e));
  return v * v * (3 - 2 * v);
};

// The README's banner: the mark and the name, one line that says what
// ExplorerKit is, and halftone in the two corners the mark's brackets hold.
function hero(t) {
  const W = 1280, H = 400, cx = W / 2;
  const parts = [];
  const corners = (x, y) =>
    smooth(1 - Math.min(Math.hypot(x / 480, y / 280), Math.hypot((W - x) / 480, (H - y) / 280))) ** 1.8;
  parts.push(halftone(0, 0, W, H, 10, corners, t.line, t.halftone));

  const size = 86, base = 192, ls = -0.035;
  const word = text('ExplorerKit', { family: 'display', weight: 600, size, ls });
  const markSize = size * 0.74, gap = markSize * 0.3;
  const left = cx - (markSize + gap + word.width) / 2;
  // The mark is centred on the height of the capital letters.
  const capHeight = (size * INTER.capHeight) / INTER.unitsPerEm;
  parts.push(mark(left, base - capHeight / 2 - markSize / 2, markSize, t.ink));
  parts.push(text('ExplorerKit', { family: 'display', weight: 600, size, ls, x: left + markSize + gap, y: base }).svg(t.ink));
  parts.push(text('Embed web engines in your app. Servo first.', { family: 'text', weight: 500, size: 25, x: cx, y: base + 64, ls: -0.012, anchor: 'middle' }).svg(t.soft));

  return svgDoc(W, H, 'ExplorerKit', 'ExplorerKit: embed web engines in your app, Servo first.', t, parts.join('\n    '));
}

// The "How it fits together" diagram: the app on top, ExplorerKit in the
// middle, and the engines underneath. A solid line marks the Servo path; the
// system web view's path is dashed.
function overview(t) {
  const W = 1080, H = 768, L = 48, R = W - 48, CW = R - L;
  const parts = [];
  const add = (s) => parts.push(s);
  const panel = (x, y, w, h, { fill = t.panel, line = t.line, opacity = t.lineOpacity, rx = 16, width = 1 } = {}) =>
    add(`<rect x="${x}" y="${y}" width="${w}" height="${h}" rx="${rx}" fill="${fill}"/><rect x="${x + width / 2}" y="${y + width / 2}" width="${w - width}" height="${h - width}" rx="${rx - width / 2}" fill="none" stroke="${line}" stroke-opacity="${opacity}"${width === 1 ? '' : ` stroke-width="${width}"`}/>`);
  const eyebrow = (str, x, y, fill = t.muted, anchor = 'start') =>
    add(text(str, { family: 'mono', weight: 500, size: 13, x, y, ls: 0.12, upper: true, anchor }).svg(fill));
  const write = (str, x, y, size, fill, opts = {}) =>
    add(text(str, { family: 'text', size, x, y, ...opts }).svg(fill));
  const note = (str, x, y, fill = t.muted, anchor = 'start') =>
    add(text(str, { family: 'mono', size: 14, x, y, anchor }).svg(fill));
  const link = (x, y0, y1, { colour = t.link, width = 1.5, dash = '' } = {}) =>
    add(`<path d="M${x} ${y0}V${y1}" stroke="${colour}" stroke-width="${width}"${dash ? ` stroke-dasharray="${dash}"` : ''}/><circle cx="${x}" cy="${y0}" r="3.5" fill="${colour}"/><circle cx="${x}" cy="${y1}" r="3.5" fill="${colour}"/>`);

  // Your app.
  const ay = 40, ah = 128;
  panel(L, ay, CW, ah);
  eyebrow('Your app', L + 32, ay + 42);
  write('Windows, tabs, toolbars and the event loop.', L + 32, ay + 82, 24, t.ink, { weight: 500, ls: -0.015 });
  write('You decide what people see around the page.', L + 32, ay + 108, 16, t.soft);
  // Each language the app can use, with the platforms it covers.
  const languages = [['Rust', 'macOS · Linux · Windows'], ['Kotlin', 'Android'], ['React Native', 'Android · iOS']];
  const lx = R - 32 - 340;
  languages.forEach(([language, where], i) => {
    const ly = ay + 44 + i * 30;
    if (i) add(`<path d="M${lx} ${ly - 20}H${R - 32}" stroke="${t.line}" stroke-opacity="${t.lineOpacity}"/>`);
    note(language, lx, ly, t.ink);
    note(where, R - 32, ly, t.muted, 'end');
  });

  // ExplorerKit.
  const ky = ay + ah + 56, kh = 216;
  link(W / 2, ay + ah, ky);
  panel(L, ky, CW, kh, { line: t.ink, opacity: 0.3 });
  add(mark(L + 32, ky + 30, 26, t.ink));
  add(text('ExplorerKit', { family: 'display', weight: 600, size: 28, x: L + 32 + 26 + 10, y: ky + 53, ls: -0.03 }).svg(t.ink));
  const cw = (CW - 32 * 2 - 16) / 2, cy = ky + 84, ch = 104;
  const cell = (x, title, line, list) => {
    panel(x, cy, cw, ch, { fill: t.well, rx: 10 });
    write(title, x + 24, cy + 38, 19, t.ink, { weight: 600, ls: -0.015 });
    write(line, x + 24, cy + 63, 15, t.soft);
    note(list, x + 24, cy + 88, t.muted);
  };
  cell(L + 32, 'Thin platform adapters', 'Native views, input, threads and presentation.', 'AppKit · UIKit · Android · GTK · Win32');
  cell(L + 32 + cw + 16, 'A Rust core, written once', 'Commands, events, page prompts and view lifetimes.', 'Runtime · Controller · Surfaces');

  // Engines.
  const ey = ky + kh + 72, eh = H - 40 - ey;
  const sw = 420, sx = L, xx = L + sw + 24, xw = R - xx;
  const servoX = sx + sw / 2, systemX = xx + xw / 2;
  link(servoX, ky + kh, ey, { colour: t.ink, width: 2 });
  eyebrow('Servo first', servoX + 14, ky + kh + 42, t.ink);
  link(systemX, ky + kh, ey, { dash: '4 5' });
  eyebrow("Where Servo isn't ready yet", systemX - 14, ky + kh + 42, t.muted, 'end');

  // Servo: the engine ExplorerKit is built on, drawn strongest.
  panel(sx, ey, sw, eh, { line: t.ink, opacity: t.servoLine, width: 1.5 });
  eyebrow('Engine', sx + 32, ey + 42, t.ink);
  add(text('Servo', { family: 'display', weight: 600, size: 52, x: sx + 29, y: ey + 98, ls: -0.04 }).svg(t.ink));
  write('The independent engine built for embedding.', sx + 32, ey + 128, 16, t.soft);
  note('servo.org', sx + 32, ey + eh - 32, t.muted);

  // The system web view.
  panel(xx, ey, xw, eh);
  eyebrow('Compatibility layer', xx + 32, ey + 42);
  write('The system web view', xx + 32, ey + 80, 24, t.ink, { weight: 500, ls: -0.015 });
  const rows = [['WKWebView', 'macOS · iOS'], ['WebKitGTK', 'Linux'], ['WebView2', 'Windows']];
  rows.forEach(([engine, where], i) => {
    const ry = ey + 124 + i * 32;
    add(`<path d="M${xx + 32} ${ry - 22}H${R - 32}" stroke="${t.line}" stroke-opacity="${t.lineOpacity}"/>`);
    note(engine, xx + 32, ry, t.ink);
    note(where, R - 32, ry, t.muted, 'end');
  });

  return svgDoc(W, H, 'How ExplorerKit fits together',
    "Your app sits on top, written in Rust (macOS, Linux, Windows), Kotlin (Android) or React Native (Android, iOS). ExplorerKit sits in the middle: thin platform adapters and a Rust core written once. Underneath, each web view runs on Servo first or, where Servo isn't ready yet, on the system web view: WKWebView on macOS and iOS, WebKitGTK on Linux, WebView2 on Windows.",
    t, parts.join('\n    '));
}

const out = process.argv[2];
if (!out) {
  console.error('usage: bun generate.mjs <output-folder>');
  process.exit(1);
}
const tidy = (svg) => svg.split('\n').map((line) => line.trimEnd()).filter(Boolean).join('\n') + '\n';
for (const [name, theme] of Object.entries(THEMES)) {
  glyphs = new Map();
  writeFileSync(join(out, `hero-${name}.svg`), tidy(hero(theme)));
  console.log(`wrote hero-${name}.svg`);
  glyphs = new Map();
  writeFileSync(join(out, `overview-${name}.svg`), tidy(overview(theme)));
  console.log(`wrote overview-${name}.svg`);
}
