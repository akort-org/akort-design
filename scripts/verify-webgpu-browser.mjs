#!/usr/bin/env node
// Verifies the wasm-bindgen WebGPU renderer in headless Chromium over CDP; stdout is one JSON summary.
import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";

const REPO_ROOT = path.resolve(import.meta.dirname, "..");
const PKG_DIR = path.resolve(process.env.AKORT_WASM_PKG_DIR || path.join(REPO_ROOT, "target", "wasm-pkg"));
const CHROMIUM_BIN = process.env.AKORT_CHROMIUM_BIN || "/usr/bin/chromium";
const FIXTURES = ["minimal.akdesign", "openpencil_golden.fig"];
const PKG_FILES = ["akort_design.js", "akort_design_bg.wasm"];
const CHECKS = [
  "webgpu_adapter",
  "renderer_create",
  "akdesign_canvas_and_rgba",
  "fig_canvas",
  "overlapping_renders",
  "malformed_inputs",
  "interleaved_validation_probe",
  "device_loss",
];
const WEBGPU_FLAGS = ["--enable-unsafe-webgpu", "--enable-features=Vulkan", "--use-angle=vulkan"];
const LAUNCH_TIMEOUT_MS = 20_000;
const CHECK_TIMEOUT_MS = 30_000;
const TOTAL_TIMEOUT_MS = 150_000;
const PANIC_TEXT = /panicked at|RuntimeError|unreachable/i;
const MIME = {
  ".js": "text/javascript; charset=utf-8",
  ".wasm": "application/wasm",
  ".html": "text/html; charset=utf-8",
};

/** Runs inside the page: this function is served as source text, so it must not use Node scope. */
function browserSuite(init, wasm) {
  const AKDESIGN = {
    size: [1440, 900],
    regions: [
      { name: "header card", rgb: [0x16, 0x1a, 0x22], box: [24, 24, 1415, 67], min: 60_000 },
      { name: "divider", rgb: [0x24, 0x29, 0x36], box: [24, 84, 1415, 84], min: 1392 },
      { name: "logo icon", rgb: [0x3b, 0x82, 0xf6], within: [40, 36, 59, 55], min: 20 },
      { name: "background", rgb: [0x0f, 0x11, 0x15], box: [0, 0, 1439, 899], min: 1_230_000 },
    ],
  };
  const FIG = {
    size: [320, 180],
    regions: [
      { name: "blue card", rgb: [0x3b, 0x82, 0xf6], box: [20, 20, 139, 59], min: 4_600 },
      { name: "text ink", rgb: [0xf3, 0xf4, 0xf6], within: [20, 70, 120, 95], min: 40 },
      { name: "background", rgb: [0x0f, 0x11, 0x15], box: [0, 0, 319, 179], min: 52_000 },
    ],
  };
  const devices = [];
  const uncaptured = [];
  const state = {};

  const assert = (condition, message) => {
    if (!condition) throw new Error(message);
  };
  const same = (a, b) => a.length === b.length && a.every((value, index) => value === b[index]);
  const newCanvas = () => document.body.appendChild(document.createElement("canvas"));

  const requestDevice = GPUAdapter.prototype.requestDevice;
  GPUAdapter.prototype.requestDevice = async function (...args) {
    const device = await requestDevice.apply(this, args);
    device.addEventListener("uncapturederror", (event) => uncaptured.push(event.error.message));
    devices.push(device);
    return device;
  };

  function checkReport(report, [width, height]) {
    assert(report && typeof report === "object", `expected a report object, got ${report}`);
    assert(report.width === width && report.height === height, `report is ${report.width}x${report.height}, expected ${width}x${height}`);
    assert(report.backendUsed === "gpu", `backendUsed is ${report.backendUsed}`);
    assert(Array.isArray(report.diagnostics), "diagnostics is not an array");
    for (const { code, message, nodeId } of report.diagnostics) {
      const typed = typeof code === "string" && typeof message === "string" && (nodeId === null || typeof nodeId === "string");
      assert(typed, `malformed diagnostic: ${JSON.stringify({ code, message, nodeId })}`);
    }
    return report.diagnostics;
  }

  function findColor(rgba, width, [r, g, b]) {
    let [count, x0, y0, x1, y1] = [0, Infinity, Infinity, -1, -1];
    for (let i = 0; i < rgba.length; i += 4) {
      if (rgba[i] !== r || rgba[i + 1] !== g || rgba[i + 2] !== b || rgba[i + 3] !== 255) continue;
      const x = (i / 4) % width;
      const y = (i / 4 - x) / width;
      count += 1;
      [x0, y0, x1, y1] = [Math.min(x0, x), Math.min(y0, y), Math.max(x1, x), Math.max(y1, y)];
    }
    return { count, box: [x0, y0, x1, y1] };
  }

  function checkPixels(rgba, { size: [width, height], regions }) {
    assert(rgba.length === width * height * 4, `got ${rgba.length} bytes for ${width}x${height}`);
    let nonTransparent = 0;
    for (let i = 3; i < rgba.length; i += 4) nonTransparent += rgba[i] > 0 ? 1 : 0;
    assert(nonTransparent === width * height, `${nonTransparent} of ${width * height} pixels are non-transparent`);
    const found = {};
    for (const { name, rgb, box, within, min } of regions) {
      const hit = findColor(rgba, width, rgb);
      assert(hit.count >= min, `${name}: ${hit.count} pixels of rgb(${rgb}), expected at least ${min}`);
      if (box) assert(same(hit.box, box), `${name}: bounds [${hit.box}], expected [${box}]`);
      if (within) {
        const inside = hit.box[0] >= within[0] && hit.box[1] >= within[1] && hit.box[2] <= within[2] && hit.box[3] <= within[3];
        assert(inside, `${name}: bounds [${hit.box}] leave [${within}]`);
      }
      found[name] = hit;
    }
    return { nonTransparent, regions: found };
  }

  // Chromium 158 on Vulkan returns blank pixels from drawImage(webgpuCanvas), while toBlob is correct.
  async function readCanvas(canvas) {
    const blob = await new Promise((resolve) => canvas.toBlob(resolve, "image/png"));
    assert(blob, "canvas.toBlob returned null");
    const bitmap = await createImageBitmap(blob, { premultiplyAlpha: "none", colorSpaceConversion: "none" });
    const copy = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d", { willReadFrequently: true });
    copy.drawImage(bitmap, 0, 0);
    return copy.getImageData(0, 0, bitmap.width, bitmap.height).data;
  }

  function checkRejection(outcome, code) {
    assert(outcome.status === "rejected", `expected a rejection, got ${JSON.stringify(outcome.value)}`);
    const error = outcome.reason;
    assert(error instanceof Error && !(error instanceof WebAssembly.RuntimeError), `not a clean Error: ${error}`);
    assert(typeof error.code === "string" && error.message.startsWith(`[${error.code}] `), `unstructured rejection: ${error.message}`);
    if (code) assert(error.code === code, `expected [${code}], got: ${error.message}`);
    return error.message;
  }

  const settle = async (promise) => (await Promise.allSettled([promise]))[0];
  const renderAk = (scale = 1, renderer = state.renderer) => renderer.render_akdesign_str(state.akdesign, undefined, scale);
  const renderFig = (scale = 1, renderer = state.renderer) => renderer.render_fig_bytes(state.fig, undefined, scale);

  async function checkHealthy() {
    checkReport(await renderAk(), AKDESIGN.size);
    checkPixels(await readCanvas(state.canvas), AKDESIGN);
  }

  const checks = {
    async webgpu_adapter() {
      assert(navigator.gpu, "navigator.gpu is missing: the WebGPU flags had no effect");
      // The first request can return null while Chromium's GPU process is still starting.
      let [adapter, attempts] = [null, 0];
      while (!adapter && attempts < 20) {
        if (attempts > 0) await new Promise((resolve) => setTimeout(resolve, 250));
        attempts += 1;
        adapter = await navigator.gpu.requestAdapter({ powerPreference: "high-performance" });
      }
      assert(adapter, `requestAdapter() returned null ${attempts} times`);
      const { vendor, architecture, isFallbackAdapter } = adapter.info;
      assert(!isFallbackAdapter, `only the software adapter ${vendor}/${architecture} is available`);
      const device = await adapter.requestDevice();
      device.destroy();
      return { vendor, architecture, isFallbackAdapter, attempts };
    },

    async renderer_create() {
      const load = async (name) => {
        const response = await fetch(`/fixtures/${name}`);
        assert(response.ok, `fixture ${name}: HTTP ${response.status}`);
        return response;
      };
      state.akdesign = await (await load("minimal.akdesign")).text();
      state.fig = new Uint8Array(await (await load("openpencil_golden.fig")).arrayBuffer());
      await init();
      state.canvas = newCanvas();
      state.renderer = await wasm.WasmGpuRenderer.create(state.canvas);
      const info = state.renderer.adapter_info();
      for (const key of ["name", "backend", "deviceType"]) assert(typeof info[key] === "string", `adapter_info().${key} is ${info[key]}`);
      assert(info.backend === "BrowserWebGpu", `wgpu backend is ${info.backend}`);
      return { adapterInfo: info };
    },

    async akdesign_canvas_and_rgba() {
      const diagnostics = checkReport(await renderAk(), AKDESIGN.size);
      assert(same([state.canvas.width, state.canvas.height], AKDESIGN.size), `canvas is ${state.canvas.width}x${state.canvas.height}`);
      const presented = await readCanvas(state.canvas);
      const canvas = checkPixels(presented, AKDESIGN);
      const report = await state.renderer.render_akdesign_to_rgba(state.akdesign, undefined, 1);
      checkReport(report, AKDESIGN.size);
      assert(report.rgba instanceof Uint8Array, "rgba is not a Uint8Array");
      const rgba = checkPixels(report.rgba, AKDESIGN);
      const differing = presented.reduce((count, value, index) => count + (value === report.rgba[index] ? 0 : 1), 0);
      assert(differing === 0, `canvas and rgba output differ in ${differing} channel values`);
      return { diagnostics, canvas, rgba };
    },

    async fig_canvas() {
      const diagnostics = checkReport(await renderFig(), FIG.size);
      assert(same([state.canvas.width, state.canvas.height], FIG.size), `canvas is ${state.canvas.width}x${state.canvas.height}`);
      return { diagnostics, canvas: checkPixels(await readCanvas(state.canvas), FIG) };
    },

    async overlapping_renders() {
      const reports = await Promise.all([
        renderAk(),
        renderFig(),
        renderAk(0.5),
        state.renderer.render_akdesign_to_rgba(state.akdesign, undefined, 1),
        renderFig(2),
        renderFig(),
      ]);
      const sizes = [AKDESIGN.size, FIG.size, [720, 450], AKDESIGN.size, [640, 360], FIG.size];
      reports.forEach((report, index) => checkReport(report, sizes[index]));
      checkPixels(reports[3].rgba, AKDESIGN);
      checkPixels(await readCanvas(state.canvas), FIG);
      return { completed: reports.length };
    },

    async malformed_inputs() {
      const akdesign = checkRejection(await settle(state.renderer.render_akdesign_str("<<<not valid akdesign>>>", undefined, 1)));
      const fig = checkRejection(await settle(state.renderer.render_fig_bytes(new Uint8Array([1, 2, 3, 4]), undefined, 1)));
      await checkHealthy();
      return { akdesign, fig };
    },

    async interleaved_validation_probe() {
      const probe = () => state.renderer.probe_validation_error_scope();
      const [firstProbe, akdesign, secondProbe, fig] = await Promise.allSettled([probe(), renderAk(), probe(), renderFig()]);
      const messages = [firstProbe, secondProbe].map((outcome) => checkRejection(outcome, "GpuValidationError"));
      for (const [outcome, size] of [[akdesign, AKDESIGN.size], [fig, FIG.size]]) {
        assert(outcome.status === "fulfilled", `a valid render failed next to the probe: ${outcome.reason}`);
        checkReport(outcome.value, size);
      }
      checkPixels(await readCanvas(state.canvas), FIG);
      await checkHealthy();
      return { probe: messages[0] };
    },

    async device_loss() {
      const known = devices.length;
      const doomed = await wasm.WasmGpuRenderer.create(newCanvas());
      assert(devices.length === known + 1, `create() requested ${devices.length - known} devices`);
      checkReport(await renderAk(1, doomed), AKDESIGN.size);
      const device = devices.at(-1);
      let destroyed = false;
      // Destroying on the first submission guarantees that a frame is in flight when the device is lost.
      device.queue.submit = function (...args) {
        delete device.queue.submit;
        GPUQueue.prototype.submit.apply(this, args);
        device.destroy();
        destroyed = true;
      };
      const pending = await Promise.allSettled([renderAk(1, doomed), renderFig(1, doomed)]);
      assert(destroyed, "the pending render never submitted GPU work");
      const messages = pending.map((outcome) => checkRejection(outcome, "GpuDeviceLost"));
      messages.push(checkRejection(await settle(renderAk(1, doomed)), "GpuDeviceLost"));
      await checkHealthy();
      return { inFlight: messages[0], queued: messages[1], subsequent: messages[2] };
    },
  };

  return {
    async run(name) {
      const outcome = await settle(checks[name]());
      // Unhandled rejections are reported in a later task than the one that caused them.
      await new Promise((resolve) => setTimeout(resolve, 50));
      const leaked = uncaptured.splice(0);
      if (outcome.status === "rejected") return { ok: false, error: String(outcome.reason?.stack ?? outcome.reason), leaked };
      if (leaked.length > 0) return { ok: false, error: `GPU errors escaped every error scope: ${leaked.join(" | ")}` };
      return { ok: true, detail: outcome.value };
    },
  };
}

const HARNESS_JS = `import init, * as wasm from "/pkg/akort_design.js";
globalThis.akortSuite = (${browserSuite})(init, wasm);
`;
const HARNESS_HTML = `<!doctype html><meta charset="utf-8"><link rel="icon" href="data:,"><body><script type="module" src="/harness.js"></script>`;

function requireFiles() {
  const missingPkg = PKG_FILES.filter((name) => !fs.existsSync(path.join(PKG_DIR, name)));
  if (missingPkg.length > 0) {
    throw new Error(
      `${PKG_DIR} lacks ${missingPkg.join(", ")}; build the lib for wasm32-unknown-unknown with --no-default-features --features gpu,wasm, ` +
        `then run \`wasm-bindgen --target web --out-dir ${PKG_DIR} <akort_design.wasm>\``,
    );
  }
  for (const file of [CHROMIUM_BIN, ...FIXTURES.map((name) => path.join(REPO_ROOT, "tests", "fixtures", name))]) {
    if (!fs.existsSync(file)) throw new Error(`required file is missing: ${file}`);
  }
}

function resolveRequest(pathname) {
  if (pathname === "/") return { type: MIME[".html"], body: HARNESS_HTML };
  if (pathname === "/harness.js") return { type: MIME[".js"], body: HARNESS_JS };
  const [, root, ...rest] = pathname.split("/");
  const name = rest.join("/");
  let file = null;
  if (root === "fixtures" && FIXTURES.includes(name)) file = path.join(REPO_ROOT, "tests", "fixtures", name);
  if (root === "pkg") file = path.resolve(PKG_DIR, name);
  if (!file || (root === "pkg" && !file.startsWith(PKG_DIR + path.sep))) return null;
  if (!fs.statSync(file, { throwIfNoEntry: false })?.isFile()) return null;
  return { type: MIME[path.extname(file)] ?? "application/octet-stream", body: fs.readFileSync(file) };
}

async function startServer() {
  const server = http.createServer((request, response) => {
    const found = resolveRequest(new URL(request.url, "http://127.0.0.1").pathname);
    if (!found) console.error(`[server] 404 ${request.url}`);
    response.writeHead(found ? 200 : 404, { "content-type": found?.type ?? "text/plain", "cache-control": "no-store" });
    response.end(found?.body ?? "not found");
  });
  await new Promise((resolve, reject) => server.once("error", reject).listen(0, "127.0.0.1", resolve));
  return server;
}

function withTimeout(promise, ms, what) {
  let timer;
  const expiry = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`${what} timed out after ${ms} ms`)), ms);
  });
  return Promise.race([promise, expiry]).finally(() => clearTimeout(timer));
}

function launchChromium(tempDir) {
  const args = ["--headless=new", "--remote-debugging-port=0", `--user-data-dir=${path.join(tempDir, "profile")}`, "--no-first-run", "--no-default-browser-check", ...WEBGPU_FLAGS, "about:blank"];
  // Chromium leaves its singleton socket directory in TMPDIR when it is killed.
  const env = { ...process.env, TMPDIR: tempDir };
  // Its own process group lets cleanup kill the GPU and renderer processes too.
  const child = spawn(CHROMIUM_BIN, args, { stdio: ["ignore", "ignore", "pipe"], detached: true, env });
  const browser = { child, stderr: "" };
  browser.exited = new Promise((resolve) => child.once("exit", resolve).once("error", resolve));
  browser.endpoint = new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("exit", (code, signal) => reject(new Error(`Chromium exited early (code ${code}, signal ${signal}): ${browser.stderr}`)));
    child.stderr.setEncoding("utf8").on("data", (chunk) => {
      browser.stderr = (browser.stderr + chunk).slice(-8_000);
      const match = /DevTools listening on (ws:\/\/\S+)/.exec(browser.stderr);
      if (match) resolve(match[1]);
    });
  });
  return browser;
}

async function connectCdp(endpoint, onEvent) {
  const socket = new WebSocket(endpoint);
  const pending = new Map();
  let nextId = 0;
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", () => reject(new Error(`cannot connect to ${endpoint}`)), { once: true });
  });
  socket.addEventListener("close", () => {
    for (const { method, reject } of pending.values()) reject(new Error(`CDP connection closed during ${method}`));
    pending.clear();
  });
  socket.addEventListener("message", ({ data }) => {
    const message = JSON.parse(data);
    if (message.id === undefined) return onEvent(message.method, message.params);
    const call = pending.get(message.id);
    pending.delete(message.id);
    if (message.error) call?.reject(new Error(`${call.method}: ${message.error.message}`));
    else call?.resolve(message.result);
  });
  const send = (method, params = {}, sessionId = undefined) =>
    new Promise((resolve, reject) => {
      if (socket.readyState !== WebSocket.OPEN) return reject(new Error(`CDP connection is closed; cannot send ${method}`));
      nextId += 1;
      pending.set(nextId, { method, resolve, reject });
      socket.send(JSON.stringify({ id: nextId, method, params, sessionId }));
    });
  return { send, close: () => socket.close() };
}

/** Sorts page events into faults, which fail the run, and warnings, which are only reported. */
function createEventLog(summary) {
  const log = { current: "page_load", loaded: Promise.withResolvers() };
  const add = (list, kind, text) => list.push({ during: log.current, kind, text });
  log.onEvent = (method, params) => {
    if (method === "Page.loadEventFired") log.loaded.resolve();
    if (method === "Inspector.targetCrashed") add(summary.faults, "crash", "the page process crashed");
    if (method === "Runtime.exceptionThrown") {
      const { text, exception } = params.exceptionDetails;
      add(summary.faults, "exception", `${text} ${exception?.description ?? exception?.value ?? ""}`.trim());
    }
    if (method === "Runtime.consoleAPICalled") {
      const text = params.args.map((arg) => arg.description ?? String(arg.value)).join(" ");
      const isFault = ["error", "assert"].includes(params.type) || PANIC_TEXT.test(text);
      add(isFault ? summary.faults : summary.warnings, `console.${params.type}`, text);
    }
    if (method === "Log.entryAdded") {
      const { level, source, text, url } = params.entry;
      const isFault = level === "error" || PANIC_TEXT.test(text);
      add(isFault ? summary.faults : summary.warnings, `log.${source}.${level}`, url ? `${text} (${url})` : text);
    }
  };
  return log;
}

async function runChecks(send, log, summary) {
  for (const name of CHECKS) {
    log.current = name;
    const started = performance.now();
    const faultsBefore = summary.faults.length;
    let result;
    let hung = false;
    try {
      const params = { expression: `akortSuite.run(${JSON.stringify(name)})`, awaitPromise: true, returnByValue: true };
      const reply = await withTimeout(send("Runtime.evaluate", params), CHECK_TIMEOUT_MS, name);
      const thrown = reply.exceptionDetails;
      result = thrown ? { ok: false, error: thrown.exception?.description ?? thrown.text } : reply.result.value;
    } catch (error) {
      hung = true;
      result = { ok: false, error: error.message };
    }
    if (summary.faults.length > faultsBefore) {
      result = { ...result, ok: false, error: result.error ?? "the page reported faults during this check" };
    }
    summary.checks.push({ name, ms: Math.round(performance.now() - started), ...result });
    console.error(`[${result.ok ? "PASS" : "FAIL"}] ${name}${result.ok ? "" : `: ${result.error}`}`);
    // Every later check needs a working adapter, a renderer and a page that still answers.
    if (hung || (!result.ok && ["webgpu_adapter", "renderer_create"].includes(name))) return;
  }
}

async function verify(summary, resources) {
  requireFiles();
  resources.server = await startServer();
  resources.tempDir = fs.mkdtempSync(path.join(os.tmpdir(), "akort-webgpu-"));
  resources.browser = launchChromium(resources.tempDir);
  const endpoint = await withTimeout(resources.browser.endpoint, LAUNCH_TIMEOUT_MS, "Chromium launch");
  const log = createEventLog(summary);
  const cdp = await withTimeout(connectCdp(endpoint, log.onEvent), LAUNCH_TIMEOUT_MS, "CDP connection");
  resources.cdp = cdp;
  summary.browser = (await cdp.send("Browser.getVersion")).product;
  const { targetId } = await cdp.send("Target.createTarget", { url: "about:blank" });
  const { sessionId } = await cdp.send("Target.attachToTarget", { targetId, flatten: true });
  const send = (method, params) => cdp.send(method, params, sessionId);
  for (const domain of ["Runtime", "Log", "Inspector", "Page"]) await send(`${domain}.enable`);
  const { errorText } = await send("Page.navigate", { url: `http://127.0.0.1:${resources.server.address().port}/` });
  if (errorText) throw new Error(`cannot open the harness page: ${errorText}`);
  await withTimeout(log.loaded.promise, LAUNCH_TIMEOUT_MS, "harness page load");
  await runChecks(send, log, summary);
}

async function cleanUp({ server, browser, cdp, tempDir }) {
  cdp?.close();
  if (browser?.child.pid) {
    try {
      process.kill(-browser.child.pid, "SIGKILL");
    } catch (error) {
      if (error.code !== "ESRCH") throw error;
    }
    await browser.exited;
  }
  server?.closeAllConnections();
  server?.close();
  if (tempDir) fs.rmSync(tempDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
}

const summary = { ok: false, browser: null, flags: WEBGPU_FLAGS, pkgDir: PKG_DIR, checks: [], notRun: [], faults: [], warnings: [] };
const resources = {};
const interrupted = new Promise((_, reject) => {
  for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) process.once(signal, () => reject(new Error(`interrupted by ${signal}`)));
});
try {
  await withTimeout(Promise.race([verify(summary, resources), interrupted]), TOTAL_TIMEOUT_MS, "the whole run");
} catch (error) {
  summary.error = error.message;
} finally {
  await cleanUp(resources);
}
summary.notRun = CHECKS.filter((name) => !summary.checks.some((check) => check.name === name));
summary.ok = !summary.error && summary.notRun.length === 0 && summary.faults.length === 0 && summary.checks.every((check) => check.ok);
if (!summary.ok && resources.browser) summary.chromiumStderr = resources.browser.stderr.split("\n").slice(-20);
if (summary.error) console.error(`[FAIL] ${summary.error}`);
console.log(JSON.stringify(summary, null, 2));
process.exit(summary.ok ? 0 : 1);
