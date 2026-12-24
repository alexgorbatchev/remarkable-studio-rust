// Serves the made-up paintings the glossary photographs: one finished, one blank.
// Sessions live in a temporary directory that is removed on exit. Needs `cargo build --release`.
import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { ports } from "./ports.mjs";

const binary = fileURLToPath(new URL("../target/release/remarkable-studio", import.meta.url));

// One batch per revision, so the timelapse has a step for each.
const batches = [
  "use pencil #8a8f98 w=3 layer=guides\nl 0,760 1000,760\nl 333,0 333,1333\nl 667,0 667,1333",
  "use paintbrush w=40 layer=sky\ngrad 0,0 1000,770 #2f3e6b #f0b27a",
  "oval 690,430 88,88 #f3c98b #fff3cf soft=0.4",
  "use paintbrush w=22 layer=hills\nblob 0,770 0,640 180,560 360,650 560,590 780,680 1000,610 1000,770 #6f6a8c",
  "blob 0,775 0,715 240,660 470,735 720,690 1000,740 1000,775 #454a6d",
  "use paintbrush w=40 layer=water\ngrad 0,765 1000,1333 #d99a78 #27365c",
  "s calligraphy #ffe3b0 w=7 610,830 690,824 770,832\ns #ffe3b0 w=6 640,880 700,874 750,882\ns #ffe3b0 w=5 625,940 690,934 740,941",
  "use calligraphy w=8 layer=boat\nblob 250,985 300,1040 470,1040 525,980 390,1000 #3a2620\nl #3a2620 w=9 385,1000 385,770",
  "poly #f4ead6 398,785 398,965 520,965",
  "use calligraphy #1d2a33 w=7 layer=reeds\ns 60,1333 80,1180 120,1040\ns 100,1333 112,1200 95,1080\ns 140,1333 160,1210 205,1110\nlayer guides hide\nlayer reeds",
];

function studio(session, port, title) {
  const child = spawn(binary, ["--session", session, "serve", "--port", String(port), "--title", title], {
    stdio: ["ignore", "pipe", "inherit"],
  });
  const exited = new Promise((resolve) => child.once("exit", resolve));
  const url = new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("exit", (code) => reject(new Error(`The studio on port ${port} exited with ${code}`)));
    createInterface({ input: child.stdout }).on("line", (line) => {
      if (line.startsWith("viewer: ")) resolve(line.slice("viewer: ".length));
    });
  });
  return { child, exited, url };
}

const directory = await mkdtemp(join(tmpdir(), "studio-glossary-"));
const running = new Set();
let stopping = false;
async function stop(status) {
  if (stopping) return;
  stopping = true;
  for (const { child } of running) child.kill("SIGTERM");
  await Promise.all([...running].map(({ exited }) => exited));
  await rm(directory, { recursive: true, force: true });
  process.exit(status);
}
process.on("SIGINT", () => stop(130)).on("SIGTERM", () => stop(143));

async function start(...options) {
  const server = studio(...options);
  running.add(server);
  return { ...server, address: await server.url, server };
}

try {
  // Paint on a spare port first: whoever waits for the final one must find the painting finished.
  const painting = join(directory, "painting");
  const easel = await start(painting, 0, "Evening Lake");
  for (const dsl of batches) {
    const response = await fetch(`${easel.address}/api/paint`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ dsl }),
    });
    if (!response.ok) throw new Error(`${await response.text()}\n${dsl}`);
  }
  running.delete(easel.server);
  easel.child.kill("SIGTERM");
  await easel.exited;

  await start(join(directory, "blank"), ports.blank, "Untitled Canvas");
  await start(painting, ports.painting, "Evening Lake");
} catch (error) {
  if (!stopping) console.error(error.message);
  await stop(1);
}
