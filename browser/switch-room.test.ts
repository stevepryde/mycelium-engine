import { afterAll, beforeAll, expect, test } from "bun:test";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Browser, Page } from "playwright";
import {
  consoleLines,
  decode,
  expectScreenshot,
  exportGame,
  type Image,
  launch,
  Lines,
  type Mcp,
  openPage,
  REPO,
  type Rgb,
  run,
  serve,
  startDevHost,
} from "./harness";

const PROJECT = join(REPO, "examples", "switch-room");
// Edit a copy, leaving the authored files and source assets alone.
const COPY = "browser/work/switch-room";
const WORK = join(REPO, COPY);
const PORT = 7833;
const ADDRESS = `127.0.0.1:${PORT}`;
const WIDTH = 800;
const HEIGHT = 600;
const BUILD = 900_000;
const RUN = 120_000;

// Sample the HUD, door opening, and crate near their projected positions in
// main.prefab.ron. Use color relationships for the lit surfaces.
type Box = [left: number, top: number, width: number, height: number];
const HUD: Box = [24, 24, 138, 46];
const HINGE: Box = [337, 191, 107, 83];
const PROP: Box = [526, 150, 95, 81];
const COMPOSITION: Box = [0, 0, WIDTH, HEIGHT - 30];

let server: ReturnType<typeof Bun.spawn> | undefined;
let serverLog: Lines;
let exportedNative: string;
let isolatedNativeDir: string | undefined;
let nativeRelease: ReturnType<typeof Bun.spawn> | undefined;
let web: ReturnType<typeof serve> | undefined;
let devHost: ReturnType<typeof Bun.spawn> | undefined;
let mcp: Mcp;
let browser: Browser | undefined;

function cleanEnv() {
  return Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith("MYCELIUM_")));
}

async function terminate(child: ReturnType<typeof Bun.spawn> | undefined) {
  if (!child) return;
  child.kill("SIGTERM");
  const stopped = await Promise.race([
    child.exited.then(() => true),
    Bun.sleep(5_000).then(() => false),
  ]);
  if (!stopped) {
    child.kill("SIGKILL");
    await child.exited;
  }
}

beforeAll(async () => {
  rmSync(WORK, { recursive: true, force: true });
  mkdirSync(WORK, { recursive: true });
  for (const file of ["game", "shells", "Cargo.toml", "myce.ron"]) {
    cpSync(join(PROJECT, file), join(WORK, file), { recursive: true });
  }
  const manifest = join(WORK, "Cargo.toml");
  writeFileSync(manifest, readFileSync(manifest, "utf8").replaceAll("../../crates/", `${join(REPO, "crates")}/`));
  const exportedServer = exportGame(COPY, "server");
  exportedNative = exportGame(COPY, "native");
  web = serve(exportGame(COPY, "web"));
  run(["cargo", "build", "-p", "dev"], WORK);
  run(["cargo", "build", "-p", "client", "--features", "editor"], WORK);
  run(["cargo", "build", "-p", "client", "--features", "editor", "--target", "wasm32-unknown-unknown"], WORK);
  ({ child: devHost, mcp } = await startDevHost(WORK));
  browser = await launch();

  server = Bun.spawn([join(exportedServer, "switch-room-server"), "--port", String(PORT)], {
    cwd: exportedServer,
    env: cleanEnv(),
    stdout: "pipe",
    stderr: "inherit",
  });
  serverLog = new Lines(server.stdout as ReadableStream<Uint8Array>);
  await serverLog.wait(/server listening on port 7833/, "the exported server's ready line", 20_000);
}, BUILD);

afterAll(async () => {
  try {
    await browser?.close();
  } finally {
    web?.stop();
    await terminate(nativeRelease);
    nativeRelease = undefined;
    if (isolatedNativeDir) {
      rmSync(isolatedNativeDir, { recursive: true, force: true });
      isolatedNativeDir = undefined;
    }
    server?.kill();
    devHost?.kill("SIGINT");
  }
  const stopped = await Promise.race([
    Promise.all([server?.exited, devHost?.exited]),
    Bun.sleep(5_000).then(() => false),
  ]);
  if (stopped === false) devHost?.kill("SIGKILL");
});

function pixels(image: Image, [left, top, width, height]: Box, matches: (pixel: Rgb, x: number, y: number) => boolean) {
  let count = 0;
  for (let y = top; y < top + height; y++) {
    for (let x = left; x < left + width; x++) {
      if (matches(image.pixel(x, y), x, y)) count++;
    }
  }
  return count;
}

function changed(image: Image, before: Image, box: Box) {
  return pixels(image, box, (color, x, y) => {
    const previous = before.pixel(x, y);
    return color.some((channel, i) => Math.abs(channel - previous[i]) > 10);
  });
}

const mint = ([r, g, b]: Rgb) => g > r + 18 && g > b + 9 && g > 70;
const orange = ([r, g, b]: Rgb) => r > g + 25 && g > b + 10 && r > 90;
const amber = ([r, g, b]: Rgb) => r > b + 28 && g > b + 25 && g > 80;
const nearlyWhite = ([r, g, b]: Rgb) => Math.min(r, g, b) > 220;
const indigo = ([r, g, b]: Rgb) => b > r + 30 && b > g + 30 && b > 60;

function hasCrateTexture(image: Image) {
  return pixels(image, PROP, indigo) > 30 && pixels(image, PROP, amber) > 30;
}

function room(image: Image, piece: [number, number], open: boolean) {
  if (image.width !== WIDTH || image.height !== HEIGHT) {
    return [`expected an ${WIDTH} × ${HEIGHT} game image, got ${image.width} × ${image.height}`];
  }
  const wrong = [];
  const [x, y] = piece;
  if (!mint(image.pixel(x, y))) wrong.push(`missing mint piece at ${piece}`);
  if (orange(image.pixel(400, 245)) === open) wrong.push(`expected doorway to be ${open ? "open" : "closed"}`);
  if (open && !orange(image.pixel(356, 215))) wrong.push("missing open door beside the hinge");
  if (pixels(image, HUD, nearlyWhite) < 100) wrong.push("missing move count ink");
  if (!hasCrateTexture(image)) wrong.push("missing indigo and yellow crate texture");
  return wrong;
}

type RoomState = {
  moves: number;
  piece: { x: number; y: number; z: number };
  open: boolean;
  hinge: number;
  text: string;
};

async function readRoom(process: string): Promise<RoomState> {
  const { value } = await mcp.json("eval", {
    process,
    code: `
let piece = find("piece")[0]
let gate = find("gate")[0]
{
    "moves": get(piece, "piece").moves,
    "piece": get(piece, "transform3d").position,
    "open": get(gate, "gate").open,
    "hinge": get(gate, "transform3d").rotation.y,
    "text": get(find("text")[0], "text").text,
}`,
  });
  return value;
}

async function until<T>(what: string, get: () => Promise<T | undefined>, timeout = 20_000): Promise<T> {
  const deadline = Date.now() + timeout;
  for (;;) {
    const found = await get();
    if (found !== undefined) return found;
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${what}`);
    await Bun.sleep(50);
  }
}

async function expectRoomState(process: string, moves: number, x: number, z: number, open: boolean) {
  const state = await until(`move ${moves} in ${process}`, async () => {
    const current = await readRoom(process);
    return current.moves >= moves ? current : undefined;
  });
  expect(state).toMatchObject({ moves, piece: { x, y: 0.35, z }, open, text: `Moves: ${moves}` });
  return state;
}

function input(process: string, action: string, state: "tap" | "press" | "release") {
  return mcp.tool("inject_input", { process, action, state });
}

test("The browser export plays the room, then joins a dedicated server with the door already open", async () => {
  const standalone = await openPage(browser!, WIDTH, HEIGHT);
  await standalone.page.goto(web!.url);
  const initial = await expectScreenshot(
    standalone.page, "switch-room-release", (image) => room(image, [184, 441], false), standalone.errors,
  );
  await standalone.page.keyboard.press("KeyD", { delay: 100 });
  const right = await expectScreenshot(standalone.page, "switch-room-release-right", (image) => {
    const wrong = room(image, [292, 441], false);
    if (mint(image.pixel(184, 441))) wrong.push("piece still at its starting cell");
    if (changed(image, initial, HUD) < 20) wrong.push("move count did not change");
    return wrong;
  }, standalone.errors);
  await standalone.page.keyboard.press("KeyW", { delay: 100 });
  const opened = await expectScreenshot(standalone.page, "switch-room-release-open", (image) => {
    const wrong = room(image, [301, 354], true);
    if (changed(image, right, HUD) < 20) wrong.push("move count did not change on the switch");
    return wrong;
  }, standalone.errors);
  await standalone.page.keyboard.press("KeyD", { delay: 100 });
  const next = await expectScreenshot(standalone.page, "switch-room-release-next", (image) => {
    const wrong = room(image, [400, 354], true);
    if (changed(image, opened, HUD) < 20) wrong.push("move count did not change after leaving the switch");
    return wrong;
  }, standalone.errors);
  await standalone.page.setViewportSize({ width: 1100, height: HEIGHT });
  await expectScreenshot(standalone.page, "switch-room-release-letterbox", (image) => {
    const wrong = [];
    const black = (color: Rgb) => color.every((channel) => channel === 0);
    if (!black(image.pixel(75, 300)) || !black(image.pixel(1025, 300))) wrong.push("missing side bars");
    const canvas: Image = { width: WIDTH, height: HEIGHT, pixel: (x, y) => image.pixel(x + 150, y) };
    if (changed(canvas, next, COMPOSITION) > 50) wrong.push("the resized room or HUD differs from the original projection");
    return wrong;
  }, standalone.errors);
  expect(standalone.errors).toEqual([]);
  await standalone.page.close();

  const { id: native } = await mcp.json("start_process", { role: "client" });
  await mcp.tool("block_real_input", { process: native });
  await serverLog.wait(/connection \d+ joined as player 1/, "the native client joining", 20_000);
  await until("the native client's initial snapshot", async () => {
    const { connection } = await mcp.json("scene_info", { process: native });
    return connection === `Joined ${ADDRESS} as player 1` ? true : undefined;
  });
  await expectRoomState(native, 0, -2, 2, false);
  await input(native, "move_right", "press");
  await expectRoomState(native, 1, -1, 2, false);
  await input(native, "move_right", "release");
  await input(native, "move_up", "press");
  const hinge = await expectRoomState(native, 2, -1, 1, true);
  await input(native, "move_up", "release");
  expect(hinge.hinge).toBeCloseTo(Math.PI / 2, 5);

  const late = await openPage(browser!, WIDTH, HEIGHT);
  const log = consoleLines(late.page);
  await late.page.goto(`${web!.url}?connect=${ADDRESS}`);
  await log.wait(/^Log: Joined 127\.0\.0\.1:7833 as player 2$/, "the browser joining after the door opens", 20_000);
  await expectSamePicture(late.page, "switch-room-late-join", opened, late.errors);

  await late.page.keyboard.down("KeyD");
  await expectRoomState(native, 3, 0, 1, true);
  await late.page.keyboard.up("KeyD");
  await expectSamePicture(late.page, "switch-room-next-network-move", next, late.errors);
  await expectScreenshot(() => mcp.screenshot(native), "switch-room-next-native-move", (image) => room(image, [400, 354], true));
  expect(late.errors).toEqual([]);
  await late.page.close();
  await mcp.tool("stop_process", { process: native });
}, RUN);

test("The exported native executable runs from its shipped bundle standalone and joins the dedicated server", async () => {
  const binaryName = process.platform === "win32" ? "switch-room.exe" : "switch-room";
  isolatedNativeDir = mkdtempSync(join(tmpdir(), "mycelium-switch-room-native-"));
  try {
    const binary = join(isolatedNativeDir, binaryName);
    const bundle = join(isolatedNativeDir, "game.bundle");
    cpSync(join(exportedNative, binaryName), binary);
    cpSync(join(exportedNative, "game.bundle"), bundle);
    expect(existsSync(join(isolatedNativeDir, "game"))).toBe(false);

    // Standalone: run strictly from the shipped game.bundle with no game/ directory.
    const standalone = Bun.spawn([binary], {
      cwd: isolatedNativeDir,
      env: cleanEnv(),
      stdout: "pipe",
      stderr: "pipe",
    });
    nativeRelease = standalone;
    const standaloneErr = new Lines(standalone.stderr as ReadableStream<Uint8Array>);
    try {
      const earlyExit = await Promise.race([
        standalone.exited.then((code) => code),
        Bun.sleep(3_000).then(() => undefined),
      ]);
      expect(earlyExit).toBeUndefined();
      expect(standaloneErr.all).toEqual([]);
    } finally {
      await terminate(standalone);
      nativeRelease = undefined;
    }

    // Multiplayer: connect to the exported dedicated server from the isolated bundle directory.
    const from = serverLog.all.length;
    const connected = Bun.spawn([binary, "--connect", ADDRESS], {
      cwd: isolatedNativeDir,
      env: cleanEnv(),
      stdout: "pipe",
      stderr: "pipe",
    });
    nativeRelease = connected;
    const connectedErr = new Lines(connected.stderr as ReadableStream<Uint8Array>);
    try {
      const joined = await serverLog.wait(
        /connection \d+ joined as player (\d+)/,
        "the exported native client joining the exported server",
        20_000,
        from,
      );
      const player = joined[1];
      await connectedErr.wait(
        new RegExp(`^Log: Joined ${ADDRESS.replaceAll(".", "\\.")} as player ${player}$`),
        "the exported native client confirming join",
        10_000,
      );
      const earlyExit = await Promise.race([
        connected.exited.then((code) => code),
        Bun.sleep(1_000).then(() => undefined),
      ]);
      expect(earlyExit).toBeUndefined();
      expect(connectedErr.all.filter((line) => !line.startsWith("Log:"))).toEqual([]);
    } finally {
      await terminate(connected);
      nativeRelease = undefined;
    }
  } finally {
    rmSync(isolatedNativeDir, { recursive: true, force: true });
    isolatedNativeDir = undefined;
  }
}, RUN);

function expectSamePicture(page: Page, name: string, expected: Image, errors: string[]) {
  return expectScreenshot(page, name, (image) => {
    const differences = changed(image, expected, COMPOSITION);
    return differences <= 50 ? [] : [`${differences} changed pixels in the room and HUD`];
  }, errors);
}

function edit(path: string, from: string, to: string) {
  const file = join(WORK, path);
  const content = readFileSync(file, "utf8");
  if (!content.includes(from)) throw new Error(`Cannot find ${from} for the edit in ${path}`);
  writeFileSync(file, content.replace(from, to));
}

// Keep the crate's embedded textures but substitute a shorter model at the
// same path. Rewrite the GLB JSON chunk, leaving its binary chunk intact.
function replaceCrate() {
  const path = join(WORK, "game", "props", "crate.glb");
  const file = readFileSync(path);
  const jsonEnd = 20 + file.readUInt32LE(12);
  const document = JSON.parse(file.toString("utf8", 20, jsonEnd));
  document.nodes[0].scale = [0.55, 0.38, 0.55];
  document.nodes[0].translation[1] *= 0.38;
  const json = Buffer.from(JSON.stringify(document));
  const chunk = Buffer.alloc(Math.ceil(json.length / 4) * 4, 0x20);
  json.copy(chunk);
  const header = Buffer.from(file.subarray(0, 20));
  header.writeUInt32LE(file.length - jsonEnd + header.length + chunk.length, 8);
  header.writeUInt32LE(chunk.length, 12);
  writeFileSync(path, Buffer.concat([header, chunk, file.subarray(jsonEnd)]));
}

test("An agent inspects and edits the running 3D room through MCP", async () => {
  const starting = mcp.json("start_process", { role: "web" });
  const { id, url } = await until("the authoring page's address", async () => {
    const { processes } = await mcp.json("list_processes");
    return processes.find((process: { role: string; url?: string }) => process.role === "web" && process.url);
  }, 120_000);
  const { page, errors } = await openPage(browser!, WIDTH, HEIGHT);
  await page.goto(url);
  await starting;
  await until("the authoring page connecting to MCP", async () => {
    const { processes } = await mcp.json("list_processes");
    return processes.some((process: { id: string; connected: boolean }) => process.id === id && process.connected)
      ? true : undefined;
  });
  await mcp.tool("pause", { process: id });
  const paused = await mcp.json("scene_info", { process: id });
  expect(paused.paused).toBe(true);
  const view = await mcp.json("inspect_entity", { process: id, entity: paused.active_camera3d });
  expect(view.components).toMatchObject({
    camera3d: { fov_y: 42 },
    transform3d: { position: { x: 0, y: 6.7, z: 5.7 } },
  });
  const { entities: [hinge] } = await mcp.json("query_entities", { process: id, component: "gate" });
  const before = await mcp.json("inspect_entity", { process: id, entity: hinge.id });
  expect(before.components).toMatchObject({
    gate: { open: false },
    transform3d: { position: { x: -0.51, y: 0, z: -0.5 }, rotation: { y: 0.08 } },
  });

  async function step(action: string) {
    await input(id, action, "tap");
    await mcp.tool("step", { process: id, ticks: 2 });
  }

  await step("move_right");
  await step("move_up");
  const opened = await expectRoomState(id, 2, -1, 1, true);
  expect(opened.hinge).toBeCloseTo(Math.PI / 2, 5);
  expect((await mcp.json("scene_info", { process: id })).tick).toBe(paused.tick + 4);
  const original = await expectScreenshot(
    () => mcp.screenshot(id), "switch-room-authored-open", (image) => room(image, [301, 354], true),
  );
  await expectSamePicture(page, "switch-room-authored-page", original, errors);

  edit("game/main.prefab.ron", "position: (-1.0, 0.08, 1.0)", "position: (1.0, 0.08, 1.0)");
  replaceCrate();
  edit("game/gate.behaviour.nybl", "1.570796", "1.05");
  // The first screenshot after these writes must pick up the relocated
  // switch and the replacement GLB, even while the simulation is paused.
  const edited = decode(await mcp.screenshot(id));
  expect(mint(edited.pixel(497, 369))).toBe(true);
  expect(changed(edited, original, PROP)).toBeGreaterThan(500);
  expect(hasCrateTexture(edited)).toBe(true);
  expect(changed(edited, original, HUD)).toBe(0);
  expect(await readRoom(id)).toEqual(opened);
  await expectSamePicture(page, "switch-room-authored-reloaded", edited, errors);

  await step("move_right");
  const next = await expectRoomState(id, 3, 0, 1, true);
  expect(next.hinge).toBeCloseTo(Math.PI / 2, 5);
  await step("move_right");
  const revised = await expectRoomState(id, 4, 1, 1, true);
  expect(revised.hinge).toBeCloseTo(1.05, 5);
  const finished = await expectScreenshot(() => mcp.screenshot(id), "switch-room-authored-new-switch", (image) => {
    const wrong = [];
    if (!mint(image.pixel(499, 354))) wrong.push("piece missing at the relocated switch");
    if (changed(image, edited, HINGE) < 100) wrong.push("door did not swing to the revised angle");
    if (changed(image, edited, HUD) < 20) wrong.push("move count did not change");
    return wrong;
  });
  await expectSamePicture(page, "switch-room-authored-final-page", finished, errors);
  expect(errors).toEqual([]);
  await page.close();
}, RUN);
