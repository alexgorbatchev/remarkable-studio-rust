// How to photograph each entry of site/entries.js. `node refresh.mjs --help` lists the commands.
import { ports } from "./ports.mjs";

const viewer = (text) => `src/viewer.html#${text}`;
const desktop = { width: 1280, height: 800 };
const narrow = { width: 860, height: 600 };
const blank = `http://127.0.0.1:${ports.blank}/`;

// The canvas picture is replaced on every change. Wait until the one on screen is the newest.
const painted = (page) => page.evaluate(() => document.getElementById("canvasImg").decode());

const ready = async (page, rev = 10) => {
  await page.getByText(`rev ${rev} / ${rev}`).waitFor();
  await painted(page);
};

async function scrub(page, rev) {
  await ready(page);
  await page.locator("#scrubber").fill(String(rev));
  await page.locator("#scrubber").blur();
  await painted(page);
}

async function showGrid(page) {
  await ready(page);
  await page.locator("#gridBtn").click();
  await page.mouse.move(0, 0);
  await painted(page);
}

async function play(page) {
  await ready(page);
  await page.clock.pauseAt(new Date("2026-01-01T12:00:00Z"));
  await page.locator("#playBtn").click();
  await page.mouse.move(0, 0);
  await painted(page);
}

async function disconnect(page) {
  await page.routeWebSocket("**/ws", (socket) => socket.close());
  await page.reload();
  await ready(page);
  await page.locator(".dot.offline").waitFor();
}

const step = 1000 / 20; // One frame at the default 20 frames a second.

export default {
  url: `http://127.0.0.1:${ports.painting}`,
  serve: ["node", "glossary/demo.mjs"],
  root: new URL("..", import.meta.url),
  scale: 2,
  viewport: { width: 1000, height: 600 },
  context: { colorScheme: "dark" },

  async setup(page) {
    await page.clock.install({ time: new Date("2026-01-01T08:00:00Z") });
  },

  // The parts of the page and its colors, and the painting on it.
  shared: [viewer(":root {"), viewer("body {"), viewer("button, a.btn {"), "glossary/demo.mjs"],

  screens: {
    Studio: {
      viewport: desktop,
      prepare: ready,
      parts: ["W02", "W03", "W05", "W06", "C01", "C04", "S01", "S02", "S03", "S04", "S05", "T01", "T02", "T03", "T04", "T05"],
    },
    "Coordinate grid": { viewport: desktop, prepare: showGrid, parts: ["C03"] },
    "Blank canvas": { viewport: desktop, path: blank, prepare: (page) => ready(page, 0), parts: ["C02"] },
    "Lost connection": { viewport: desktop, prepare: disconnect, parts: ["W04"] },
  },

  captures: {
    W01: { source: viewer("body {"), target: "body", prepare: ready, padding: 0 },
    W02: {
      source: [viewer("header {"), viewer("<header>")],
      target: "header",
      prepare: ready,
      spotlight: true,
      padding: 0,
    },
    W03: { source: [viewer(".dot {"), viewer("function connectWs")], target: "#liveDot", prepare: ready, spotlight: true },
    W04: {
      source: [viewer(".dot.offline {"), viewer("function connectWs")],
      target: "#liveDot",
      prepare: disconnect,
      spotlight: true,
    },
    W05: {
      source: [viewer(".meta {"), viewer('<div class="meta">'), viewer("async function refreshStatus")],
      target: ".meta",
      prepare: ready,
      spotlight: true,
    },
    W06: {
      source: [viewer(".actions {"), viewer('<div class="actions">')],
      target: ".actions",
      prepare: ready,
      spotlight: true,
    },

    C01: {
      source: [viewer(".stage {"), viewer("#canvasImg {"), viewer("function loadFrame")],
      target: ".stage",
      prepare: ready,
      spotlight: true,
      quality: 92,
    },
    C02: {
      source: [viewer(".stage {"), viewer("#canvasImg {"), "src/session.rs#fn from_meta"],
      path: blank,
      target: ".stage",
      prepare: (page) => ready(page, 0),
      spotlight: true,
    },
    C03: {
      source: [viewer("gridBtn.addEventListener"), viewer("button.active {"), "src/render.rs#fn draw_grid_overlay"],
      target: ".stage",
      prepare: showGrid,
      spotlight: true,
      quality: 92,
    },
    C04: {
      source: [viewer(".hud {"), viewer('<div class="hud">'), viewer('img.addEventListener("mousemove"')],
      target: ".hud",
      spotlight: true,
      async prepare(page) {
        await ready(page);
        const box = await page.locator("#canvasImg").boundingBox();
        await page.mouse.move(box.x + box.width * 0.69, box.y + box.height * 0.33);
        await page.locator("#hoverCoords", { hasText: "#" }).waitFor();
      },
    },

    S01: { source: [viewer("aside {"), viewer("<aside>")], target: "aside", prepare: ready, spotlight: true, padding: 0 },
    S02: {
      source: [viewer(".layer-row {"), viewer("layersEl.innerHTML")],
      target: "#layersList",
      prepare: ready,
      spotlight: true,
    },
    S03: {
      source: [viewer(".layer-row.active {"), viewer("layersEl.innerHTML")],
      target: ".layer-row.active",
      prepare: ready,
      spotlight: true,
    },
    S04: {
      source: viewer("layersEl.innerHTML"),
      target: ".layer-row:has-text('○')",
      prepare: ready,
      spotlight: true,
    },
    S05: {
      source: [viewer(".dsl-log {"), viewer("function loadFrame")],
      target: "#dslBox",
      prepare: ready,
      spotlight: true,
    },

    T01: {
      source: [viewer("footer {"), viewer("<footer>")],
      target: "footer",
      prepare: ready,
      spotlight: true,
      padding: 0,
      viewport: narrow,
    },
    T02: {
      source: [viewer('input[type="range"] {'), viewer("scrubber.addEventListener")],
      target: "#scrubber",
      prepare: (page) => scrub(page, 6),
      spotlight: true,
      viewport: narrow,
    },
    T03: {
      source: [viewer("function startPlay"), viewer("function stopPlay")],
      target: "#playBtn",
      prepare: ready,
      spotlight: true,
    },
    T04: {
      source: [viewer("speedBtn.addEventListener"), viewer("const speeds =")],
      target: "#speedBtn",
      prepare: ready,
      spotlight: true,
    },
    T05: {
      source: [viewer(".rev-label {"), viewer("function loadFrame")],
      target: "#revLabel",
      prepare: (page) => scrub(page, 6),
      spotlight: true,
    },
    T06: {
      source: [viewer("function startPlay"), viewer("function loadFrame")],
      target: "body",
      padding: 0,
      prepare: play,
      seconds: 6,
      quality: 92,
      poster: 0.45,
      // The page's own timer drives the replay. Only its clock is stepped.
      async frame(page, t) {
        if (t > 0) await page.clock.runFor(step);
        await painted(page);
      },
    },
  },
};
