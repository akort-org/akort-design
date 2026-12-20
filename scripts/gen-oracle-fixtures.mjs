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
const REQUIRED_OPENPENCIL_VERSION = '0.18.0';
const TIMEOUT_BASE_SECS = 30;
const TIMEOUT_PER_TARGET_SECS = 15;
const PNG_MAGIC = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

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
  return { sceneGraph, sharedStyles, figIo };
}

function sha256Hex(buf) {
  return createHash('sha256').update(buf).digest('hex');
}

function sha1Hex(buf) {
  return createHash('sha1').update(buf).digest('hex');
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
  const imgHash = sha1Hex(pngBytes);
  graph.images.set(imgHash, pngBytes);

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
    const gx = 20 + idx * 122;
    graph.createNode('ROUNDED_RECTANGLE', blends.id, {
      name: `grad-${label.toLowerCase()}`,
      x: gx,
      y: 236,
      width: 108,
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
    addLabel(graph, blends.id, `grad-lbl-${label.toLowerCase()}`, label, gx, 326, 108, {
      fontSize: 11,
      fontFamily: 'JetBrains Mono',
    });
  });

  // Embedded PNG image fill
  graph.createNode('ROUNDED_RECTANGLE', blends.id, {
    name: 'image-fill',
    x: 508,
    y: 236,
    width: 112,
    height: 84,
    cornerRadius: 10,
    fills: [
      {
        type: 'IMAGE',
        imageHash: imgHash,
        imageScaleMode: 'FILL',
        color: { r: 0, g: 0, b: 0, a: 1 },
        opacity: 1,
        visible: true,
      },
    ],
    strokes: [stroke('#0F172A', 1, 'INSIDE')],
  });
  addLabel(graph, blends.id, 'image-lbl', 'Image 16x16', 508, 326, 112, {
    fontSize: 11,
    fontFamily: 'JetBrains Mono',
  });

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

  // CSS Grid container
  const grid = graph.createNode('FRAME', layoutBoard.id, {
    name: 'css-grid',
    x: 20,
    y: 312,
    width: 600,
    height: 144,
    layoutMode: 'GRID',
    gridTemplateColumns: [
      { sizing: 'FIXED', value: 120 },
      { sizing: 'FR', value: 1 },
      { sizing: 'FR', value: 2 },
    ],
    gridTemplateRows: [
      { sizing: 'FIXED', value: 52 },
      { sizing: 'FR', value: 1 },
    ],
    gridColumnGap: 10,
    gridRowGap: 10,
    paddingTop: 10,
    paddingRight: 10,
    paddingBottom: 10,
    paddingLeft: 10,
    cornerRadius: 10,
    fills: [solid('#ECFDF5')],
    strokes: [stroke('#6EE7B7', 1, 'INSIDE')],
  });
  const gridCells = [
    { name: 'cell-a', row: 1, col: 1, rowSpan: 2, colSpan: 1, color: '#059669' },
    { name: 'cell-b', row: 1, col: 2, rowSpan: 1, colSpan: 2, color: '#0284C7' },
    { name: 'cell-c', row: 2, col: 2, rowSpan: 1, colSpan: 1, color: '#7C3AED' },
    { name: 'cell-d', row: 2, col: 3, rowSpan: 1, colSpan: 1, color: '#DB2777' },
  ];
  for (const cell of gridCells) {
    graph.createNode('ROUNDED_RECTANGLE', grid.id, {
      name: cell.name,
      width: 120,
      height: 52,
      cornerRadius: 6,
      fills: [solid(cell.color)],
      gridPosition: {
        row: cell.row,
        column: cell.col,
        rowSpan: cell.rowSpan,
        columnSpan: cell.colSpan,
      },
    });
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
  if (inst) {
    const instLabel = graph.getChildren(inst.id).find((c) => c.type === 'TEXT');
    if (instLabel) {
      graph.updateNode(instLabel.id, { text: 'Overridden!' });
    }
  }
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

  const targets = [];

  // Reference 1: theme-dark resolved state (480x320)
  const dark = addArtboard(graph, page.id, 'theme-dark', 0, 0, 480, 320, '#0F172A');
  addLabel(graph, dark.id, 'heading', 'Theme Reference: Dark', 28, 28, 420, {
    fontSize: 20,
    fontWeight: 600,
    color: '#F8FAFC',
  });
  addLabel(graph, dark.id, 'sub', 'bg=#0F172A  fg=#F8FAFC  accent=#38BDF8', 28, 62, 420, {
    fontFamily: 'JetBrains Mono',
    fontSize: 12,
    color: '#94A3B8',
  });
  graph.createNode('ROUNDED_RECTANGLE', dark.id, {
    name: 'accent-panel',
    x: 28,
    y: 100,
    width: 424,
    height: 120,
    cornerRadius: 6,
    fills: [solid('#38BDF8')],
  });
  const darkBtn = graph.createNode('ROUNDED_RECTANGLE', dark.id, {
    name: 'action-pill',
    x: 28,
    y: 244,
    width: 180,
    height: 44,
    cornerRadius: 8,
    fills: [solid('#1E293B')],
    strokes: [stroke('#38BDF8', 1.5, 'INSIDE')],
  });
  addLabel(graph, dark.id, 'action-lbl', 'Dark Mode Active', 54, 258, 140, {
    fontSize: 13,
    fontWeight: 500,
    color: '#F8FAFC',
  });
  void darkBtn;
  targets.push({ name: 'theme-dark', nodeId: dark.id, width: 480, height: 320 });

  // Reference 2: theme-light resolved state (480x320)
  const light = addArtboard(graph, page.id, 'theme-light', 540, 0, 480, 320, '#FFFFFF');
  addLabel(graph, light.id, 'heading', 'Theme Reference: Light', 28, 28, 420, {
    fontSize: 20,
    fontWeight: 600,
    color: '#0F172A',
  });
  addLabel(graph, light.id, 'sub', 'bg=#FFFFFF  fg=#0F172A  accent=#4F46E5', 28, 62, 420, {
    fontFamily: 'JetBrains Mono',
    fontSize: 12,
    color: '#475569',
  });
  graph.createNode('ROUNDED_RECTANGLE', light.id, {
    name: 'accent-panel',
    x: 28,
    y: 100,
    width: 424,
    height: 120,
    cornerRadius: 12,
    fills: [solid('#4F46E5')],
  });
  graph.createNode('ROUNDED_RECTANGLE', light.id, {
    name: 'action-pill',
    x: 28,
    y: 244,
    width: 180,
    height: 44,
    cornerRadius: 8,
    fills: [solid('#EEF2FF')],
    strokes: [stroke('#4F46E5', 1.5, 'INSIDE')],
  });
  addLabel(graph, light.id, 'action-lbl', 'Light Mode Active', 52, 258, 140, {
    fontSize: 13,
    fontWeight: 500,
    color: '#0F172A',
  });
  targets.push({ name: 'theme-light', nodeId: light.id, width: 480, height: 320 });

  // Reference 3: instance-override resolved state (480x320)
  const overrideBoard = addArtboard(graph, page.id, 'instance-override', 1080, 0, 480, 320, '#F8FAFC');
  addLabel(graph, overrideBoard.id, 'heading', 'Instance Override Reference', 28, 28, 420, {
    fontSize: 20,
    fontWeight: 600,
    color: '#0F172A',
  });
  const baseComp = graph.createNode('COMPONENT', overrideBoard.id, {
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

  const overriddenInst = graph.createInstance(baseComp.id, overrideBoard.id, {
    name: 'RefButton-Override',
    x: 256,
    y: 96,
    fills: [solid('#059669')],
  });
  if (overriddenInst) {
    const labelNode = graph.getChildren(overriddenInst.id).find((c) => c.type === 'TEXT');
    if (labelNode) {
      graph.updateNode(labelNode.id, { text: 'Overridden Copy' });
    }
  }
  addLabel(graph, overrideBoard.id, 'note', 'Left: main component  |  Right: fill+text override', 28, 192, 424, {
    fontFamily: 'JetBrains Mono',
    fontSize: 11,
    color: '#475569',
  });
  targets.push({ name: 'instance-override', nodeId: overrideBoard.id, width: 480, height: 320 });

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
  const res = spawnSync(bin, args, {
    encoding: 'utf8',
    timeout: opts.timeoutMs,
    env: opts.env ?? process.env,
    maxBuffer: 16 * 1024 * 1024,
  });
  if (res.error) {
    throw new Error(`Command failed (${bin} ${args.join(' ')}): ${res.error.message}`);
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

  if (fs.existsSync(EXTERNAL_AKORT_SUITE_PATH)) {
    const extBytes = fs.readFileSync(EXTERNAL_AKORT_SUITE_PATH);
    const extRel = 'tests/fixtures/akort_suite.fig';
    fs.writeFileSync(path.join(REPO_ROOT, extRel), extBytes);
    suites.akort_suite = {
      provenance: 'external_akort_suite',
      blocking: true,
      file: extRel,
      sha256: sha256Hex(extBytes),
    };
  }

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

  fs.writeFileSync(MANIFEST_PATH, serializeManifest({ suites, targets }), 'utf8');

  console.log(`Generated ${ksRel} (${ksBytes.length} bytes, sha256=${ksSha})`);
  console.log(`Generated ${morRel} (${morBytes.length} bytes, sha256=${morSha})`);
  console.log(`akort_suite provenance=${suites.akort_suite.provenance} blocking=${suites.akort_suite.blocking}`);
  console.log(`Generated tests/fixtures/oracle_manifest.toml (${targets.length} blocking targets)`);
}

function verifyFixtures() {
  if (!fs.existsSync(MANIFEST_PATH)) {
    throw new Error(`Manifest missing: ${MANIFEST_PATH}`);
  }
  const manifest = parseManifestToml(fs.readFileSync(MANIFEST_PATH, 'utf8'));

  const { bin } = resolveOpenPencilBin();
  const verRes = runCommand(bin, ['--version'], { timeoutMs: 15_000 });
  const actualVersion = (verRes.stdout || '').trim();
  if (verRes.status !== 0 || actualVersion !== REQUIRED_OPENPENCIL_VERSION) {
    throw new Error(
      `openpencil version mismatch: expected ${REQUIRED_OPENPENCIL_VERSION}, got "${actualVersion}" (exit ${verRes.status})`,
    );
  }
  if (manifest.openpencil_version !== REQUIRED_OPENPENCIL_VERSION) {
    throw new Error(
      `Manifest openpencil_version mismatch: expected ${REQUIRED_OPENPENCIL_VERSION}, got "${manifest.openpencil_version}"`,
    );
  }

  for (const [suiteName, suite] of Object.entries(manifest.suites)) {
    if (!suite.blocking) {
      console.log(`SKIP suite=${suiteName} provenance=${suite.provenance} blocking=false`);
      continue;
    }
    const suitePath = path.join(REPO_ROOT, suite.file);
    if (!fs.existsSync(suitePath)) {
      throw new Error(`Blocking suite "${suiteName}" missing file: ${suite.file}`);
    }
    const actualSha = sha256Hex(fs.readFileSync(suitePath));
    if (actualSha !== suite.sha256) {
      throw new Error(
        `SHA-256 mismatch for suite "${suiteName}" (${suite.file}): expected ${suite.sha256}, got ${actualSha}`,
      );
    }
    console.log(`OK   suite=${suiteName} file=${suite.file} sha256=${actualSha}`);
  }

  const blockingTargets = manifest.targets.filter((t) => t.blocking);
  if (blockingTargets.length === 0) {
    throw new Error('Manifest has zero blocking targets');
  }

  const baseSecs = Number.isInteger(manifest.timeout_base_secs) ? manifest.timeout_base_secs : TIMEOUT_BASE_SECS;
  const perTargetSecs = Number.isInteger(manifest.timeout_per_target_secs)
    ? manifest.timeout_per_target_secs
    : TIMEOUT_PER_TARGET_SECS;
  const totalBudgetMs = (baseSecs + perTargetSecs * blockingTargets.length) * 1000;
  const deadlineMs = Date.now() + totalBudgetMs;

  console.log(
    `Verifying ${blockingTargets.length} blocking targets (openpencil ${actualVersion}, font-policy=${manifest.font_policy}, budget=${totalBudgetMs / 1000}s)`,
  );

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'akort-oracle-verify-'));
  try {
    for (const target of blockingTargets) {
      const remainingMs = deadlineMs - Date.now();
      if (remainingMs <= 0) {
        throw new Error(`Exceeded total verification timeout budget (${totalBudgetMs / 1000}s) before ${target.name}`);
      }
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

      const outPng = path.join(tmpDir, `${target.suite}__${target.name}.png`);
      const sliceTimeoutMs = Math.min(remainingMs, Math.max(10_000, perTargetSecs * 1000));
      const startMs = Date.now();
      const exportRes = runCommand(
        bin,
        ['export', figPath, '--node', target.node_id, '-f', 'png', '-o', outPng, '--font-policy', 'strict'],
        {
          timeoutMs: sliceTimeoutMs,
          env: {
            ...process.env,
            OPENPENCIL_FONT_DIRS: FONT_DIR,
          },
        },
      );
      const elapsedMs = Date.now() - startMs;
      if (exportRes.status !== 0) {
        throw new Error(
          `Export failed for target "${target.name}" (${target.node_id}) exit=${exportRes.status}\nstdout: ${exportRes.stdout}\nstderr: ${exportRes.stderr}`,
        );
      }
      if (!fs.existsSync(outPng)) {
        throw new Error(`Export did not create PNG for target "${target.name}": ${outPng}`);
      }
      const pngBuf = fs.readFileSync(outPng);
      if (pngBuf.length === 0) {
        throw new Error(`Exported PNG is empty for target "${target.name}"`);
      }
      const { width, height } = parsePngIhdr(pngBuf);
      if (width !== target.width || height !== target.height) {
        throw new Error(
          `PNG dimension mismatch for target "${target.name}": expected ${target.width}x${target.height}, got ${width}x${height}`,
        );
      }
      console.log(
        `PASS target=${target.suite}/${target.name} node=${target.node_id} ${width}x${height} ${pngBuf.length}B ${elapsedMs}ms`,
      );
    }
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }

  console.log(`ALL PASS: ${blockingTargets.length}/${blockingTargets.length} blocking targets verified.`);
}

async function main() {
  const args = process.argv.slice(2);
  if (args.includes('--verify')) {
    verifyFixtures();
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
