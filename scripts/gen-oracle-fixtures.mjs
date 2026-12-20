import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import zlib from 'node:zlib';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(SCRIPT_DIR, '..');
const FIXTURES_DIR = path.join(REPO_ROOT, 'tests', 'fixtures');
const FONT_DIR = path.join(REPO_ROOT, 'assets', 'fonts');
const MANIFEST_PATH = path.join(FIXTURES_DIR, 'oracle_manifest.toml');
const EXTERNAL_AKORT_SUITE_PATH = '/projects/.hz-tmp/akort-design-engine-dag/akort_suite.fig';
const LOCAL_AKORT_SUITE_PATH = path.join(FIXTURES_DIR, 'akort_suite.fig');
const FRAME_TARGET_NODE_TYPES = new Set(['FRAME', 'COMPONENT', 'COMPONENT_SET', 'INSTANCE']);
const EXPECTED_KITCHEN_SINK_GRID = {
  cols: [
    { type: 'FIXED', value: 120 },
    { type: 'FLEX', value: 1 },
    { type: 'FLEX', value: 2 },
  ],
  rows: [
    { type: 'FIXED', value: 52 },
    { type: 'FLEX', value: 1 },
  ],
  colGap: 10,
  rowGap: 10,
  padding: 10,
  cells: {
    'cell-a': { row: 1, col: 1, rowSpan: 2, colSpan: 1 },
    'cell-b': { row: 1, col: 2, rowSpan: 1, colSpan: 2 },
    'cell-c': { row: 2, col: 2, rowSpan: 1, colSpan: 1 },
    'cell-d': { row: 2, col: 3, rowSpan: 1, colSpan: 1 },
  },
};
const REQUIRED_OPENPENCIL_VERSION = '0.18.0';
const TIMEOUT_BASE_SECS = 30;
const TIMEOUT_PER_TARGET_SECS = 15;
const PNG_MAGIC = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
const JPEG_MAGIC = Buffer.from([0xff, 0xd8, 0xff]);
const WEBP_RIFF = Buffer.from('RIFF', 'ascii');
const WEBP_MAGIC = Buffer.from('WEBP', 'ascii');
const SHA256_HEX_RE = /^[0-9a-f]{64}$/;
const MANDATORY_SUITES = {
  kitchen_sink: {
    file: 'tests/fixtures/kitchen_sink.fig',
    targets: [
      'primitives',
      'blends-and-paints',
      'effects-and-text',
      'layout-and-grid',
      'components-and-tokens',
    ],
  },
  mode_override_ref: {
    file: 'tests/fixtures/mode_override_ref.fig',
    targets: ['theme-dark', 'theme-light', 'instance-override'],
  },
};

function resolveOpenPencilBin() {
  const candidates = [];
  if (process.env.OPENPENCIL_BIN) {
    candidates.push(process.env.OPENPENCIL_BIN);
  } else {
    candidates.push('/home/umceko/.local/bin/openpencil');
    const pathEntries = (process.env.PATH || '').split(path.delimiter).filter(Boolean);
    for (const dir of pathEntries) {
      candidates.push(path.join(dir, 'openpencil'));
    }
  }
  for (const candidate of candidates) {
    try {
      const real = fs.realpathSync(candidate);
      if (fs.statSync(real).isFile()) {
        return { bin: candidate, real };
      }
    } catch {
      continue;
    }
  }
  throw new Error(
    `Could not locate openpencil binary (checked ${candidates.join(', ')}). Set OPENPENCIL_BIN or add openpencil to PATH.`,
  );
}

async function loadOpenPencilModules(realBinPath) {
  const cliPkgDir = path.dirname(path.dirname(realBinPath));
  const candidates = [
    path.join(cliPkgDir, 'node_modules', '@open-pencil'),
    path.join(path.dirname(cliPkgDir), '@open-pencil'),
  ];
  let scopeDir = null;
  for (const dir of candidates) {
    if (fs.existsSync(path.join(dir, 'core')) && fs.existsSync(path.join(dir, 'scene-graph'))) {
      scopeDir = dir;
      break;
    }
  }
  if (!scopeDir) {
    throw new Error(`Could not locate @open-pencil/{core,scene-graph} relative to ${realBinPath}`);
  }
  const sceneGraph = await import(pathToFileURL(path.join(scopeDir, 'scene-graph', 'dist', 'index.js')).href);
  const sharedStyles = await import(
    pathToFileURL(path.join(scopeDir, 'scene-graph', 'dist', 'shared-styles.js')).href
  );
  const figIo = await import(
    pathToFileURL(path.join(scopeDir, 'core', 'dist', 'io', 'formats', 'fig', 'index.js')).href
  );
  const kiwiCodec = await import(pathToFileURL(path.join(scopeDir, 'kiwi', 'dist', 'fig', 'codec.js')).href);
  const kiwiParse = await import(pathToFileURL(path.join(scopeDir, 'kiwi', 'dist', 'fig', 'parse.js')).href);
  return { sceneGraph, sharedStyles, figIo, kiwiCodec, kiwiParse };
}

function sha256Hex(buf) {
  return createHash('sha256').update(buf).digest('hex');
}

function sha1Hex(buf) {
  return createHash('sha1').update(buf).digest('hex');
}

function toKiwiTrackSize(track) {
  const type = track.sizing === 'FR' ? 'FLEX' : track.sizing;
  return {
    minSizing: { type, value: track.value },
    maxSizing: { type, value: track.value },
  };
}

function computeGridTrackLayout(tracks, totalSize, padStart, padEnd, gap) {
  const totalGaps = Math.max(0, tracks.length - 1) * gap;
  let fixedSum = 0;
  let frSum = 0;
  for (const track of tracks) {
    if (track.sizing === 'FIXED') fixedSum += track.value;
    else if (track.sizing === 'FR') frSum += track.value;
  }
  const free = Math.max(0, totalSize - padStart - padEnd - totalGaps - fixedSum);
  const sizes = tracks.map((track) => {
    if (track.sizing === 'FIXED') return track.value;
    if (track.sizing === 'FR' && frSum > 0) return (free * track.value) / frSum;
    return 0;
  });
  const offsets = [];
  let cursor = padStart;
  for (const size of sizes) {
    offsets.push(cursor);
    cursor += size + gap;
  }
  return { sizes, offsets };
}

function guidKey(guid) {
  return guid && Number.isInteger(guid.sessionID) && Number.isInteger(guid.localID)
    ? `${guid.sessionID}:${guid.localID}`
    : '';
}

function resolveAkortSuiteSourcePath() {
  const explicit = process.env.AKORT_SUITE_PATH;
  if (explicit !== undefined && explicit.length > 0) {
    if (!fs.existsSync(explicit)) {
      throw new Error(`AKORT_SUITE_PATH is set but file does not exist: ${explicit}`);
    }
    return explicit;
  }
  if (fs.existsSync(EXTERNAL_AKORT_SUITE_PATH)) {
    return EXTERNAL_AKORT_SUITE_PATH;
  }
  return fs.existsSync(LOCAL_AKORT_SUITE_PATH) ? LOCAL_AKORT_SUITE_PATH : null;
}

function extractAkortSuiteTargets(graph) {
  const pages = (typeof graph.getPages === 'function' ? graph.getPages() : graph.getChildren(graph.rootId)).filter(
    (p) => p.type === 'CANVAS' && !p.internalOnly,
  );
  const candidates = [];
  const collectFrames = (parentId) => {
    for (const child of graph.getChildren(parentId)) {
      if (child.type === 'SECTION') {
        collectFrames(child.id);
        continue;
      }
      if (!FRAME_TARGET_NODE_TYPES.has(child.type)) continue;
      const width = Math.round(child.width);
      const height = Math.round(child.height);
      if (width <= 0 || height <= 0) continue;
      candidates.push({ node: child, width, height });
    }
  };
  for (const page of pages) {
    collectFrames(page.id);
  }
  if (candidates.length === 0) {
    throw new Error('akort_suite.fig yielded 0 renderable top-level artboard/frame targets');
  }
  const nameCounts = new Map();
  for (const c of candidates) {
    const rawName = typeof c.node.name === 'string' ? c.node.name : '';
    nameCounts.set(rawName, (nameCounts.get(rawName) ?? 0) + 1);
  }
  const usedNames = new Set();
  return candidates.map(({ node, width, height }) => {
    const rawName = typeof node.name === 'string' ? node.name : '';
    const isBlank = rawName.trim().length === 0;
    let name = rawName;
    let nodeName;
    if (isBlank || (nameCounts.get(rawName) ?? 0) > 1 || usedNames.has(name)) {
      const base = isBlank
        ? `frame__${node.id.replace(/:/g, '_')}`
        : `${rawName}__${node.id.replace(/:/g, '_')}`;
      name = base;
      let suffix = 2;
      while (usedNames.has(name)) name = `${base}__${suffix++}`;
      nodeName = rawName;
    }
    usedNames.add(name);
    return {
      name,
      ...(nodeName !== undefined ? { nodeName } : {}),
      nodeId: node.id,
      width,
      height,
    };
  });
}

function makeIdGenerator(sessionId) {
  let localId = 1;
  return () => `${sessionId}:${localId++}`;
}

function hex(str, alpha = 1) {
  const clean = str.replace('#', '');
  const r = parseInt(clean.slice(0, 2), 16) / 255;
  const g = parseInt(clean.slice(2, 4), 16) / 255;
  const b = parseInt(clean.slice(4, 6), 16) / 255;
  return { r, g, b, a: alpha };
}

function solid(colorHex, opacity = 1, blendMode = undefined) {
  const fill = {
    type: 'SOLID',
    color: hex(colorHex, 1),
    opacity,
    visible: true,
  };
  if (blendMode) fill.blendMode = blendMode;
  return fill;
}

function gradient(type, stops, transform) {
  return {
    type,
    color: { r: 0, g: 0, b: 0, a: 1 },
    opacity: 1,
    visible: true,
    gradientStops: stops.map(([position, colorHex, a = 1]) => ({
      position,
      color: hex(colorHex, a),
    })),
    gradientTransform: transform ?? { m00: 1, m01: 0, m02: 0, m10: 0, m11: 1, m12: 0 },
  };
}

function stroke(colorHex, weight, align, opts = {}) {
  return {
    type: 'SOLID',
    color: hex(colorHex, 1),
    opacity: opts.opacity ?? 1,
    visible: true,
    weight,
    align,
    cap: opts.cap ?? 'NONE',
    join: opts.join ?? 'MITER',
    ...(opts.dashPattern ? { dashPattern: opts.dashPattern } : {}),
  };
}

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) {
      c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
  const typeBuf = Buffer.from(type, 'ascii');
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const crcInput = Buffer.concat([typeBuf, data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(crcInput), 0);
  return Buffer.concat([len, typeBuf, data, crc]);
}

function createSamplePng16x16() {
  const width = 16;
  const height = 16;
  const raw = Buffer.alloc(height * (1 + width * 4));
  for (let y = 0; y < height; y++) {
    const rowOffset = y * (1 + width * 4);
    raw[rowOffset] = 0;
    for (let x = 0; x < width; x++) {
      const px = rowOffset + 1 + x * 4;
      const checker = ((x >> 2) + (y >> 2)) & 1;
      raw[px] = checker ? 245 : Math.round((x / 15) * 200) + 40;
      raw[px + 1] = checker ? 158 : Math.round((y / 15) * 180) + 50;
      raw[px + 2] = checker ? 11 : 235;
      raw[px + 3] = 255;
    }
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8;
  ihdr[9] = 6;
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;
  const idat = zlib.deflateSync(raw, { level: 9 });
  return new Uint8Array(
    Buffer.concat([PNG_MAGIC, pngChunk('IHDR', ihdr), pngChunk('IDAT', idat), pngChunk('IEND', Buffer.alloc(0))]),
  );
}

const JPEG_ZIGZAG = [
  0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28,
  35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47,
  55, 62, 63,
];

const JPEG_QUANT_LUM = [
  3, 2, 2, 3, 5, 8, 10, 12, 2, 2, 3, 4, 5, 12, 12, 11, 3, 3, 3, 5, 8, 11, 14, 11, 3, 3, 4, 6, 10, 17, 16, 12, 4, 4, 7,
  11, 14, 22, 21, 15, 5, 7, 11, 13, 16, 21, 23, 18, 10, 13, 16, 17, 21, 24, 24, 20, 14, 18, 19, 20, 22, 20, 21, 20,
];

const JPEG_QUANT_CHROM = [
  3, 4, 5, 9, 20, 20, 20, 20, 4, 4, 5, 13, 20, 20, 20, 20, 5, 5, 11, 20, 20, 20, 20, 20, 9, 13, 20, 20, 20, 20, 20, 20,
  20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20,
  20, 20, 20,
];

const JPEG_STD_DC_LUM_BITS = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const JPEG_STD_DC_LUM_VALS = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const JPEG_STD_DC_CHROM_BITS = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const JPEG_STD_DC_CHROM_VALS = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const JPEG_STD_AC_LUM_BITS = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const JPEG_STD_AC_LUM_VALS = [
  0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14,
  0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09,
  0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a,
  0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65,
  0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88,
  0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9,
  0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca,
  0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea,
  0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

const JPEG_STD_AC_CHROM_BITS = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
const JPEG_STD_AC_CHROM_VALS = [
  0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32,
  0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16,
  0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39,
  0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64,
  0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86,
  0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
  0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8,
  0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9,
  0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

function buildJpegHuffmanTable(bits, vals) {
  const table = new Array(256);
  let code = 0;
  let k = 0;
  for (let len = 1; len <= 16; len++) {
    for (let j = 0; j < bits[len - 1]; j++) {
      table[vals[k++]] = [code, len];
      code++;
    }
    code <<= 1;
  }
  return table;
}

function jpegSegment(marker, payload) {
  const head = Buffer.alloc(4);
  head[0] = 0xff;
  head[1] = marker;
  head.writeUInt16BE(payload.length + 2, 2);
  return Buffer.concat([head, payload]);
}

function jpegCategory(value) {
  let abs = value < 0 ? -value : value;
  let bits = 0;
  while (abs > 0) {
    abs >>= 1;
    bits++;
  }
  const amp = value < 0 ? value + (1 << bits) - 1 : value;
  return [bits, amp];
}

function fdct8x8(block) {
  const tmp = new Float64Array(64);
  const out = new Float64Array(64);
  const scale0 = 1 / Math.SQRT2;
  for (let y = 0; y < 8; y++) {
    for (let u = 0; u < 8; u++) {
      let sum = 0;
      for (let x = 0; x < 8; x++) {
        sum += block[y * 8 + x] * Math.cos(((2 * x + 1) * u * Math.PI) / 16);
      }
      tmp[y * 8 + u] = sum * (u === 0 ? scale0 : 1) * 0.5;
    }
  }
  for (let u = 0; u < 8; u++) {
    for (let v = 0; v < 8; v++) {
      let sum = 0;
      for (let y = 0; y < 8; y++) {
        sum += tmp[y * 8 + u] * Math.cos(((2 * y + 1) * v * Math.PI) / 16);
      }
      out[v * 8 + u] = sum * (v === 0 ? scale0 : 1) * 0.5;
    }
  }
  return out;
}

function createSampleJpeg16x16() {
  const width = 16;
  const height = 16;
  const yPlane = new Float64Array(width * height);
  const cbPlane = new Float64Array(width * height);
  const crPlane = new Float64Array(width * height);

  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const diag = ((x + y) >> 2) & 1;
      const r = diag ? 14 : Math.round((x / 15) * 210) + 40;
      const g = diag ? Math.round((y / 15) * 140) + 100 : 94;
      const b = diag ? 233 : Math.round(((15 - x) / 15) * 180) + 50;
      const idx = y * width + x;
      yPlane[idx] = 0.299 * r + 0.587 * g + 0.114 * b - 128;
      cbPlane[idx] = -0.168736 * r - 0.331264 * g + 0.5 * b;
      crPlane[idx] = 0.5 * r - 0.418688 * g - 0.081312 * b;
    }
  }

  const dcLum = buildJpegHuffmanTable(JPEG_STD_DC_LUM_BITS, JPEG_STD_DC_LUM_VALS);
  const dcChrom = buildJpegHuffmanTable(JPEG_STD_DC_CHROM_BITS, JPEG_STD_DC_CHROM_VALS);
  const acLum = buildJpegHuffmanTable(JPEG_STD_AC_LUM_BITS, JPEG_STD_AC_LUM_VALS);
  const acChrom = buildJpegHuffmanTable(JPEG_STD_AC_CHROM_BITS, JPEG_STD_AC_CHROM_VALS);

  const scanBytes = [];
  let bitBuf = 0;
  let bitCount = 0;
  const writeBits = (code, len) => {
    bitBuf = (bitBuf << len) | (code & ((1 << len) - 1));
    bitCount += len;
    while (bitCount >= 8) {
      bitCount -= 8;
      const byte = (bitBuf >>> bitCount) & 0xff;
      scanBytes.push(byte);
      if (byte === 0xff) scanBytes.push(0x00);
    }
  };

  const encodeBlock = (plane, bx, by, quant, dcTable, acTable, prevDc) => {
    const raw = new Float64Array(64);
    for (let y = 0; y < 8; y++) {
      for (let x = 0; x < 8; x++) {
        raw[y * 8 + x] = plane[(by + y) * width + (bx + x)];
      }
    }
    const coeff = fdct8x8(raw);
    const zz = new Int32Array(64);
    for (let i = 0; i < 64; i++) {
      const idx = JPEG_ZIGZAG[i];
      zz[i] = Math.round(coeff[idx] / quant[idx]);
    }
    const dcDiff = zz[0] - prevDc;
    const [dcCat, dcAmp] = jpegCategory(dcDiff);
    const [dcCode, dcLen] = dcTable[dcCat];
    writeBits(dcCode, dcLen);
    if (dcCat > 0) writeBits(dcAmp, dcCat);

    let zeros = 0;
    for (let i = 1; i < 64; i++) {
      if (zz[i] === 0) {
        zeros++;
        continue;
      }
      while (zeros >= 16) {
        const [zrlCode, zrlLen] = acTable[0xf0];
        writeBits(zrlCode, zrlLen);
        zeros -= 16;
      }
      const [acCat, acAmp] = jpegCategory(zz[i]);
      const [acCode, acLen] = acTable[(zeros << 4) | acCat];
      writeBits(acCode, acLen);
      writeBits(acAmp, acCat);
      zeros = 0;
    }
    if (zeros > 0) {
      const [eobCode, eobLen] = acTable[0x00];
      writeBits(eobCode, eobLen);
    }
    return zz[0];
  };

  let prevY = 0;
  let prevCb = 0;
  let prevCr = 0;
  for (let by = 0; by < height; by += 8) {
    for (let bx = 0; bx < width; bx += 8) {
      prevY = encodeBlock(yPlane, bx, by, JPEG_QUANT_LUM, dcLum, acLum, prevY);
      prevCb = encodeBlock(cbPlane, bx, by, JPEG_QUANT_CHROM, dcChrom, acChrom, prevCb);
      prevCr = encodeBlock(crPlane, bx, by, JPEG_QUANT_CHROM, dcChrom, acChrom, prevCr);
    }
  }
  if (bitCount > 0) {
    writeBits((1 << (8 - bitCount)) - 1, 8 - bitCount);
  }

  const zigzagQuant = (tbl) => Buffer.from(JPEG_ZIGZAG.map((i) => tbl[i]));
  const app0 = Buffer.from([
    0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
  ]);
  const dqt0 = Buffer.concat([Buffer.from([0x00]), zigzagQuant(JPEG_QUANT_LUM)]);
  const dqt1 = Buffer.concat([Buffer.from([0x01]), zigzagQuant(JPEG_QUANT_CHROM)]);
  const sof0 = Buffer.from([
    8, 0, height, 0, width, 3, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1,
  ]);
  const dht = (clsId, bits, vals) => Buffer.concat([Buffer.from([clsId, ...bits, ...vals])]);
  const sos = Buffer.from([3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

  return new Uint8Array(
    Buffer.concat([
      Buffer.from([0xff, 0xd8]),
      jpegSegment(0xe0, app0),
      jpegSegment(0xdb, dqt0),
      jpegSegment(0xdb, dqt1),
      jpegSegment(0xc0, sof0),
      jpegSegment(0xc4, dht(0x00, JPEG_STD_DC_LUM_BITS, JPEG_STD_DC_LUM_VALS)),
      jpegSegment(0xc4, dht(0x10, JPEG_STD_AC_LUM_BITS, JPEG_STD_AC_LUM_VALS)),
      jpegSegment(0xc4, dht(0x01, JPEG_STD_DC_CHROM_BITS, JPEG_STD_DC_CHROM_VALS)),
      jpegSegment(0xc4, dht(0x11, JPEG_STD_AC_CHROM_BITS, JPEG_STD_AC_CHROM_VALS)),
      jpegSegment(0xda, sos),
      Buffer.from(scanBytes),
      Buffer.from([0xff, 0xd9]),
    ]),
  );
}

function createSampleWebp16x16() {
  const width = 16;
  const height = 16;
  const bytes = [];
  let bitBuf = 0;
  let bitCount = 0;
  const writeBits = (val, n) => {
    bitBuf |= (val & ((1 << n) - 1)) << bitCount;
    bitCount += n;
    while (bitCount >= 8) {
      bytes.push(bitBuf & 0xff);
      bitBuf >>>= 8;
      bitCount -= 8;
    }
  };

  // VP8L header (signature 0x2F, w-1, h-1, alpha=0, version=0)
  writeBits(0x2f, 8);
  writeBits(width - 1, 14);
  writeBits(height - 1, 14);
  writeBits(0, 1);
  writeBits(0, 3);

  // No transforms, no color cache, single Huffman meta-group
  writeBits(0, 1);
  writeBits(0, 1);
  writeBits(0, 1);

  const writeSimple2 = (s0, s1) => {
    writeBits(1, 1);
    writeBits(1, 1);
    writeBits(1, 1);
    writeBits(s0, 8);
    writeBits(s1, 8);
  };
  const writeSimple1 = (s0, is8bit) => {
    writeBits(1, 1);
    writeBits(0, 1);
    writeBits(is8bit ? 1 : 0, 1);
    writeBits(s0, is8bit ? 8 : 1);
  };

  // Green, Red, Blue (2-symbol simple codes), Alpha=255 (1-symbol), Distance=0 (1-symbol)
  writeSimple2(48, 200);
  writeSimple2(24, 224);
  writeSimple2(96, 232);
  writeSimple1(255, true);
  writeSimple1(0, false);

  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const ring = Math.max(Math.abs(x - 7.5), Math.abs(y - 7.5));
      const gBit = ring < 4.5 ? 1 : 0;
      const rBit = ((x >> 2) + (y >> 2)) & 1;
      const bBit = y >= 8 ? 1 : 0;
      writeBits(gBit, 1);
      writeBits(rBit, 1);
      writeBits(bBit, 1);
    }
  }
  if (bitCount > 0) bytes.push(bitBuf & 0xff);

  const payload = Buffer.from(bytes);
  const pad = payload.length & 1 ? Buffer.from([0]) : Buffer.alloc(0);
  const vp8lHeader = Buffer.alloc(8);
  vp8lHeader.write('VP8L', 0, 'ascii');
  vp8lHeader.writeUInt32LE(payload.length, 4);
  const riffHeader = Buffer.alloc(12);
  riffHeader.write('RIFF', 0, 'ascii');
  riffHeader.writeUInt32LE(4 + vp8lHeader.length + payload.length + pad.length, 4);
  riffHeader.write('WEBP', 8, 'ascii');
  return new Uint8Array(Buffer.concat([riffHeader, vp8lHeader, payload, pad]));
}

function addLabel(graph, parentId, name, text, x, y, width, opts = {}) {
  return graph.createNode('TEXT', parentId, {
    name,
    text,
    x,
    y,
    width,
    height: opts.height ?? 18,
    fontFamily: opts.fontFamily ?? 'Inter',
    fontSize: opts.fontSize ?? 12,
    fontWeight: opts.fontWeight ?? 400,
    fontStyle: opts.fontStyle ?? 'Regular',
    textAutoResize: opts.textAutoResize ?? 'WIDTH_AND_HEIGHT',
    textAlignHorizontal: opts.textAlignHorizontal ?? 'LEFT',
    fills: [solid(opts.color ?? '#1E293B')],
    ...(opts.styleRuns ? { styleRuns: opts.styleRuns } : {}),
    ...(opts.textStyleId ? { textStyleId: opts.textStyleId } : {}),
  });
}

function createSharedStyleNode(graph, sharedStyles, type, name, props) {
  const canvas = sharedStyles.internalCanvas(graph);
  const styleId = `S:${sha1Hex(Buffer.from(`${type}:${name}`, 'utf8'))}`;
  const nodeType = type === 'TEXT' ? 'TEXT' : 'RECTANGLE';
  const node = graph.createNode(nodeType, canvas.id, {
    name,
    x: 0,
    y: 0,
    width: 1,
    height: 1,
    sharedStyleType: type,
    ...props,
  });
  node.source = { ...node.source, id: styleId };
  return { styleId, node };
}

function overrideInstanceText(graph, inst, text) {
  if (!inst) return;
  const labelNode = graph.getChildren(inst.id).find((c) => c.type === 'TEXT');
  if (!labelNode) return;
  graph.updateNode(labelNode.id, { text });
  const existing = inst.instanceOverrides.descendants.get(labelNode.id) ?? new Map();
  existing.set('text', text);
  inst.instanceOverrides.descendants.set(labelNode.id, existing);
  graph.updateNode(inst.id, { instanceOverrides: inst.instanceOverrides });
}

function addArtboard(graph, pageId, name, x, y, width, height, bgHex = '#FFFFFF') {
  return graph.createNode('FRAME', pageId, {
    name,
    x,
    y,
    width,
    height,
    clipsContent: true,
    fills: [solid(bgHex)],
  });
}

function buildKitchenSink({ SceneGraph }, sharedStyles) {
  const graph = new SceneGraph(makeIdGenerator(100));
  const existingPages = graph.getPages();
  const page = existingPages[0] ?? graph.addPage('Kitchen Sink');
  graph.updateNode(page.id, { name: 'Kitchen Sink' });

  const pngBytes = createSamplePng16x16();
  const pngHash = sha1Hex(pngBytes);
  graph.images.set(pngHash, pngBytes);

  const jpegBytes = createSampleJpeg16x16();
  const jpegHash = sha1Hex(jpegBytes);
  graph.images.set(jpegHash, jpegBytes);

  const webpBytes = createSampleWebp16x16();
  const webpHash = sha1Hex(webpBytes);
  graph.images.set(webpHash, webpBytes);

  const fillStyle = createSharedStyleNode(graph, sharedStyles, 'FILL', 'Brand/Indigo', {
    fills: [solid('#4F46E5')],
  });
  const textStyle = createSharedStyleNode(graph, sharedStyles, 'TEXT', 'Heading/Small', {
    fontFamily: 'Inter',
    fontSize: 16,
    fontWeight: 600,
    fontStyle: 'Regular',
    fills: [solid('#0F172A')],
  });
  const effectStyle = createSharedStyleNode(graph, sharedStyles, 'EFFECT', 'Elevation/Card', {
    effects: [
      {
        type: 'DROP_SHADOW',
        color: hex('#0F172A', 0.22),
        offset: { x: 0, y: 6 },
        radius: 14,
        spread: 0,
        visible: true,
      },
    ],
  });

  const targets = [];

  // Artboard 1: All geometry / container / vector / boolean primitives
  const primitives = addArtboard(graph, page.id, 'primitives', 0, 0, 640, 480, '#F8FAFC');
  addLabel(graph, primitives.id, 'title', 'Primitives: SECTION, GROUP, Shapes, Vector, Boolean', 20, 16, 560, {
    fontSize: 16,
    fontWeight: 600,
  });

  const section = graph.createNode('SECTION', primitives.id, {
    name: 'primitives-section',
    x: 20,
    y: 48,
    width: 600,
    height: 190,
    fills: [solid('#EEF2FF')],
    strokes: [stroke('#C7D2FE', 1, 'INSIDE')],
  });

  graph.createNode('RECTANGLE', section.id, {
    name: 'rect',
    x: 20,
    y: 28,
    width: 96,
    height: 72,
    fills: [solid('#2563EB')],
  });

  graph.createNode('ROUNDED_RECTANGLE', section.id, {
    name: 'rounded-rect',
    x: 136,
    y: 28,
    width: 96,
    height: 72,
    cornerRadius: 16,
    fills: [solid('#7C3AED')],
  });

  graph.createNode('ELLIPSE', section.id, {
    name: 'ellipse-full',
    x: 252,
    y: 28,
    width: 72,
    height: 72,
    fills: [solid('#0D9488')],
  });

  graph.createNode('ELLIPSE', section.id, {
    name: 'ellipse-arc',
    x: 344,
    y: 28,
    width: 72,
    height: 72,
    arcData: { startingAngle: 0, endingAngle: Math.PI * 1.5, innerRadius: 0.45 },
    fills: [solid('#EA580C')],
  });

  graph.createNode('POLYGON', section.id, {
    name: 'polygon-hex',
    x: 436,
    y: 28,
    width: 72,
    height: 72,
    pointCount: 6,
    fills: [solid('#DB2777')],
  });

  graph.createNode('STAR', section.id, {
    name: 'star-5',
    x: 520,
    y: 28,
    width: 64,
    height: 64,
    pointCount: 5,
    starInnerRadius: 0.45,
    fills: [solid('#CA8A04')],
  });

  graph.createNode('LINE', section.id, {
    name: 'line',
    x: 20,
    y: 136,
    width: 180,
    height: 0,
    strokes: [stroke('#0F172A', 3, 'CENTER', { cap: 'ROUND' })],
  });

  const grp = graph.createNode('GROUP', section.id, {
    name: 'grouped-pair',
    x: 230,
    y: 120,
    width: 110,
    height: 48,
  });
  graph.createNode('RECTANGLE', grp.id, {
    name: 'grp-a',
    x: 0,
    y: 0,
    width: 56,
    height: 48,
    fills: [solid('#0EA5E9')],
  });
  graph.createNode('ELLIPSE', grp.id, {
    name: 'grp-b',
    x: 42,
    y: 6,
    width: 36,
    height: 36,
    fills: [solid('#F43F5E')],
  });

  // Vector with closed cubic Bézier network
  graph.createNode('VECTOR', primitives.id, {
    name: 'cubic-vector',
    x: 36,
    y: 274,
    width: 160,
    height: 140,
    fills: [solid('#10B981')],
    strokes: [stroke('#065F46', 2, 'CENTER', { join: 'ROUND' })],
    vectorNetwork: {
      vertices: [
        { x: 0, y: 70 },
        { x: 80, y: 0 },
        { x: 160, y: 70 },
        { x: 80, y: 140 },
      ],
      segments: [
        { start: 0, end: 1, tangentStart: { x: 0, y: -44 }, tangentEnd: { x: -44, y: 0 } },
        { start: 1, end: 2, tangentStart: { x: 44, y: 0 }, tangentEnd: { x: 0, y: -44 } },
        { start: 2, end: 3, tangentStart: { x: 0, y: 44 }, tangentEnd: { x: 44, y: 0 } },
        { start: 3, end: 0, tangentStart: { x: -44, y: 0 }, tangentEnd: { x: 0, y: 44 } },
      ],
      regions: [{ windingRule: 'NONZERO', loops: [[0, 1, 2, 3]] }],
    },
  });
  addLabel(graph, primitives.id, 'vector-lbl', 'VECTOR (cubic)', 36, 424, 160, { fontSize: 11 });

  // Boolean UNION
  const boolUnion = graph.createNode('BOOLEAN_OPERATION', primitives.id, {
    name: 'bool-union',
    x: 240,
    y: 280,
    width: 140,
    height: 110,
    booleanOperation: 'UNION',
    fills: [solid('#6366F1')],
  });
  graph.createNode('RECTANGLE', boolUnion.id, {
    name: 'union-rect',
    x: 0,
    y: 16,
    width: 90,
    height: 80,
    fills: [solid('#6366F1')],
  });
  graph.createNode('ELLIPSE', boolUnion.id, {
    name: 'union-circle',
    x: 56,
    y: 0,
    width: 84,
    height: 84,
    fills: [solid('#6366F1')],
  });
  addLabel(graph, primitives.id, 'union-lbl', 'BOOLEAN UNION', 240, 424, 140, { fontSize: 11 });

  // Boolean SUBTRACT
  const boolSub = graph.createNode('BOOLEAN_OPERATION', primitives.id, {
    name: 'bool-subtract',
    x: 428,
    y: 280,
    width: 140,
    height: 110,
    booleanOperation: 'SUBTRACT',
    fills: [solid('#EC4899')],
  });
  graph.createNode('RECTANGLE', boolSub.id, {
    name: 'sub-base',
    x: 0,
    y: 0,
    width: 120,
    height: 100,
    cornerRadius: 12,
    fills: [solid('#EC4899')],
  });
  graph.createNode('ELLIPSE', boolSub.id, {
    name: 'sub-hole',
    x: 52,
    y: 20,
    width: 60,
    height: 60,
    fills: [solid('#FFFFFF')],
  });
  addLabel(graph, primitives.id, 'sub-lbl', 'BOOLEAN SUBTRACT', 428, 424, 160, { fontSize: 11 });

  targets.push({ name: 'primitives', nodeId: primitives.id, width: 640, height: 480 });

  // Artboard 2: All 19 blend modes, 4 gradients, image fill, multi-stack fills & strokes
  const blends = addArtboard(graph, page.id, 'blends-and-paints', 720, 0, 640, 480, '#FFFFFF');
  addLabel(graph, blends.id, 'title', '19 Blend Modes, 4 Gradients, Image Fill, Multi-Stack Paints', 20, 14, 580, {
    fontSize: 15,
    fontWeight: 600,
  });

  const blendBackdrop = graph.createNode('FRAME', blends.id, {
    name: 'blend-backdrop',
    x: 20,
    y: 44,
    width: 600,
    height: 170,
    fills: [
      gradient('GRADIENT_LINEAR', [
        [0, '#EF4444'],
        [0.33, '#FACC15'],
        [0.66, '#22C55E'],
        [1, '#3B82F6'],
      ]),
    ],
  });

  const ALL_BLEND_MODES = [
    'NORMAL',
    'DARKEN',
    'MULTIPLY',
    'LINEAR_BURN',
    'COLOR_BURN',
    'LIGHTEN',
    'SCREEN',
    'LINEAR_DODGE',
    'COLOR_DODGE',
    'OVERLAY',
    'SOFT_LIGHT',
    'HARD_LIGHT',
    'DIFFERENCE',
    'EXCLUSION',
    'HUE',
    'SATURATION',
    'COLOR',
    'LUMINOSITY',
    'PASS_THROUGH',
  ];

  ALL_BLEND_MODES.forEach((mode, idx) => {
    const col = idx % 10;
    const row = Math.floor(idx / 10);
    graph.createNode('RECTANGLE', blendBackdrop.id, {
      name: `blend-${mode}`,
      x: 12 + col * 58,
      y: 18 + row * 76,
      width: 48,
      height: 54,
      cornerRadius: 6,
      blendMode: mode,
      fills: [solid('#9333EA', 0.85)],
      strokes: [stroke('#0F172A', 1, 'INSIDE', { opacity: 0.25 })],
    });
  });

  const gradTypes = [
    ['GRADIENT_LINEAR', 'Linear'],
    ['GRADIENT_RADIAL', 'Radial'],
    ['GRADIENT_ANGULAR', 'Angular'],
    ['GRADIENT_DIAMOND', 'Diamond'],
  ];
  gradTypes.forEach(([type, label], idx) => {
    const gx = 20 + idx * 82;
    graph.createNode('ROUNDED_RECTANGLE', blends.id, {
      name: `grad-${label.toLowerCase()}`,
      x: gx,
      y: 236,
      width: 74,
      height: 84,
      cornerRadius: 10,
      fills: [
        gradient(type, [
          [0, '#F43F5E'],
          [0.5, '#F59E0B'],
          [1, '#3B82F6'],
        ]),
      ],
    });
    addLabel(graph, blends.id, `grad-lbl-${label.toLowerCase()}`, label, gx, 326, 74, {
      fontSize: 11,
      fontFamily: 'JetBrains Mono',
    });
  });

  // Embedded PNG, JPEG, and WebP image fills
  const imageAssets = [
    { name: 'image-fill-png', lblName: 'image-lbl-png', label: 'PNG 16x16', hash: pngHash, x: 356 },
    { name: 'image-fill-jpeg', lblName: 'image-lbl-jpeg', label: 'JPEG 16x16', hash: jpegHash, x: 447 },
    { name: 'image-fill-webp', lblName: 'image-lbl-webp', label: 'WebP 16x16', hash: webpHash, x: 538 },
  ];
  for (const asset of imageAssets) {
    graph.createNode('ROUNDED_RECTANGLE', blends.id, {
      name: asset.name,
      x: asset.x,
      y: 236,
      width: 82,
      height: 84,
      cornerRadius: 10,
      fills: [
        {
          type: 'IMAGE',
          imageHash: asset.hash,
          imageScaleMode: 'FILL',
          color: { r: 0, g: 0, b: 0, a: 1 },
          opacity: 1,
          visible: true,
        },
      ],
      strokes: [stroke('#0F172A', 1, 'INSIDE')],
    });
    addLabel(graph, blends.id, asset.lblName, asset.label, asset.x, 326, 82, {
      fontSize: 11,
      fontFamily: 'JetBrains Mono',
    });
  }

  // Multi-stack fills + multi-stack strokes (dash, align, caps, joins, independent weights)
  graph.createNode('ROUNDED_RECTANGLE', blends.id, {
    name: 'multistack-inside',
    x: 20,
    y: 356,
    width: 184,
    height: 96,
    cornerRadius: 10,
    fills: [
      solid('#1E293B'),
      gradient('GRADIENT_LINEAR', [
        [0, '#38BDF8', 0.55],
        [1, '#A855F7', 0.55],
      ]),
      solid('#FACC15', 0.2),
    ],
    strokes: [
      stroke('#0EA5E9', 6, 'INSIDE', { join: 'ROUND' }),
      stroke('#FFFFFF', 2, 'CENTER', { cap: 'ROUND', dashPattern: [8, 6] }),
      stroke('#F43F5E', 2, 'OUTSIDE', { join: 'BEVEL' }),
    ],
  });
  addLabel(graph, blends.id, 'ms-lbl-1', 'Multi fill + 3 strokes', 20, 458, 184, { fontSize: 11 });

  graph.createNode('RECTANGLE', blends.id, {
    name: 'independent-stroke-weights',
    x: 228,
    y: 356,
    width: 184,
    height: 96,
    fills: [solid('#F1F5F9')],
    strokes: [stroke('#0F172A', 2, 'INSIDE', { join: 'MITER', cap: 'SQUARE' })],
    independentStrokeWeights: true,
    borderTopWeight: 2,
    borderRightWeight: 6,
    borderBottomWeight: 10,
    borderLeftWeight: 4,
  });
  addLabel(graph, blends.id, 'ms-lbl-2', 'Independent weights', 228, 458, 184, { fontSize: 11 });

  graph.createNode('ROUNDED_RECTANGLE', blends.id, {
    name: 'dashed-outside',
    x: 436,
    y: 356,
    width: 184,
    height: 96,
    cornerRadius: 16,
    fills: [solid('#ECFEFF')],
    strokes: [stroke('#0891B2', 4, 'OUTSIDE', { cap: 'SQUARE', join: 'BEVEL', dashPattern: [12, 5, 3, 5] })],
  });
  addLabel(graph, blends.id, 'ms-lbl-3', 'Dashed outside bevel', 436, 458, 184, { fontSize: 11 });

  targets.push({ name: 'blends-and-paints', nodeId: blends.id, width: 640, height: 480 });

  // Artboard 3: Core 4 effects + rich multi-span Inter & JetBrains Mono text
  const effectsText = addArtboard(graph, page.id, 'effects-and-text', 1440, 0, 640, 480, '#F1F5F9');
  addLabel(graph, effectsText.id, 'title', 'Core 4 Effects & Rich Multi-Span Typography', 20, 16, 560, {
    textStyleId: textStyle.styleId,
    fontSize: 16,
    fontWeight: 600,
  });

  graph.createNode('ROUNDED_RECTANGLE', effectsText.id, {
    name: 'effect-drop-shadow',
    x: 24,
    y: 56,
    width: 132,
    height: 112,
    cornerRadius: 12,
    fills: [solid('#FFFFFF')],
    effects: [
      {
        type: 'DROP_SHADOW',
        color: hex('#0F172A', 0.35),
        offset: { x: 4, y: 8 },
        radius: 14,
        spread: 2,
        visible: true,
      },
    ],
  });
  addLabel(graph, effectsText.id, 'eff-lbl-1', 'DROP_SHADOW', 24, 182, 132, {
    fontSize: 11,
    fontFamily: 'JetBrains Mono',
  });

  graph.createNode('ROUNDED_RECTANGLE', effectsText.id, {
    name: 'effect-inner-shadow',
    x: 176,
    y: 56,
    width: 132,
    height: 112,
    cornerRadius: 12,
    fills: [solid('#E2E8F0')],
    effects: [
      {
        type: 'INNER_SHADOW',
        color: hex('#0F172A', 0.4),
        offset: { x: 3, y: 5 },
        radius: 10,
        spread: 1,
        visible: true,
      },
    ],
  });
  addLabel(graph, effectsText.id, 'eff-lbl-2', 'INNER_SHADOW', 176, 182, 132, {
    fontSize: 11,
    fontFamily: 'JetBrains Mono',
  });

  graph.createNode('ELLIPSE', effectsText.id, {
    name: 'effect-layer-blur',
    x: 332,
    y: 58,
    width: 124,
    height: 108,
    fills: [solid('#6366F1')],
    effects: [
      {
        type: 'LAYER_BLUR',
        color: hex('#000000', 0),
        offset: { x: 0, y: 0 },
        radius: 10,
        spread: 0,
        visible: true,
      },
    ],
  });
  addLabel(graph, effectsText.id, 'eff-lbl-3', 'LAYER_BLUR', 328, 182, 132, {
    fontSize: 11,
    fontFamily: 'JetBrains Mono',
  });

  // Colorful backdrop behind background blur glass card
  graph.createNode('RECTANGLE', effectsText.id, {
    name: 'blur-backdrop-a',
    x: 484,
    y: 58,
    width: 68,
    height: 108,
    fills: [solid('#F43F5E')],
  });
  graph.createNode('ELLIPSE', effectsText.id, {
    name: 'blur-backdrop-b',
    x: 526,
    y: 72,
    width: 84,
    height: 84,
    fills: [solid('#0EA5E9')],
  });
  graph.createNode('ROUNDED_RECTANGLE', effectsText.id, {
    name: 'effect-bg-blur',
    x: 480,
    y: 72,
    width: 136,
    height: 82,
    cornerRadius: 12,
    fills: [solid('#FFFFFF', 0.45)],
    strokes: [stroke('#FFFFFF', 1.5, 'INSIDE', { opacity: 0.75 })],
    effects: [
      {
        type: 'BACKGROUND_BLUR',
        color: hex('#000000', 0),
        offset: { x: 0, y: 0 },
        radius: 12,
        spread: 0,
        visible: true,
      },
    ],
  });
  addLabel(graph, effectsText.id, 'eff-lbl-4', 'BACKGROUND_BLUR', 480, 182, 140, {
    fontSize: 11,
    fontFamily: 'JetBrains Mono',
  });

  const richFrame = graph.createNode('FRAME', effectsText.id, {
    name: 'typography-card',
    x: 24,
    y: 224,
    width: 592,
    height: 228,
    cornerRadius: 12,
    fills: [solid('#FFFFFF')],
    effects: [
      {
        type: 'DROP_SHADOW',
        color: hex('#0F172A', 0.14),
        offset: { x: 0, y: 4 },
        radius: 12,
        spread: 0,
        visible: true,
      },
    ],
    effectStyleId: effectStyle.styleId,
  });

  const richCopy = 'Akort Engine renders Inter Regular, Bold 24, and JetBrains Mono tokens cleanly.';
  addLabel(graph, richFrame.id, 'rich-multi-span', richCopy, 24, 24, 544, {
    height: 88,
    fontSize: 16,
    fontWeight: 400,
    textAutoResize: 'HEIGHT',
    styleRuns: [
      { start: 0, length: 12, style: { fontFamily: 'Inter', fontWeight: 600, fontSize: 20, fills: [solid('#4F46E5')] } },
      { start: 21, length: 13, style: { fontFamily: 'Inter', fontWeight: 400, fontSize: 16, fills: [solid('#0F172A')] } },
      { start: 36, length: 7, style: { fontFamily: 'Inter', fontWeight: 700, fontSize: 24, fills: [solid('#DC2626')] } },
      { start: 49, length: 14, style: { fontFamily: 'JetBrains Mono', fontWeight: 500, fontSize: 15, fills: [solid('#0D9488')] } },
    ],
  });

  addLabel(graph, richFrame.id, 'mono-sample', 'const token = "bg/surface"; // JetBrains Mono 14px', 24, 128, 544, {
    fontFamily: 'JetBrains Mono',
    fontSize: 14,
    fontWeight: 400,
    color: '#334155',
  });

  addLabel(graph, richFrame.id, 'inter-weights', 'Inter weights: 400 Regular  /  500 Medium  /  700 Bold', 24, 168, 544, {
    fontFamily: 'Inter',
    fontSize: 14,
    fontWeight: 400,
    color: '#475569',
    styleRuns: [
      { start: 31, length: 10, style: { fontFamily: 'Inter', fontWeight: 500, fills: [solid('#1E293B')] } },
      { start: 46, length: 8, style: { fontFamily: 'Inter', fontWeight: 700, fills: [solid('#0F172A')] } },
    ],
  });

  targets.push({ name: 'effects-and-text', nodeId: effectsText.id, width: 640, height: 480 });

  // Artboard 4: Auto Layout v5 (horizontal, vertical, wrap, HUG/FILL) + CSS Grid
  const layoutBoard = addArtboard(graph, page.id, 'layout-and-grid', 2160, 0, 640, 480, '#FFFFFF');
  addLabel(graph, layoutBoard.id, 'title', 'Auto Layout v5 (H / V / Wrap / Hug / Fill) & CSS Grid', 20, 16, 560, {
    fontSize: 16,
    fontWeight: 600,
  });

  const alRow = graph.createNode('FRAME', layoutBoard.id, {
    name: 'autolayout-row',
    x: 20,
    y: 52,
    width: 600,
    height: 76,
    layoutMode: 'HORIZONTAL',
    primaryAxisAlign: 'SPACE_BETWEEN',
    counterAxisAlign: 'CENTER',
    primaryAxisSizing: 'FIXED',
    counterAxisSizing: 'HUG',
    itemSpacing: 12,
    paddingTop: 12,
    paddingRight: 16,
    paddingBottom: 12,
    paddingLeft: 16,
    cornerRadius: 10,
    fills: [solid('#EEF2FF')],
  });
  graph.createNode('ROUNDED_RECTANGLE', alRow.id, {
    name: 'row-fixed',
    width: 96,
    height: 44,
    cornerRadius: 6,
    fills: [solid('#4F46E5')],
  });
  graph.createNode('ROUNDED_RECTANGLE', alRow.id, {
    name: 'row-grow-fill',
    width: 120,
    height: 44,
    cornerRadius: 6,
    layoutGrow: 1,
    fills: [solid('#0EA5E9')],
  });
  graph.createNode('ROUNDED_RECTANGLE', alRow.id, {
    name: 'row-end',
    width: 96,
    height: 44,
    cornerRadius: 6,
    fills: [solid('#10B981')],
  });

  const alCol = graph.createNode('FRAME', layoutBoard.id, {
    name: 'autolayout-column',
    x: 20,
    y: 142,
    width: 220,
    height: 150,
    layoutMode: 'VERTICAL',
    primaryAxisAlign: 'MIN',
    counterAxisAlign: 'STRETCH',
    primaryAxisSizing: 'FIXED',
    counterAxisSizing: 'FIXED',
    itemSpacing: 8,
    paddingTop: 12,
    paddingRight: 12,
    paddingBottom: 12,
    paddingLeft: 12,
    cornerRadius: 10,
    fills: [solid('#F8FAFC')],
    strokes: [stroke('#CBD5E1', 1, 'INSIDE')],
  });
  for (let i = 0; i < 3; i++) {
    graph.createNode('ROUNDED_RECTANGLE', alCol.id, {
      name: `col-item-${i + 1}`,
      width: 196,
      height: 32,
      cornerRadius: 6,
      fills: [solid(['#F43F5E', '#F59E0B', '#6366F1'][i])],
    });
  }

  const alWrap = graph.createNode('FRAME', layoutBoard.id, {
    name: 'autolayout-wrap',
    x: 260,
    y: 142,
    width: 360,
    height: 150,
    layoutMode: 'HORIZONTAL',
    layoutWrap: 'WRAP',
    primaryAxisAlign: 'MIN',
    counterAxisAlign: 'MIN',
    primaryAxisSizing: 'FIXED',
    counterAxisSizing: 'FIXED',
    itemSpacing: 8,
    counterAxisSpacing: 8,
    paddingTop: 12,
    paddingRight: 12,
    paddingBottom: 12,
    paddingLeft: 12,
    cornerRadius: 10,
    fills: [solid('#FEFCE8')],
    strokes: [stroke('#FDE047', 1, 'INSIDE')],
  });
  const wrapWidths = [74, 96, 68, 84, 110, 72, 92, 64];
  wrapWidths.forEach((w, idx) => {
    graph.createNode('ROUNDED_RECTANGLE', alWrap.id, {
      name: `chip-${idx + 1}`,
      width: w,
      height: 30,
      cornerRadius: 15,
      fills: [solid(idx % 2 === 0 ? '#CA8A04' : '#EA580C')],
    });
  });

  // CSS Grid container — OpenPencil skips layoutMode='GRID' during export, so attach real Kiwi Grid wire fields.
  const gridW = 600;
  const gridH = 144;
  const gridPad = EXPECTED_KITCHEN_SINK_GRID.padding;
  const gridColGap = EXPECTED_KITCHEN_SINK_GRID.colGap;
  const gridRowGap = EXPECTED_KITCHEN_SINK_GRID.rowGap;
  const gridCols = [
    { sizing: 'FIXED', value: 120 },
    { sizing: 'FR', value: 1 },
    { sizing: 'FR', value: 2 },
  ];
  const gridRows = [
    { sizing: 'FIXED', value: 52 },
    { sizing: 'FR', value: 1 },
  ];
  const gridColGuids = gridCols.map((_, i) => ({ sessionID: 100, localID: 9001 + i }));
  const gridRowGuids = gridRows.map((_, i) => ({ sessionID: 100, localID: 9011 + i }));
  const colLayout = computeGridTrackLayout(gridCols, gridW, gridPad, gridPad, gridColGap);
  const rowLayout = computeGridTrackLayout(gridRows, gridH, gridPad, gridPad, gridRowGap);

  const grid = graph.createNode('FRAME', layoutBoard.id, {
    name: 'css-grid',
    x: 20,
    y: 312,
    width: gridW,
    height: gridH,
    layoutMode: 'GRID',
    gridTemplateColumns: gridCols,
    gridTemplateRows: gridRows,
    gridColumnGap: gridColGap,
    gridRowGap: gridRowGap,
    paddingTop: gridPad,
    paddingRight: gridPad,
    paddingBottom: gridPad,
    paddingLeft: gridPad,
    cornerRadius: 10,
    fills: [solid('#ECFDF5')],
    strokes: [stroke('#6EE7B7', 1, 'INSIDE')],
  });
  grid.source.fig.rawNodeFields = {
    ...grid.source.fig.rawNodeFields,
    stackMode: 'GRID',
    gridColumnGap: gridColGap,
    gridRowGap: gridRowGap,
    stackVerticalPadding: gridPad,
    stackHorizontalPadding: gridPad,
    stackPaddingBottom: gridPad,
    stackPaddingRight: gridPad,
    gridColumns: { entries: gridColGuids.map((id, i) => ({ id, position: String.fromCharCode(33 + i) })) },
    gridColumnsSizing: { entries: gridCols.map((t, i) => ({ id: gridColGuids[i], trackSize: toKiwiTrackSize(t) })) },
    gridRows: { entries: gridRowGuids.map((id, i) => ({ id, position: String.fromCharCode(33 + i) })) },
    gridRowsSizing: { entries: gridRows.map((t, i) => ({ id: gridRowGuids[i], trackSize: toKiwiTrackSize(t) })) },
  };
  const gridCells = [
    { name: 'cell-a', row: 1, col: 1, rowSpan: 2, colSpan: 1, color: '#059669' },
    { name: 'cell-b', row: 1, col: 2, rowSpan: 1, colSpan: 2, color: '#0284C7' },
    { name: 'cell-c', row: 2, col: 2, rowSpan: 1, colSpan: 1, color: '#7C3AED' },
    { name: 'cell-d', row: 2, col: 3, rowSpan: 1, colSpan: 1, color: '#DB2777' },
  ];
  for (const cell of gridCells) {
    const r0 = cell.row - 1;
    const c0 = cell.col - 1;
    const x = colLayout.offsets[c0];
    const y = rowLayout.offsets[r0];
    const width =
      colLayout.sizes.slice(c0, c0 + cell.colSpan).reduce((sum, s) => sum + s, 0) +
      Math.max(0, cell.colSpan - 1) * gridColGap;
    const height =
      rowLayout.sizes.slice(r0, r0 + cell.rowSpan).reduce((sum, s) => sum + s, 0) +
      Math.max(0, cell.rowSpan - 1) * gridRowGap;
    const cellNode = graph.createNode('ROUNDED_RECTANGLE', grid.id, {
      name: cell.name,
      x,
      y,
      width,
      height,
      cornerRadius: 6,
      fills: [solid(cell.color)],
      gridPosition: {
        row: cell.row,
        column: cell.col,
        rowSpan: cell.rowSpan,
        columnSpan: cell.colSpan,
      },
    });
    cellNode.source.fig.rawNodeFields = {
      ...cellNode.source.fig.rawNodeFields,
      gridRowAnchor: gridRowGuids[r0],
      gridColumnAnchor: gridColGuids[c0],
      gridRowSpan: cell.rowSpan,
      gridColumnSpan: cell.colSpan,
    };
  }

  targets.push({ name: 'layout-and-grid', nodeId: layoutBoard.id, width: 640, height: 480 });

  // Artboard 5: Components, ComponentSet variants, Instances with overrides, Variable modes, Shared styles
  const compBoard = addArtboard(graph, page.id, 'components-and-tokens', 2880, 0, 640, 480, '#F8FAFC');
  addLabel(graph, compBoard.id, 'title', 'ComponentSet, Variants, Instance Overrides & Variable Modes', 20, 16, 590, {
    fontSize: 15,
    fontWeight: 600,
  });

  const collection = graph.createCollection('Theme');
  const lightModeId = collection.modes[0].modeId;
  graph.renameMode?.(collection.id, lightModeId, 'light');
  collection.modes[0].name = 'light';
  const darkModeId = graph.createMode(collection.id, 'dark');

  const varBg = graph.createVariable('bg/surface', 'COLOR', collection.id, hex('#FFFFFF'));
  varBg.valuesByMode[darkModeId] = hex('#0F172A');
  const varFg = graph.createVariable('fg/primary', 'COLOR', collection.id, hex('#0F172A'));
  varFg.valuesByMode[darkModeId] = hex('#F8FAFC');
  const varAccent = graph.createVariable('accent/brand', 'COLOR', collection.id, hex('#4F46E5'));
  varAccent.valuesByMode[darkModeId] = hex('#38BDF8');
  const varRadius = graph.createVariable('radius/card', 'FLOAT', collection.id, 12);
  varRadius.valuesByMode[darkModeId] = 6;

  // Component set with 2 variants
  const buttonSet = graph.createNode('COMPONENT_SET', compBoard.id, {
    name: 'Button',
    x: 20,
    y: 52,
    width: 340,
    height: 84,
    fills: [solid('#FFFFFF')],
    strokes: [stroke('#94A3B8', 1, 'INSIDE', { dashPattern: [4, 4] })],
    cornerRadius: 8,
  });
  const primaryVariant = graph.createNode('COMPONENT', buttonSet.id, {
    name: 'Variant=Primary',
    x: 16,
    y: 20,
    width: 142,
    height: 44,
    cornerRadius: 8,
    fills: [solid('#4F46E5')],
    fillStyleId: fillStyle.styleId,
  });
  addLabel(graph, primaryVariant.id, 'label', 'Primary Action', 22, 13, 100, {
    fontSize: 13,
    fontWeight: 600,
    color: '#FFFFFF',
  });

  const secondaryVariant = graph.createNode('COMPONENT', buttonSet.id, {
    name: 'Variant=Secondary',
    x: 178,
    y: 20,
    width: 146,
    height: 44,
    cornerRadius: 8,
    fills: [solid('#E2E8F0')],
    strokes: [stroke('#64748B', 1, 'INSIDE')],
  });
  addLabel(graph, secondaryVariant.id, 'label', 'Secondary Action', 18, 13, 114, {
    fontSize: 13,
    fontWeight: 500,
    color: '#0F172A',
  });

  // Component instance with overridden fill & text
  const inst = graph.createInstance(primaryVariant.id, compBoard.id, {
    name: 'button-instance-override',
    x: 396,
    y: 72,
    fills: [solid('#059669')],
  });
  overrideInstanceText(graph, inst, 'Overridden!');
  addLabel(graph, compBoard.id, 'inst-lbl', 'Instance w/ override', 396, 126, 160, { fontSize: 11 });

  // Light mode bound card
  const lightCard = graph.createNode('FRAME', compBoard.id, {
    name: 'token-card-light',
    x: 20,
    y: 176,
    width: 288,
    height: 268,
    cornerRadius: 12,
    fills: [solid('#FFFFFF')],
    strokes: [stroke('#CBD5E1', 1, 'INSIDE')],
    variableModes: { [collection.id]: lightModeId },
  });
  graph.bindVariable(lightCard.id, 'fills/0/color', varBg.id);
  graph.bindVariable(lightCard.id, 'cornerRadius', varRadius.id);
  const lightTitle = addLabel(graph, lightCard.id, 'card-title', 'Light Mode Tokens', 20, 20, 240, {
    fontSize: 16,
    fontWeight: 600,
    color: '#0F172A',
  });
  graph.bindVariable(lightTitle.id, 'fills/0/color', varFg.id);
  const lightSwatch = graph.createNode('ROUNDED_RECTANGLE', lightCard.id, {
    name: 'accent-swatch',
    x: 20,
    y: 64,
    width: 248,
    height: 120,
    cornerRadius: 8,
    fills: [solid('#4F46E5')],
  });
  graph.bindVariable(lightSwatch.id, 'fills/0/color', varAccent.id);
  addLabel(graph, lightCard.id, 'light-meta', 'bg/surface + accent/brand', 20, 204, 248, {
    fontFamily: 'JetBrains Mono',
    fontSize: 11,
    color: '#475569',
  });

  // Dark mode bound card (explicit mode override)
  const darkCard = graph.createNode('FRAME', compBoard.id, {
    name: 'token-card-dark',
    x: 332,
    y: 176,
    width: 288,
    height: 268,
    cornerRadius: 6,
    fills: [solid('#0F172A')],
    strokes: [stroke('#334155', 1, 'INSIDE')],
    variableModes: { [collection.id]: darkModeId },
  });
  graph.bindVariable(darkCard.id, 'fills/0/color', varBg.id);
  graph.bindVariable(darkCard.id, 'cornerRadius', varRadius.id);
  const darkTitle = addLabel(graph, darkCard.id, 'card-title', 'Dark Mode Tokens', 20, 20, 240, {
    fontSize: 16,
    fontWeight: 600,
    color: '#F8FAFC',
  });
  graph.bindVariable(darkTitle.id, 'fills/0/color', varFg.id);
  const darkSwatch = graph.createNode('ROUNDED_RECTANGLE', darkCard.id, {
    name: 'accent-swatch',
    x: 20,
    y: 64,
    width: 248,
    height: 120,
    cornerRadius: 8,
    fills: [solid('#38BDF8')],
  });
  graph.bindVariable(darkSwatch.id, 'fills/0/color', varAccent.id);
  addLabel(graph, darkCard.id, 'dark-meta', 'mode=dark explicit override', 20, 204, 248, {
    fontFamily: 'JetBrains Mono',
    fontSize: 11,
    color: '#94A3B8',
  });

  targets.push({ name: 'components-and-tokens', nodeId: compBoard.id, width: 640, height: 480 });

  return { graph, targets };
}

function buildModeOverrideRef({ SceneGraph }) {
  const graph = new SceneGraph(makeIdGenerator(200));
  const page = graph.getPages()[0] ?? graph.addPage('Mode Override Reference');
  graph.updateNode(page.id, { name: 'Mode Override Reference' });

  const collection = graph.createCollection('Theme');
  const lightModeId = collection.modes[0].modeId;
  graph.renameMode?.(collection.id, lightModeId, 'light');
  collection.modes[0].name = 'light';
  const darkModeId = graph.createMode(collection.id, 'dark');

  const themeValues = {
    'bg/surface': { type: 'COLOR', light: '#FFFFFF', dark: '#0F172A' },
    'fg/primary': { type: 'COLOR', light: '#0F172A', dark: '#F8FAFC' },
    'fg/muted': { type: 'COLOR', light: '#475569', dark: '#94A3B8' },
    'accent/brand': { type: 'COLOR', light: '#4F46E5', dark: '#38BDF8' },
    'btn/bg': { type: 'COLOR', light: '#EEF2FF', dark: '#1E293B' },
    'radius/card': { type: 'FLOAT', light: 12, dark: 6 },
  };
  const vars = {};
  for (const [name, spec] of Object.entries(themeValues)) {
    const lightVal = spec.type === 'COLOR' ? hex(spec.light) : spec.light;
    const darkVal = spec.type === 'COLOR' ? hex(spec.dark) : spec.dark;
    const v = graph.createVariable(name, spec.type, collection.id, lightVal);
    v.valuesByMode[darkModeId] = darkVal;
    vars[name] = v;
  }

  const buildThemeBoard = (name, x, y, modeKey) => {
    const isBound = modeKey === 'input';
    const valKey = isBound ? 'light' : modeKey;
    const board = addArtboard(graph, page.id, name, x, y, 480, 320, themeValues['bg/surface'][valKey]);
    const heading = addLabel(graph, board.id, 'heading', 'Theme Reference', 28, 28, 420, {
      fontSize: 20,
      fontWeight: 600,
      color: themeValues['fg/primary'][valKey],
    });
    const sub = addLabel(graph, board.id, 'sub', 'bg/surface  fg/primary  accent/brand', 28, 62, 420, {
      fontFamily: 'JetBrains Mono',
      fontSize: 12,
      color: themeValues['fg/muted'][valKey],
    });
    const panel = graph.createNode('ROUNDED_RECTANGLE', board.id, {
      name: 'accent-panel',
      x: 28,
      y: 100,
      width: 424,
      height: 120,
      cornerRadius: themeValues['radius/card'][valKey],
      fills: [solid(themeValues['accent/brand'][valKey])],
    });
    const pill = graph.createNode('ROUNDED_RECTANGLE', board.id, {
      name: 'action-pill',
      x: 28,
      y: 244,
      width: 180,
      height: 44,
      cornerRadius: 8,
      fills: [solid(themeValues['btn/bg'][valKey])],
      strokes: [stroke(themeValues['accent/brand'][valKey], 1.5, 'INSIDE')],
    });
    const actionLbl = addLabel(graph, board.id, 'action-lbl', 'Theme Action', 56, 258, 140, {
      fontSize: 13,
      fontWeight: 500,
      color: themeValues['fg/primary'][valKey],
    });
    if (isBound) {
      graph.bindVariable(board.id, 'fills/0/color', vars['bg/surface'].id);
      graph.bindVariable(heading.id, 'fills/0/color', vars['fg/primary'].id);
      graph.bindVariable(sub.id, 'fills/0/color', vars['fg/muted'].id);
      graph.bindVariable(panel.id, 'fills/0/color', vars['accent/brand'].id);
      graph.bindVariable(panel.id, 'cornerRadius', vars['radius/card'].id);
      graph.bindVariable(pill.id, 'fills/0/color', vars['btn/bg'].id);
      graph.bindVariable(pill.id, 'strokes/0/color', vars['accent/brand'].id);
      graph.bindVariable(actionLbl.id, 'fills/0/color', vars['fg/primary'].id);
    }
    return board;
  };

  const targets = [];

  const dark = buildThemeBoard('theme-dark', 0, 0, 'dark');
  const light = buildThemeBoard('theme-light', 540, 0, 'light');
  const themeInput = buildThemeBoard('theme-input', 0, 380, 'input');

  const buildOverrideBoard = (name, x, y, applyOverride) => {
    const board = addArtboard(graph, page.id, name, x, y, 480, 320, '#F8FAFC');
    addLabel(graph, board.id, 'heading', 'Instance Override Reference', 28, 28, 420, {
      fontSize: 20,
      fontWeight: 600,
      color: '#0F172A',
    });
    const baseComp = graph.createNode('COMPONENT', board.id, {
      name: 'RefButton',
      x: 28,
      y: 96,
      width: 196,
      height: 56,
      cornerRadius: 10,
      fills: [solid('#4F46E5')],
    });
    addLabel(graph, baseComp.id, 'btn-label', 'Default Label', 44, 19, 120, {
      fontSize: 14,
      fontWeight: 600,
      color: '#FFFFFF',
    });
    const inst = graph.createInstance(baseComp.id, board.id, {
      name: 'RefButton-Override',
      x: 256,
      y: 96,
      ...(applyOverride ? { fills: [solid('#059669')] } : {}),
    });
    if (applyOverride) {
      overrideInstanceText(graph, inst, 'Overridden Copy');
    }
    addLabel(graph, board.id, 'note', 'Left: main component  |  Right: fill+text override', 28, 192, 424, {
      fontFamily: 'JetBrains Mono',
      fontSize: 11,
      color: '#475569',
    });
    return board;
  };

  const overrideBoard = buildOverrideBoard('instance-override', 1080, 0, true);
  const overrideInput = buildOverrideBoard('instance-override-input', 540, 380, false);

  targets.push({
    name: 'theme-dark',
    nodeId: dark.id,
    width: 480,
    height: 320,
    inputFile: 'tests/fixtures/mode_override_ref.fig',
    inputNodeId: themeInput.id,
    modeCollection: 'Theme',
    mode: 'dark',
  });
  targets.push({
    name: 'theme-light',
    nodeId: light.id,
    width: 480,
    height: 320,
    inputFile: 'tests/fixtures/mode_override_ref.fig',
    inputNodeId: themeInput.id,
    modeCollection: 'Theme',
    mode: 'light',
  });
  targets.push({
    name: 'instance-override',
    nodeId: overrideBoard.id,
    width: 480,
    height: 320,
    inputFile: 'tests/fixtures/mode_override_ref.fig',
    inputNodeId: overrideInput.id,
    overrideTarget: 'RefButton-Override',
    overrideFill: '#059669',
    overrideText: 'Overridden Copy',
  });

  return { graph, targets };
}

function tomlString(value) {
  return JSON.stringify(String(value));
}

function serializeManifest({ suites, targets }) {
  const lines = [
    '# Generated by scripts/gen-oracle-fixtures.mjs — do not edit by hand.',
    'schema_version = 1',
    `openpencil_version = ${tomlString(REQUIRED_OPENPENCIL_VERSION)}`,
    'font_policy = "strict"',
    'font_dirs = ["assets/fonts"]',
    `timeout_base_secs = ${TIMEOUT_BASE_SECS}`,
    `timeout_per_target_secs = ${TIMEOUT_PER_TARGET_SECS}`,
    '',
  ];

  for (const [key, suite] of Object.entries(suites)) {
    lines.push(`[suites.${key}]`);
    lines.push(`provenance = ${tomlString(suite.provenance)}`);
    lines.push(`blocking = ${suite.blocking ? 'true' : 'false'}`);
    lines.push(`file = ${tomlString(suite.file)}`);
    lines.push(`sha256 = ${tomlString(suite.sha256)}`);
    lines.push('');
  }

  for (const target of targets) {
    lines.push('[[targets]]');
    lines.push(`name = ${tomlString(target.name)}`);
    lines.push(`suite = ${tomlString(target.suite)}`);
    lines.push(`provenance = ${tomlString(target.provenance)}`);
    lines.push(`blocking = ${target.blocking ? 'true' : 'false'}`);
    lines.push(`file = ${tomlString(target.file)}`);
    lines.push(`node_id = ${tomlString(target.nodeId)}`);
    lines.push(`width = ${target.width}`);
    lines.push(`height = ${target.height}`);
    lines.push(`sha256 = ${tomlString(target.sha256)}`);
    if (target.nodeName !== undefined && target.nodeName !== target.name) {
      lines.push(`node_name = ${tomlString(target.nodeName)}`);
    }
    if (target.inputFile !== undefined) lines.push(`input_file = ${tomlString(target.inputFile)}`);
    if (target.inputNodeId !== undefined) lines.push(`input_node_id = ${tomlString(target.inputNodeId)}`);
    if (target.modeCollection !== undefined) lines.push(`mode_collection = ${tomlString(target.modeCollection)}`);
    if (target.mode !== undefined) lines.push(`mode = ${tomlString(target.mode)}`);
    if (target.overrideTarget !== undefined) lines.push(`override_target = ${tomlString(target.overrideTarget)}`);
    if (target.overrideFill !== undefined) lines.push(`override_fill = ${tomlString(target.overrideFill)}`);
    if (target.overrideText !== undefined) lines.push(`override_text = ${tomlString(target.overrideText)}`);
    lines.push('');
  }

  return lines.join('\n');
}

function parseTomlValue(raw) {
  const val = raw.trim();
  if (val === 'true') return true;
  if (val === 'false') return false;
  if (/^-?\d+$/.test(val)) return Number.parseInt(val, 10);
  if (val.startsWith('"') && val.endsWith('"')) return JSON.parse(val);
  if (val.startsWith('[') && val.endsWith(']')) {
    return JSON.parse(val);
  }
  throw new Error(`Unsupported TOML value: ${raw}`);
}

function parseManifestToml(text) {
  const doc = { suites: {}, targets: [] };
  let currentTarget = null;
  let currentSuite = null;

  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith('#')) continue;
    if (line === '[[targets]]') {
      currentSuite = null;
      currentTarget = {};
      doc.targets.push(currentTarget);
      continue;
    }
    const suiteMatch = /^\[suites\.([A-Za-z0-9_-]+)\]$/.exec(line);
    if (suiteMatch) {
      currentTarget = null;
      currentSuite = {};
      doc.suites[suiteMatch[1]] = currentSuite;
      continue;
    }
    const kvMatch = /^([A-Za-z0-9_]+)\s*=\s*(.+)$/.exec(line);
    if (!kvMatch) {
      throw new Error(`Could not parse TOML line: ${line}`);
    }
    const [, key, rawVal] = kvMatch;
    const value = parseTomlValue(rawVal);
    if (currentTarget) {
      currentTarget[key] = value;
    } else if (currentSuite) {
      currentSuite[key] = value;
    } else {
      doc[key] = value;
    }
  }
  return doc;
}

function parsePngIhdr(buf) {
  if (buf.length < 24) {
    throw new Error(`PNG too small (${buf.length} bytes)`);
  }
  if (!buf.subarray(0, 8).equals(PNG_MAGIC)) {
    throw new Error('Invalid PNG magic bytes');
  }
  const chunkLen = buf.readUInt32BE(8);
  const chunkType = buf.toString('ascii', 12, 16);
  if (chunkType !== 'IHDR' || chunkLen !== 13) {
    throw new Error(`Unexpected PNG first chunk: ${chunkType} (len=${chunkLen})`);
  }
  return {
    width: buf.readUInt32BE(16),
    height: buf.readUInt32BE(20),
  };
}

function runCommand(bin, args, opts = {}) {
  if (opts.timeoutMs !== undefined && (!Number.isFinite(opts.timeoutMs) || opts.timeoutMs <= 0)) {
    throw new Error(`Invalid timeoutMs (${opts.timeoutMs}) for command (${bin} ${args.join(' ')})`);
  }
  const res = spawnSync(bin, args, {
    encoding: 'utf8',
    timeout: opts.timeoutMs,
    env: opts.env ?? process.env,
    maxBuffer: 16 * 1024 * 1024,
  });
  if (res.error) {
    const suffix = res.error.code === 'ETIMEDOUT' ? ` (timed out after ${opts.timeoutMs}ms)` : '';
    throw new Error(`Command failed (${bin} ${args.join(' ')})${suffix}: ${res.error.message}`);
  }
  return res;
}

async function generateFixtures() {
  const { bin, real } = resolveOpenPencilBin();
  const verRes = runCommand(bin, ['--version'], { timeoutMs: 15_000 });
  const version = (verRes.stdout || '').trim();
  if (verRes.status !== 0 || version !== REQUIRED_OPENPENCIL_VERSION) {
    throw new Error(
      `Expected openpencil version ${REQUIRED_OPENPENCIL_VERSION}, got "${version}" (exit ${verRes.status})`,
    );
  }

  const { sceneGraph, sharedStyles, figIo } = await loadOpenPencilModules(real);
  fs.mkdirSync(FIXTURES_DIR, { recursive: true });

  const ks = buildKitchenSink(sceneGraph, sharedStyles);
  const ksBytes = Buffer.from(await figIo.exportFigFile(ks.graph, { documentName: 'kitchen_sink' }));
  const ksRel = 'tests/fixtures/kitchen_sink.fig';
  const ksAbs = path.join(REPO_ROOT, ksRel);
  fs.writeFileSync(ksAbs, ksBytes);
  const ksSha = sha256Hex(ksBytes);

  const mor = buildModeOverrideRef(sceneGraph);
  const morBytes = Buffer.from(await figIo.exportFigFile(mor.graph, { documentName: 'mode_override_ref' }));
  const morRel = 'tests/fixtures/mode_override_ref.fig';
  const morAbs = path.join(REPO_ROOT, morRel);
  fs.writeFileSync(morAbs, morBytes);
  const morSha = sha256Hex(morBytes);

  const suites = {
    kitchen_sink: {
      provenance: 'synthetic_kitchen_sink',
      blocking: true,
      file: ksRel,
      sha256: ksSha,
    },
    mode_override_ref: {
      provenance: 'synthetic_kitchen_sink',
      blocking: true,
      file: morRel,
      sha256: morSha,
    },
    akort_suite: {
      provenance: 'absent_unverified',
      blocking: false,
      file: 'tests/fixtures/akort_suite.fig',
      sha256: '',
    },
  };

  const targets = [
    ...ks.targets.map((t) => ({
      ...t,
      suite: 'kitchen_sink',
      provenance: 'synthetic_kitchen_sink',
      blocking: true,
      file: ksRel,
      sha256: ksSha,
    })),
    ...mor.targets.map((t) => ({
      ...t,
      suite: 'mode_override_ref',
      provenance: 'synthetic_kitchen_sink',
      blocking: true,
      file: morRel,
      sha256: morSha,
    })),
  ];

  const akortSuiteSrc = resolveAkortSuiteSourcePath();
  if (akortSuiteSrc) {
    const extBytes = fs.readFileSync(akortSuiteSrc);
    const extRel = 'tests/fixtures/akort_suite.fig';
    const extAbs = path.join(REPO_ROOT, extRel);
    const extSha = sha256Hex(extBytes);
    const extGraph = await figIo.parseFigFile(new Uint8Array(extBytes));
    const extTargets = extractAkortSuiteTargets(extGraph);
    if (path.resolve(akortSuiteSrc) !== path.resolve(extAbs)) {
      fs.writeFileSync(extAbs, extBytes);
    }
    suites.akort_suite = {
      provenance: 'authentic_akort_suite',
      blocking: true,
      file: extRel,
      sha256: extSha,
    };
    targets.push(
      ...extTargets.map((t) => ({
        ...t,
        suite: 'akort_suite',
        provenance: 'authentic_akort_suite',
        blocking: true,
        file: extRel,
        sha256: extSha,
      })),
    );
  }

  fs.writeFileSync(MANIFEST_PATH, serializeManifest({ suites, targets }), 'utf8');

  console.log(`Generated ${ksRel} (${ksBytes.length} bytes, sha256=${ksSha})`);
  console.log(`Generated ${morRel} (${morBytes.length} bytes, sha256=${morSha})`);
  console.log(`akort_suite provenance=${suites.akort_suite.provenance} blocking=${suites.akort_suite.blocking}`);
  console.log(`Generated tests/fixtures/oracle_manifest.toml (${targets.length} blocking targets)`);
}

function readZipEntries(buf) {
  let eocdOffset = -1;
  const minOffset = Math.max(0, buf.length - 65557);
  for (let i = buf.length - 22; i >= minOffset; i--) {
    if (buf.readUInt32LE(i) === 0x06054b50) {
      eocdOffset = i;
      break;
    }
  }
  if (eocdOffset === -1) {
    throw new Error('Invalid ZIP archive: End of Central Directory record not found');
  }
  const totalEntries = buf.readUInt16LE(eocdOffset + 10);
  let cdOffset = buf.readUInt32LE(eocdOffset + 16);
  const entries = new Map();
  for (let i = 0; i < totalEntries; i++) {
    if (cdOffset + 46 > buf.length || buf.readUInt32LE(cdOffset) !== 0x02014b50) {
      throw new Error(`Invalid ZIP central directory header at offset ${cdOffset}`);
    }
    const method = buf.readUInt16LE(cdOffset + 10);
    const compressedSize = buf.readUInt32LE(cdOffset + 20);
    const nameLen = buf.readUInt16LE(cdOffset + 28);
    const extraLen = buf.readUInt16LE(cdOffset + 30);
    const commentLen = buf.readUInt16LE(cdOffset + 32);
    const localOffset = buf.readUInt32LE(cdOffset + 42);
    const name = buf.toString('utf8', cdOffset + 46, cdOffset + 46 + nameLen);
    cdOffset += 46 + nameLen + extraLen + commentLen;
    if (name.endsWith('/')) continue;
    if (localOffset + 30 > buf.length || buf.readUInt32LE(localOffset) !== 0x04034b50) {
      throw new Error(`Invalid ZIP local file header for "${name}" at offset ${localOffset}`);
    }
    const localNameLen = buf.readUInt16LE(localOffset + 26);
    const localExtraLen = buf.readUInt16LE(localOffset + 28);
    const dataStart = localOffset + 30 + localNameLen + localExtraLen;
    const dataEnd = dataStart + compressedSize;
    if (dataEnd > buf.length) {
      throw new Error(`Truncated ZIP entry "${name}" (${dataEnd} > ${buf.length})`);
    }
    const raw = buf.subarray(dataStart, dataEnd);
    let data;
    if (method === 0) {
      data = Buffer.from(raw);
    } else if (method === 8) {
      data = zlib.inflateRawSync(raw);
    } else {
      throw new Error(`Unsupported ZIP compression method ${method} for "${name}"`);
    }
    entries.set(name, data);
  }
  return entries;
}

function verifyKitchenSinkImages(figBuf, suiteFile) {
  const entries = readZipEntries(figBuf);
  const found = { png: [], jpeg: [], webp: [] };
  for (const [name, data] of entries) {
    if (!name.startsWith('images/')) continue;
    if (data.length >= 8 && data.subarray(0, 8).equals(PNG_MAGIC)) {
      found.png.push({ name, bytes: data.length });
    } else if (data.length >= 3 && data.subarray(0, 3).equals(JPEG_MAGIC)) {
      found.jpeg.push({ name, bytes: data.length });
    } else if (data.length >= 12 && data.subarray(0, 4).equals(WEBP_RIFF) && data.subarray(8, 12).equals(WEBP_MAGIC)) {
      found.webp.push({ name, bytes: data.length });
    }
  }
  for (const fmt of ['png', 'jpeg', 'webp']) {
    if (found[fmt].length === 0) {
      throw new Error(`${suiteFile} is missing an embedded ${fmt.toUpperCase()} blob inside images/`);
    }
  }
  for (const fmt of ['png', 'jpeg', 'webp']) {
    const first = found[fmt][0];
    console.log(`OK   image=${fmt.toUpperCase()} entry=${first.name} bytes=${first.bytes}`);
  }
}

function requireNonEmptyString(obj, field, context) {
  if (typeof obj[field] !== 'string' || obj[field].length === 0) {
    throw new Error(`${context} missing required string field "${field}"`);
  }
}

function assertTrackMap(entries, sizingEntries, expectedTracks, label, ctx) {
  if (!Array.isArray(entries) || entries.length !== expectedTracks.length) {
    throw new Error(`${ctx} expected ${expectedTracks.length} ${label} entries, got ${entries?.length ?? 0}`);
  }
  if (!Array.isArray(sizingEntries) || sizingEntries.length !== expectedTracks.length) {
    throw new Error(`${ctx} expected ${expectedTracks.length} ${label}Sizing entries, got ${sizingEntries?.length ?? 0}`);
  }
  for (let i = 0; i < entries.length; i++) {
    if (typeof entries[i]?.position !== 'string' || entries[i].position.length === 0) {
      throw new Error(`${ctx} ${label}[${i}] is missing a non-empty position string`);
    }
  }
  const ordered = [...entries].sort((a, b) => (a.position < b.position ? -1 : a.position > b.position ? 1 : 0));
  for (let i = 1; i < ordered.length; i++) {
    if (ordered[i - 1].position >= ordered[i].position) {
      throw new Error(`${ctx} ${label} positions are not strictly ascending`);
    }
  }
  const sizingByGuid = new Map();
  for (const se of sizingEntries) {
    const key = guidKey(se.id);
    if (!key) throw new Error(`${ctx} ${label}Sizing entry missing valid GUID`);
    sizingByGuid.set(key, se.trackSize);
  }
  const orderedKeys = [];
  const seen = new Set();
  for (let i = 0; i < ordered.length; i++) {
    const key = guidKey(ordered[i].id);
    if (!key || seen.has(key)) {
      throw new Error(`${ctx} ${label}[${i}] has missing or duplicate GUID "${key}"`);
    }
    seen.add(key);
    const ts = sizingByGuid.get(key);
    if (!ts) {
      throw new Error(`${ctx} ${label}Sizing missing entry for track GUID "${key}"`);
    }
    const exp = expectedTracks[i];
    const min = ts.minSizing;
    const max = ts.maxSizing;
    if (
      min?.type !== exp.type ||
      min?.value !== exp.value ||
      max?.type !== exp.type ||
      max?.value !== exp.value
    ) {
      throw new Error(
        `${ctx} ${label}[${i}] sizing mismatch: expected ${exp.type} ${exp.value}, got min=${min?.type}:${min?.value} max=${max?.type}:${max?.value}`,
      );
    }
    orderedKeys.push(key);
  }
  return orderedKeys;
}

async function verifyKitchenSinkGrid(figBuf, parsedGraph, suiteFile, kiwiCodec, kiwiParse) {
  const ctx = `${suiteFile} css-grid`;
  const gridNode = [...parsedGraph.nodes.values()].find((n) => n.name === 'css-grid');
  if (!gridNode) {
    throw new Error(`${ctx}: node "css-grid" not found in parsed graph`);
  }
  if (gridNode.source?.fig?.layout?.stackMode !== 'GRID' && gridNode.layoutMode !== 'GRID') {
    throw new Error(
      `${ctx}: parsed stackMode expected "GRID", got "${gridNode.source?.fig?.layout?.stackMode}" (layoutMode="${gridNode.layoutMode}")`,
    );
  }
  const gridRaw = gridNode.source?.fig?.rawNodeFields ?? {};
  const parsedColKeys = assertTrackMap(
    gridRaw.gridColumns?.entries,
    gridRaw.gridColumnsSizing?.entries,
    EXPECTED_KITCHEN_SINK_GRID.cols,
    'gridColumns',
    `${ctx} (parsed)`,
  );
  const parsedRowKeys = assertTrackMap(
    gridRaw.gridRows?.entries,
    gridRaw.gridRowsSizing?.entries,
    EXPECTED_KITCHEN_SINK_GRID.rows,
    'gridRows',
    `${ctx} (parsed)`,
  );
  const cellNames = Object.keys(EXPECTED_KITCHEN_SINK_GRID.cells);
  const parsedChildren = parsedGraph.getChildren(gridNode.id);
  for (const name of cellNames) {
    const child = parsedChildren.find((c) => c.name === name);
    if (!child) throw new Error(`${ctx} (parsed): child "${name}" missing under css-grid`);
    const exp = EXPECTED_KITCHEN_SINK_GRID.cells[name];
    const rowAnchor = guidKey(child.source?.fig?.rawNodeFields?.gridRowAnchor);
    const colAnchor = guidKey(child.source?.fig?.rawNodeFields?.gridColumnAnchor);
    if (rowAnchor !== parsedRowKeys[exp.row - 1]) {
      throw new Error(`${ctx} (parsed) ${name}: gridRowAnchor "${rowAnchor}" != "${parsedRowKeys[exp.row - 1]}"`);
    }
    if (colAnchor !== parsedColKeys[exp.col - 1]) {
      throw new Error(`${ctx} (parsed) ${name}: gridColumnAnchor "${colAnchor}" != "${parsedColKeys[exp.col - 1]}"`);
    }
  }

  const canvasBytes = readZipEntries(figBuf).get('canvas.fig');
  if (!canvasBytes) {
    throw new Error(`${ctx}: missing canvas.fig inside archive`);
  }
  await kiwiCodec.initCodec();
  const decoded = await kiwiParse.decodeFigKiwiCanvas(new Uint8Array(canvasBytes));
  const ncByGuid = new Map();
  for (const nc of decoded.nodeChanges) {
    const key = guidKey(nc.guid);
    if (key) ncByGuid.set(key, nc);
  }
  const gridNc = ncByGuid.get(gridNode.id) ?? decoded.nodeChanges.find((nc) => nc.name === 'css-grid');
  if (!gridNc) throw new Error(`${ctx} (kiwi): NodeChange "css-grid" not found`);
  if (gridNc.stackMode !== 'GRID') {
    throw new Error(`${ctx} (kiwi): expected stackMode="GRID", got "${gridNc.stackMode}"`);
  }
  if (gridNc.gridColumnGap !== EXPECTED_KITCHEN_SINK_GRID.colGap) {
    throw new Error(
      `${ctx} (kiwi): expected gridColumnGap=${EXPECTED_KITCHEN_SINK_GRID.colGap}, got ${gridNc.gridColumnGap}`,
    );
  }
  if (gridNc.gridRowGap !== EXPECTED_KITCHEN_SINK_GRID.rowGap) {
    throw new Error(
      `${ctx} (kiwi): expected gridRowGap=${EXPECTED_KITCHEN_SINK_GRID.rowGap}, got ${gridNc.gridRowGap}`,
    );
  }
  for (const padField of ['stackVerticalPadding', 'stackHorizontalPadding', 'stackPaddingBottom', 'stackPaddingRight']) {
    if (gridNc[padField] !== EXPECTED_KITCHEN_SINK_GRID.padding) {
      throw new Error(
        `${ctx} (kiwi): expected ${padField}=${EXPECTED_KITCHEN_SINK_GRID.padding}, got ${gridNc[padField]}`,
      );
    }
  }
  const wireColKeys = assertTrackMap(
    gridNc.gridColumns?.entries,
    gridNc.gridColumnsSizing?.entries,
    EXPECTED_KITCHEN_SINK_GRID.cols,
    'gridColumns',
    `${ctx} (kiwi)`,
  );
  const wireRowKeys = assertTrackMap(
    gridNc.gridRows?.entries,
    gridNc.gridRowsSizing?.entries,
    EXPECTED_KITCHEN_SINK_GRID.rows,
    'gridRows',
    `${ctx} (kiwi)`,
  );
  for (const name of cellNames) {
    const parsedChild = parsedChildren.find((c) => c.name === name);
    const cellNc = ncByGuid.get(parsedChild.id);
    if (!cellNc) throw new Error(`${ctx} (kiwi): NodeChange "${name}" (${parsedChild.id}) not found`);
    const exp = EXPECTED_KITCHEN_SINK_GRID.cells[name];
    const rowAnchor = guidKey(cellNc.gridRowAnchor);
    const colAnchor = guidKey(cellNc.gridColumnAnchor);
    if (rowAnchor !== wireRowKeys[exp.row - 1]) {
      throw new Error(`${ctx} (kiwi) ${name}: gridRowAnchor "${rowAnchor}" != "${wireRowKeys[exp.row - 1]}"`);
    }
    if (colAnchor !== wireColKeys[exp.col - 1]) {
      throw new Error(`${ctx} (kiwi) ${name}: gridColumnAnchor "${colAnchor}" != "${wireColKeys[exp.col - 1]}"`);
    }
    if (cellNc.gridRowSpan !== exp.rowSpan || cellNc.gridColumnSpan !== exp.colSpan) {
      throw new Error(
        `${ctx} (kiwi) ${name}: span mismatch expected ${exp.rowSpan}x${exp.colSpan}, got ${cellNc.gridRowSpan}x${cellNc.gridColumnSpan}`,
      );
    }
  }
  console.log(
    `OK   grid=css-grid stackMode=GRID cols=${wireColKeys.length} rows=${wireRowKeys.length} gaps=${gridNc.gridColumnGap}/${gridNc.gridRowGap} cells=${cellNames.length}`,
  );
}

function verifyManifestStructure(manifest) {
  for (const [suiteName, spec] of Object.entries(MANDATORY_SUITES)) {
    const suite = manifest.suites[suiteName];
    if (!suite) {
      throw new Error(`Mandatory suite "${suiteName}" is missing from manifest`);
    }
    if (suite.blocking !== true) {
      throw new Error(`Mandatory suite "${suiteName}" must have blocking = true`);
    }
    if (suite.file !== spec.file) {
      throw new Error(`Mandatory suite "${suiteName}" file mismatch: expected "${spec.file}", got "${suite.file}"`);
    }
    if (typeof suite.sha256 !== 'string' || !SHA256_HEX_RE.test(suite.sha256)) {
      throw new Error(`Mandatory suite "${suiteName}" has invalid sha256: "${suite.sha256}"`);
    }
    if (typeof suite.provenance !== 'string' || suite.provenance.length === 0 || suite.provenance === 'absent_unverified') {
      throw new Error(`Mandatory suite "${suiteName}" has invalid provenance: "${suite.provenance}"`);
    }
  }

  const akortSuite = manifest.suites.akort_suite;
  if (akortSuite) {
    if (akortSuite.blocking === true && akortSuite.provenance !== 'authentic_akort_suite') {
      throw new Error(
        `Blocking suite "akort_suite" must have provenance "authentic_akort_suite", got "${akortSuite.provenance}"`,
      );
    }
    if (akortSuite.blocking === false && akortSuite.provenance !== 'absent_unverified') {
      throw new Error(
        `Non-blocking suite "akort_suite" must have provenance "absent_unverified", got "${akortSuite.provenance}"`,
      );
    }
  }

  for (const [suiteName, suite] of Object.entries(manifest.suites)) {
    if (!suite.blocking) continue;
    requireNonEmptyString(suite, 'file', `Blocking suite "${suiteName}"`);
    if (typeof suite.sha256 !== 'string' || !SHA256_HEX_RE.test(suite.sha256)) {
      throw new Error(`Blocking suite "${suiteName}" has invalid sha256: "${suite.sha256}"`);
    }
    if (typeof suite.provenance !== 'string' || suite.provenance.length === 0 || suite.provenance === 'absent_unverified') {
      throw new Error(`Blocking suite "${suiteName}" has invalid provenance: "${suite.provenance}"`);
    }
  }

  const seenTargets = new Set();
  const targetsBySuite = new Map();
  for (const target of manifest.targets) {
    requireNonEmptyString(target, 'suite', `Target "${target.name}"`);
    requireNonEmptyString(target, 'name', `Target in suite "${target.suite}"`);
    const key = `${target.suite}/${target.name}`;
    if (seenTargets.has(key)) {
      throw new Error(`Duplicate target entry: ${key}`);
    }
    seenTargets.add(key);

    const suite = manifest.suites[target.suite];
    if (!suite) {
      throw new Error(`Target "${key}" references unknown suite "${target.suite}"`);
    }
    if (target.file !== suite.file) {
      throw new Error(`Target "${key}" file mismatch vs suite "${target.suite}": "${target.file}" !== "${suite.file}"`);
    }
    if (target.sha256 !== suite.sha256) {
      throw new Error(`Target "${key}" sha256 mismatch vs suite "${target.suite}": "${target.sha256}" !== "${suite.sha256}"`);
    }
    if (target.provenance !== suite.provenance) {
      throw new Error(
        `Target "${key}" provenance mismatch vs suite "${target.suite}": "${target.provenance}" !== "${suite.provenance}"`,
      );
    }
    if (target.blocking !== suite.blocking) {
      throw new Error(
        `Target "${key}" blocking mismatch vs suite "${target.suite}": ${target.blocking} !== ${suite.blocking}`,
      );
    }
    requireNonEmptyString(target, 'node_id', `Target "${key}"`);
    if (!Number.isInteger(target.width) || target.width <= 0 || !Number.isInteger(target.height) || target.height <= 0) {
      throw new Error(`Target "${key}" has invalid dimensions: ${target.width}x${target.height}`);
    }

    if (!targetsBySuite.has(target.suite)) targetsBySuite.set(target.suite, new Map());
    targetsBySuite.get(target.suite).set(target.name, target);
  }

  for (const [suiteName, suite] of Object.entries(manifest.suites)) {
    if (!suite.blocking) continue;
    const suiteTargets = targetsBySuite.get(suiteName);
    const blockingCount = suiteTargets ? [...suiteTargets.values()].filter((t) => t.blocking === true).length : 0;
    if (blockingCount === 0) {
      throw new Error(`Blocking suite "${suiteName}" must have at least 1 blocking target in manifest`);
    }
  }

  for (const [suiteName, spec] of Object.entries(MANDATORY_SUITES)) {
    const suiteTargets = targetsBySuite.get(suiteName) ?? new Map();
    for (const expectedName of spec.targets) {
      const target = suiteTargets.get(expectedName);
      if (!target) {
        throw new Error(`Mandatory suite "${suiteName}" is missing expected target "${expectedName}"`);
      }
      if (target.blocking !== true) {
        throw new Error(`Mandatory target "${suiteName}/${expectedName}" must have blocking = true`);
      }
    }
  }

  const morTargets = targetsBySuite.get('mode_override_ref');
  const morSuite = manifest.suites.mode_override_ref;
  for (const name of MANDATORY_SUITES.mode_override_ref.targets) {
    const t = morTargets.get(name);
    const ctx = `Target "mode_override_ref/${name}"`;
    requireNonEmptyString(t, 'input_file', ctx);
    requireNonEmptyString(t, 'input_node_id', ctx);
    if (t.input_file !== morSuite.file) {
      throw new Error(`${ctx} input_file mismatch: expected "${morSuite.file}", got "${t.input_file}"`);
    }
    if (name === 'theme-dark' || name === 'theme-light') {
      requireNonEmptyString(t, 'mode_collection', ctx);
      requireNonEmptyString(t, 'mode', ctx);
      const expectedMode = name === 'theme-dark' ? 'dark' : 'light';
      if (t.mode !== expectedMode) {
        throw new Error(`${ctx} mode mismatch: expected "${expectedMode}", got "${t.mode}"`);
      }
    } else if (name === 'instance-override') {
      requireNonEmptyString(t, 'override_target', ctx);
      requireNonEmptyString(t, 'override_fill', ctx);
      requireNonEmptyString(t, 'override_text', ctx);
    }
  }
}

function exportAndVerifyPng(bin, figPath, nodeId, expectedW, expectedH, outPng, timeoutMs, label) {
  const startMs = Date.now();
  const exportRes = runCommand(
    bin,
    ['export', figPath, '--node', nodeId, '-f', 'png', '-o', outPng, '--font-policy', 'strict'],
    {
      timeoutMs,
      env: {
        ...process.env,
        OPENPENCIL_FONT_DIRS: FONT_DIR,
      },
    },
  );
  const elapsedMs = Date.now() - startMs;
  if (exportRes.status !== 0) {
    const sigPart = exportRes.signal ? ` signal=${exportRes.signal}` : '';
    throw new Error(
      `Export failed for ${label} (${nodeId}) exit=${exportRes.status}${sigPart}\nstdout: ${exportRes.stdout}\nstderr: ${exportRes.stderr}`,
    );
  }
  if (!fs.existsSync(outPng)) {
    throw new Error(`Export did not create PNG for ${label}: ${outPng}`);
  }
  const pngBuf = fs.readFileSync(outPng);
  if (pngBuf.length === 0) {
    throw new Error(`Exported PNG is empty for ${label}`);
  }
  const { width, height } = parsePngIhdr(pngBuf);
  if (width !== expectedW || height !== expectedH) {
    throw new Error(
      `PNG dimension mismatch for ${label}: expected ${expectedW}x${expectedH}, got ${width}x${height}`,
    );
  }
  return { bytes: pngBuf.length, width, height, elapsedMs, pngBuf };
}

function paethPredictor(a, b, c) {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  if (pa <= pb && pa <= pc) return a;
  return pb <= pc ? b : c;
}

function decodePngRgba(buf) {
  if (buf.length < 33 || !buf.subarray(0, 8).equals(PNG_MAGIC)) {
    throw new Error('Invalid PNG data');
  }
  let pos = 8;
  let width = 0;
  let height = 0;
  let bitDepth = 0;
  let colorType = 0;
  const idatParts = [];
  while (pos + 8 <= buf.length) {
    const len = buf.readUInt32BE(pos);
    const type = buf.toString('ascii', pos + 4, pos + 8);
    const data = buf.subarray(pos + 8, pos + 8 + len);
    pos += 12 + len;
    if (type === 'IHDR') {
      width = data.readUInt32BE(0);
      height = data.readUInt32BE(4);
      bitDepth = data[8];
      colorType = data[9];
      if (bitDepth !== 8 || (colorType !== 2 && colorType !== 6) || data[12] !== 0) {
        throw new Error(`Unsupported PNG format (bitDepth=${bitDepth}, colorType=${colorType}, interlace=${data[12]})`);
      }
    } else if (type === 'IDAT') {
      idatParts.push(data);
    } else if (type === 'IEND') {
      break;
    }
  }
  const bpp = colorType === 6 ? 4 : 3;
  const stride = width * bpp;
  const raw = zlib.inflateSync(Buffer.concat(idatParts));
  if (raw.length < height * (1 + stride)) {
    throw new Error(`Truncated PNG IDAT payload (${raw.length} < ${height * (1 + stride)})`);
  }
  const unfilt = Buffer.alloc(height * stride);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (1 + stride)];
    const srcRow = y * (1 + stride) + 1;
    const dstRow = y * stride;
    for (let x = 0; x < stride; x++) {
      const a = x >= bpp ? unfilt[dstRow + x - bpp] : 0;
      const b = y > 0 ? unfilt[dstRow - stride + x] : 0;
      const c = y > 0 && x >= bpp ? unfilt[dstRow - stride + x - bpp] : 0;
      const v = raw[srcRow + x];
      if (filter === 0) unfilt[dstRow + x] = v;
      else if (filter === 1) unfilt[dstRow + x] = (v + a) & 0xff;
      else if (filter === 2) unfilt[dstRow + x] = (v + b) & 0xff;
      else if (filter === 3) unfilt[dstRow + x] = (v + ((a + b) >> 1)) & 0xff;
      else if (filter === 4) unfilt[dstRow + x] = (v + paethPredictor(a, b, c)) & 0xff;
      else throw new Error(`Unsupported PNG filter type ${filter}`);
    }
  }
  if (colorType === 6) return { width, height, rgba: unfilt };
  const rgba = Buffer.alloc(width * height * 4);
  for (let i = 0, j = 0; i < width * height * 3; i += 3, j += 4) {
    rgba[j] = unfilt[i];
    rgba[j + 1] = unfilt[i + 1];
    rgba[j + 2] = unfilt[i + 2];
    rgba[j + 3] = 255;
  }
  return { width, height, rgba };
}

function assertPngPixelsEqual(actualBuf, expectedBuf, label) {
  if (actualBuf.equals(expectedBuf)) return { mode: 'bytes==', diffPixels: 0 };
  const a = decodePngRgba(actualBuf);
  const b = decodePngRgba(expectedBuf);
  if (a.width !== b.width || a.height !== b.height) {
    throw new Error(`${label} dimension mismatch: got ${a.width}x${a.height}, expected ${b.width}x${b.height}`);
  }
  let diffPixels = 0;
  let maxDelta = 0;
  for (let i = 0; i < a.rgba.length; i += 4) {
    let pixelDiff = false;
    for (let c = 0; c < 4; c++) {
      const d = Math.abs(a.rgba[i + c] - b.rgba[i + c]);
      if (d > 0) {
        pixelDiff = true;
        if (d > maxDelta) maxDelta = d;
      }
    }
    if (pixelDiff) diffPixels++;
  }
  if (diffPixels > 0) {
    throw new Error(`${label} pixel mismatch: ${diffPixels} differing pixels (maxDelta=${maxDelta})`);
  }
  return { mode: 'rgba==', diffPixels: 0 };
}

function rgbToHex(color) {
  const ch = (v) => Math.round(Math.max(0, Math.min(1, v)) * 255).toString(16).padStart(2, '0');
  return `#${ch(color.r)}${ch(color.g)}${ch(color.b)}`.toUpperCase();
}

function findNodeById(graph, nodeId) {
  return typeof graph.getNodeById === 'function' ? graph.getNodeById(nodeId) : graph.getNode(nodeId);
}

function applyBoundVariablesForSubtree(graph, rootId) {
  const stack = [rootId];
  let resolvedCount = 0;
  while (stack.length > 0) {
    const id = stack.pop();
    const node = findNodeById(graph, id);
    if (!node) continue;
    const bindings = node.boundVariables ?? {};
    const patch = {};
    let fillsCopy = null;
    let strokesCopy = null;
    for (const [field, variableId] of Object.entries(bindings)) {
      if (!variableId) continue;
      const fillMatch = /^fills\/(\d+)\/color$/.exec(field);
      if (fillMatch) {
        const idx = Number.parseInt(fillMatch[1], 10);
        const color = graph.resolveColorVariableForNode(node.id, variableId);
        if (color && node.fills?.[idx]) {
          fillsCopy = fillsCopy ?? node.fills.map((f) => ({ ...f }));
          fillsCopy[idx].color = color;
          resolvedCount++;
        }
        continue;
      }
      const strokeMatch = /^strokes\/(\d+)\/color$/.exec(field);
      if (strokeMatch) {
        const idx = Number.parseInt(strokeMatch[1], 10);
        const color = graph.resolveColorVariableForNode(node.id, variableId);
        if (color && node.strokes?.[idx]) {
          strokesCopy = strokesCopy ?? node.strokes.map((s) => ({ ...s }));
          strokesCopy[idx].color = color;
          resolvedCount++;
        }
        continue;
      }
      if (field === 'cornerRadius') {
        const num = graph.resolveNumberVariableForNode(node.id, variableId);
        if (typeof num === 'number') {
          patch.cornerRadius = num;
          resolvedCount++;
        }
      }
    }
    if (fillsCopy) patch.fills = fillsCopy;
    if (strokesCopy) patch.strokes = strokesCopy;
    if (Object.keys(patch).length > 0) {
      graph.updateNode(node.id, patch);
    }
    for (const child of graph.getChildren(node.id)) {
      stack.push(child.id);
    }
  }
  if (resolvedCount === 0) {
    throw new Error(`No variable bindings resolved under node "${rootId}"`);
  }
  return resolvedCount;
}

async function verifyFixtures() {
  const verifyStartMs = Date.now();
  if (!fs.existsSync(MANIFEST_PATH)) {
    throw new Error(`Manifest missing: ${MANIFEST_PATH}`);
  }
  const manifest = parseManifestToml(fs.readFileSync(MANIFEST_PATH, 'utf8'));
  verifyManifestStructure(manifest);

  const blockingTargets = manifest.targets.filter((t) => t.blocking);
  if (blockingTargets.length === 0) {
    throw new Error('Manifest has zero blocking targets');
  }
  for (const [suiteName, suite] of Object.entries(manifest.suites)) {
    if (!suite.blocking) continue;
    const suiteBlockingCount = blockingTargets.filter((t) => t.suite === suiteName).length;
    if (suiteBlockingCount === 0) {
      throw new Error(`Blocking suite "${suiteName}" has zero verified blocking targets`);
    }
  }
  const morInputTargets = blockingTargets.filter((t) => t.suite === 'mode_override_ref');

  const baseSecs = Number.isInteger(manifest.timeout_base_secs) ? manifest.timeout_base_secs : TIMEOUT_BASE_SECS;
  const perTargetSecs = Number.isInteger(manifest.timeout_per_target_secs)
    ? manifest.timeout_per_target_secs
    : TIMEOUT_PER_TARGET_SECS;
  const totalBudgetMs = (baseSecs + perTargetSecs * (blockingTargets.length + morInputTargets.length)) * 1000;
  const deadlineMs = verifyStartMs + totalBudgetMs;
  const assertRemainingMs = (stageLabel) => {
    const remainingMs = deadlineMs - Date.now();
    if (remainingMs <= 0) {
      throw new Error(`Exceeded total verification timeout budget (${totalBudgetMs / 1000}s) before ${stageLabel}`);
    }
    return remainingMs;
  };

  const { bin, real } = resolveOpenPencilBin();
  const verTimeoutMs = Math.min(assertRemainingMs('openpencil --version'), 15_000);
  const verRes = runCommand(bin, ['--version'], { timeoutMs: verTimeoutMs });
  const actualVersion = (verRes.stdout || '').trim();
  if (verRes.status !== 0 || actualVersion !== REQUIRED_OPENPENCIL_VERSION) {
    const sigPart = verRes.signal ? ` signal=${verRes.signal}` : '';
    throw new Error(
      `openpencil version mismatch: expected ${REQUIRED_OPENPENCIL_VERSION}, got "${actualVersion}" (exit ${verRes.status}${sigPart})`,
    );
  }
  if (manifest.openpencil_version !== REQUIRED_OPENPENCIL_VERSION) {
    throw new Error(
      `Manifest openpencil_version mismatch: expected ${REQUIRED_OPENPENCIL_VERSION}, got "${manifest.openpencil_version}"`,
    );
  }

  assertRemainingMs('loading openpencil modules');
  const { figIo, kiwiCodec, kiwiParse } = await loadOpenPencilModules(real);
  assertRemainingMs('reading fixture suites');
  const suiteBytesByName = new Map();
  const parsedGraphs = new Map();

  const akortSuiteSrc = resolveAkortSuiteSourcePath();
  const akortSuite = manifest.suites.akort_suite;
  const localAkortPath = path.join(REPO_ROOT, akortSuite?.file ?? 'tests/fixtures/akort_suite.fig');
  if (akortSuiteSrc || fs.existsSync(localAkortPath)) {
    if (!akortSuite || akortSuite.blocking !== true || akortSuite.provenance !== 'authentic_akort_suite') {
      throw new Error(
        `Stale manifest: authentic akort_suite.fig found at ${akortSuiteSrc ?? localAkortPath}, so suites.akort_suite must have blocking = true and provenance = "authentic_akort_suite" (re-run --generate)`,
      );
    }
  }

  for (const [suiteName, suite] of Object.entries(manifest.suites)) {
    if (!suite.blocking) {
      console.log(`SKIP suite=${suiteName} provenance=${suite.provenance} blocking=false`);
      continue;
    }
    assertRemainingMs(`reading suite ${suiteName}`);
    const suitePath = path.join(REPO_ROOT, suite.file);
    if (!fs.existsSync(suitePath)) {
      throw new Error(`Blocking suite "${suiteName}" missing file: ${suite.file}`);
    }
    const suiteBuf = fs.readFileSync(suitePath);
    const actualSha = sha256Hex(suiteBuf);
    if (actualSha !== suite.sha256) {
      throw new Error(
        `SHA-256 mismatch for suite "${suiteName}" (${suite.file}): expected ${suite.sha256}, got ${actualSha}`,
      );
    }
    if (suiteName === 'akort_suite' && akortSuiteSrc) {
      const srcSha = sha256Hex(fs.readFileSync(akortSuiteSrc));
      if (srcSha !== suite.sha256) {
        throw new Error(
          `SHA-256 mismatch between akort_suite source (${akortSuiteSrc}: ${srcSha}) and manifest (${suite.sha256}); re-run --generate`,
        );
      }
    }
    suiteBytesByName.set(suiteName, suiteBuf);
    assertRemainingMs(`parsing suite ${suiteName}`);
    const parsedGraph = await figIo.parseFigFile(new Uint8Array(suiteBuf));
    parsedGraphs.set(suiteName, parsedGraph);
    console.log(`OK   suite=${suiteName} file=${suite.file} sha256=${actualSha}`);
    if (suiteName === 'kitchen_sink') {
      assertRemainingMs('verifying kitchen_sink images');
      verifyKitchenSinkImages(suiteBuf, suite.file);
      assertRemainingMs('verifying kitchen_sink grid');
      await verifyKitchenSinkGrid(suiteBuf, parsedGraph, suite.file, kiwiCodec, kiwiParse);
    }
  }

  if (akortSuite?.blocking === true) {
    assertRemainingMs('validating akort_suite targets');
    const discovered = extractAkortSuiteTargets(parsedGraphs.get('akort_suite'));
    const manifestAkort = manifest.targets.filter((t) => t.suite === 'akort_suite');
    const manifestById = new Map(manifestAkort.map((t) => [t.node_id, t]));
    if (manifestAkort.length !== discovered.length) {
      throw new Error(
        `akort_suite target count mismatch: manifest has ${manifestAkort.length}, parsed .fig has ${discovered.length} eligible frames (re-run --generate)`,
      );
    }
    for (const d of discovered) {
      const m = manifestById.get(d.nodeId);
      if (!m) {
        throw new Error(
          `akort_suite manifest is missing eligible frame "${d.name}" (node_id="${d.nodeId}") from parsed .fig`,
        );
      }
      const expectedNodeName = d.nodeName !== undefined ? d.nodeName : d.name;
      const actualNodeName = m.node_name !== undefined ? m.node_name : m.name;
      if (
        m.name !== d.name ||
        actualNodeName !== expectedNodeName ||
        m.width !== d.width ||
        m.height !== d.height
      ) {
        throw new Error(
          `akort_suite manifest mismatch for node_id="${d.nodeId}": expected name="${d.name}" node_name="${expectedNodeName}" ${d.width}x${d.height}, got name="${m.name}" node_name="${actualNodeName}" ${m.width}x${m.height}`,
        );
      }
    }
  }

  assertRemainingMs('validating blocking target nodes');
  for (const target of blockingTargets) {
    const graph = parsedGraphs.get(target.suite);
    if (!graph) {
      throw new Error(`Parsed graph missing for blocking suite "${target.suite}"`);
    }
    const node = findNodeById(graph, target.node_id);
    if (!node) {
      throw new Error(`Target "${target.suite}/${target.name}" node_id "${target.node_id}" not found in ${target.file}`);
    }
    const expectedNodeName =
      target.suite === 'akort_suite'
        ? target.node_name !== undefined
          ? target.node_name
          : target.name
        : target.name;
    const actualNodeName = node.name ?? '';
    if (actualNodeName !== expectedNodeName) {
      throw new Error(
        `Target "${target.suite}/${target.name}" node name mismatch for ${target.node_id}: expected "${expectedNodeName}", got "${actualNodeName}"`,
      );
    }
    const nodeW = Math.round(node.width);
    const nodeH = Math.round(node.height);
    if (nodeW !== target.width || nodeH !== target.height) {
      throw new Error(
        `Target "${target.suite}/${target.name}" node dimensions mismatch for ${target.node_id}: expected ${target.width}x${target.height}, got ${nodeW}x${nodeH}`,
      );
    }
    console.log(`OK   node=${target.suite}/${target.name} id=${target.node_id} name="${node.name}" ${nodeW}x${nodeH}`);
  }

  console.log(
    `Verifying ${blockingTargets.length} blocking targets + ${morInputTargets.length} applied mode/override inputs (openpencil ${actualVersion}, font-policy=${manifest.font_policy}, budget=${totalBudgetMs / 1000}s)`,
  );

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'akort-oracle-verify-'));
  const refPngByTarget = new Map();
  try {
    for (let i = 0; i < blockingTargets.length; i++) {
      const target = blockingTargets[i];
      assertRemainingMs(target.name);
      const figPath = path.join(REPO_ROOT, target.file);
      if (!fs.existsSync(figPath)) {
        throw new Error(`Blocking target "${target.name}" missing file: ${target.file}`);
      }
      const fileSha = sha256Hex(fs.readFileSync(figPath));
      if (fileSha !== target.sha256) {
        throw new Error(
          `SHA-256 mismatch for target "${target.name}" (${target.file}): expected ${target.sha256}, got ${fileSha}`,
        );
      }

      const safeName = `${i}_${target.suite}__${target.name}`.replace(/[^A-Za-z0-9._-]/g, '_');
      const outPng = path.join(tmpDir, `${safeName}.png`);
      const exportRemainingMs = assertRemainingMs(`exporting target ${target.suite}/${target.name}`);
      const sliceTimeoutMs = Math.min(exportRemainingMs, Math.max(10_000, perTargetSecs * 1000));
      const res = exportAndVerifyPng(
        bin,
        figPath,
        target.node_id,
        target.width,
        target.height,
        outPng,
        sliceTimeoutMs,
        `target "${target.suite}/${target.name}"`,
      );
      refPngByTarget.set(`${target.suite}/${target.name}`, res.pngBuf);
      console.log(
        `PASS target=${target.suite}/${target.name} node=${target.node_id} ${res.width}x${res.height} ${res.bytes}B ${res.elapsedMs}ms`,
      );
    }

    const morBytes = suiteBytesByName.get('mode_override_ref');
    for (const target of morInputTargets) {
      assertRemainingMs(`applied input ${target.name}`);
      const inputGraph = await figIo.parseFigFile(new Uint8Array(morBytes));
      const inputNode = findNodeById(inputGraph, target.input_node_id);
      if (!inputNode) {
        throw new Error(
          `Input node "${target.input_node_id}" for "${target.suite}/${target.name}" not found in ${target.input_file}`,
        );
      }
      const inputW = Math.round(inputNode.width);
      const inputH = Math.round(inputNode.height);
      if (inputW !== target.width || inputH !== target.height) {
        throw new Error(
          `Input node "${target.input_node_id}" dimension mismatch for "${target.suite}/${target.name}": expected ${target.width}x${target.height}, got ${inputW}x${inputH}`,
        );
      }

      let appliedDesc;
      if (target.name === 'theme-dark' || target.name === 'theme-light') {
        if (inputNode.name !== 'theme-input') {
          throw new Error(
            `Expected input node "${target.input_node_id}" for "${target.name}" to be named "theme-input", got "${inputNode.name}"`,
          );
        }
        const col = [...inputGraph.variableCollections.values()].find((c) => c.name === target.mode_collection);
        if (!col) {
          throw new Error(`Variable collection "${target.mode_collection}" not found in ${target.input_file}`);
        }
        if (inputNode.variableModes?.[col.id]) {
          throw new Error(
            `Input node "${target.input_node_id}" ("${inputNode.name}") must not pin collection "${target.mode_collection}" (found mode "${inputNode.variableModes[col.id]}")`,
          );
        }
        const modeObj = col.modes.find((m) => m.name === target.mode);
        if (!modeObj) {
          throw new Error(`Mode "${target.mode}" not found in collection "${target.mode_collection}"`);
        }
        inputGraph.updateNode(target.input_node_id, {
          variableModes: { ...(inputNode.variableModes ?? {}), [col.id]: modeObj.modeId },
        });
        const resolvedBindings = applyBoundVariablesForSubtree(inputGraph, target.input_node_id);
        appliedDesc = `${target.mode_collection}=${target.mode}(${resolvedBindings}b)`;
      } else if (target.name === 'instance-override') {
        if (inputNode.name !== 'instance-override-input') {
          throw new Error(
            `Expected input node "${target.input_node_id}" for "instance-override" to be named "instance-override-input", got "${inputNode.name}"`,
          );
        }
        const inst = inputGraph
          .getChildren(inputNode.id)
          .find((c) => c.type === 'INSTANCE' && c.name === target.override_target);
        if (!inst) {
          throw new Error(
            `Instance "${target.override_target}" not found under "${target.input_node_id}" in ${target.input_file}`,
          );
        }
        const fillHex = inst.fills?.[0]?.color ? rgbToHex(inst.fills[0].color) : '';
        const textChild = inputGraph.getChildren(inst.id).find((c) => c.type === 'TEXT');
        if (fillHex === target.override_fill.toUpperCase()) {
          throw new Error(
            `Input instance "${target.override_target}" already has overridden fill ${fillHex}`,
          );
        }
        if (!textChild || textChild.text !== 'Default Label') {
          throw new Error(
            `Input instance "${target.override_target}" expected default text "Default Label", got "${textChild?.text}"`,
          );
        }
        inputGraph.updateNode(inst.id, { fills: [solid(target.override_fill)] });
        overrideInstanceText(inputGraph, inst, target.override_text);
        appliedDesc = `${target.override_target}(${target.override_fill},${target.override_text})`;
      } else {
        throw new Error(`Unhandled mode_override_ref target: "${target.name}"`);
      }

      const appliedFig = path.join(tmpDir, `${target.suite}__applied__${target.name}.fig`);
      assertRemainingMs(`exporting applied input fig ${target.name}`);
      const appliedBytes = Buffer.from(
        await figIo.exportFigFile(inputGraph, { documentName: `applied_${target.name}` }),
      );
      fs.writeFileSync(appliedFig, appliedBytes);

      const appliedPng = path.join(tmpDir, `${target.suite}__applied__${target.name}.png`);
      const exportRemainingMs = assertRemainingMs(`exporting applied input PNG ${target.name}`);
      const sliceTimeoutMs = Math.min(exportRemainingMs, Math.max(10_000, perTargetSecs * 1000));
      const res = exportAndVerifyPng(
        bin,
        appliedFig,
        target.input_node_id,
        target.width,
        target.height,
        appliedPng,
        sliceTimeoutMs,
        `applied input "${target.suite}/${target.name}"`,
      );
      const refPng = refPngByTarget.get(`${target.suite}/${target.name}`);
      if (!refPng) {
        throw new Error(`Missing reference PNG for "${target.suite}/${target.name}"`);
      }
      const cmp = assertPngPixelsEqual(
        res.pngBuf,
        refPng,
        `Applied input render "${target.suite}/${target.name}" (${appliedDesc})`,
      );
      console.log(
        `PASS applied=${target.suite}/${target.name} input=${target.input_node_id} ${appliedDesc} ${res.width}x${res.height} ${res.bytes}B ${cmp.mode} ref ${res.elapsedMs}ms`,
      );
    }
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }

  assertRemainingMs('completing verification');
  console.log(
    `ALL PASS: ${blockingTargets.length}/${blockingTargets.length} blocking targets and ${morInputTargets.length}/${morInputTargets.length} applied mode/override inputs verified.`,
  );
}

async function main() {
  const args = process.argv.slice(2);
  if (args.includes('--verify')) {
    await verifyFixtures();
  } else if (args.length === 0 || args.includes('--generate')) {
    await generateFixtures();
  } else {
    throw new Error(`Unknown arguments: ${args.join(' ')}. Use --generate (default) or --verify.`);
  }
}

main().catch((err) => {
  console.error(`ERROR: ${err.message}`);
  process.exit(1);
});
