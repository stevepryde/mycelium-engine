// Authoring Pong in a browser tab as an agent does it, through the dev
// host's MCP endpoint alone: a browser role starts as a page, the page joins
// the control channel, and hot reload and the game's tools work against it.
// Expected pixels come from Pong's content as in `games.test.ts` (world
// (x, y) is canvas pixel (x + 480, y + 270)); messages from the dev host's
// and the engine's READMEs.
//
// The test edits the game, so it works on a copy of `examples/pong` in
// `browser/work/pong` (git-ignored), made afresh each run, whose dev host
// listens on 7821 and whose server on 7823: no port another test file uses.
import { afterAll, beforeAll, expect, test } from "bun:test";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Browser, Page } from "playwright";
import {
  count,
  decode,
  type Expectation,
  expectPixels,
  expectScreenshot,
  expectShot,
  hex,
  launch,
  type Mcp,
  openPage,
  REPO,
  run,
  startDevHost,
} from "./harness";

const BUILD = 900_000;
const RUN = 120_000;
const WORK = join(import.meta.dir, "work", "pong");
const MCP_PORT = 7821;
const GAME_PORT = 7823;
const SERVER = `127.0.0.1:${GAME_PORT}`;

// examples/pong/game: main.prefab.ron, the paddle, dash and wall prefabs.
const PONG = {
  background: hex("#101418"),
  court: hex("#2a3440"),
  left: hex("#4fc3f7"),
  right: hex("#ff8a65"),
};
// Wall colours the test gives court/wall.prefab.ron, unlike any other.
const EDITED_WALL = "#c0ca33";
const EDITED_AGAIN = "#8e24aa";

// The paddles (14 x 90) at (-440, 0) and (440, 0), the walls 8 thick at
// y = -266 and 266, a dash (4 x 18) every 30 down the centre line. The ball
// rests on the dash at (0, 0), which is not sampled.
const COURT: Expectation[] = [
  { at: [40, 270], color: PONG.left, what: "left paddle" },
  { at: [920, 270], color: PONG.right, what: "right paddle" },
  { at: [480, 180], color: PONG.court, what: "centre line dash" },
  { at: [480, 195], color: PONG.background, what: "gap between dashes" },
  { at: [200, 4], color: PONG.court, what: "top wall" },
  { at: [200, 536], color: PONG.court, what: "bottom wall" },
  { at: [200, 270], color: PONG.background, what: "court" },
];

// A paddle moves at 480 a second until a wall stops it: its 90 then spans
// 8..98 from the top wall, or 442..532 from the bottom one. 120 steps of a
// 60th of a second take it from either wall to the other.
const TOP = 30;
const BOTTOM = 510;
const ACROSS = 120;
const leftPaddleAt = (y: number): Expectation[] => [
  { at: [40, y], color: PONG.left, what: `left paddle at y ${y}` },
  { at: [40, y === TOP ? BOTTOM : TOP], color: PONG.background, what: "the left paddle's other end of the court" },
];
const walls = (color: string): Expectation[] => [
  { at: [200, 4], color: hex(color), what: `top wall in ${color}` },
  { at: [760, 536], color: hex(color), what: `bottom wall in ${color}` },
];

// The status line over a client is drawn along the bottom left of its
// canvas, from 26 above the bottom edge (mycelium-engine's client_tools.rs):
// what the agent is doing, on a dark box. Above it the picture is the game's.
const STATUS_BOX = [0, 516, 120, 14];
const ABOVE_STATUS = 512;
const STATUS_PIXELS = STATUS_BOX[2] * STATUS_BOX[3];

// The reasons a stopped page shows (mycelium-dev's README, Pages).
const STOPPED = "Stopped: the dev host stopped this page";
const REPLACED = "Stopped: this page was opened in another tab";

const PADDLE_SCRIPT = "game/paddle/paddle.behaviour.nybl";
const WALL_PREFAB = "game/court/wall.prefab.ron";

let devHost: ReturnType<typeof Bun.spawn> | undefined;
let mcp: Mcp;
let browser: Browser | undefined;
/// The pages the test opened, closed at the end.
const pages: Page[] = [];

/// `text` with `from` replaced by `to`, failing when it does not hold `from`.
function replaced(text: string, from: string, to: string): string {
  if (!text.includes(from)) throw new Error(`no ${JSON.stringify(from)} to replace`);
  return text.replaceAll(from, to);
}

/// The file at `path` in the copy.
function read(path: string): string {
  return readFileSync(join(WORK, path), "utf8");
}

/// Write the file at `path` in the copy, as an agent's edit does.
function write(path: string, text: string) {
  writeFileSync(join(WORK, path), text);
}

/// Copy `examples/pong` to `WORK`: its game, its shells, the engine by
/// absolute path, and its ports moved.
function copyPong() {
  const source = join(REPO, "examples", "pong");
  rmSync(WORK, { recursive: true, force: true });
  mkdirSync(WORK, { recursive: true });
  for (const entry of ["game", "shells", "Cargo.toml", "Cargo.lock", "myce.ron"]) {
    if (existsSync(join(source, entry))) cpSync(join(source, entry), join(WORK, entry), { recursive: true });
  }
  write("Cargo.toml", replaced(read("Cargo.toml"), "../../crates/", `${join(REPO, "crates")}/`));
  const ports = replaced(read("myce.ron"), "mcp_port: 7811", `mcp_port: ${MCP_PORT}`);
  write("myce.ron", replaced(ports, "7813", String(GAME_PORT)));
}

beforeAll(async () => {
  copyPong();
  // What the dev host builds for the roles started here, so that a first
  // build counts against this, not against a tool call.
  run(["cargo", "build", "-p", "dev"], WORK);
  run(["cargo", "build", "-p", "server", "--features", "editor"], WORK);
  run(["cargo", "build", "-p", "client", "--features", "editor", "--target", "wasm32-unknown-unknown"], WORK);
  ({ child: devHost, mcp } = await startDevHost(WORK));
  browser = await launch();
}, BUILD);

afterAll(async () => {
  const bounded = (work: Promise<unknown> | undefined) =>
    Promise.race([work?.catch(() => {}), Bun.sleep(10_000).then(() => "timed out")]);
  await bounded(browser?.close());
  if (devHost) {
    // Ctrl-C: the dev host kills the server it started as it exits.
    devHost.kill("SIGINT");
    if ((await bounded(devHost.exited)) === "timed out") devHost.kill("SIGKILL");
  }
}, 60_000);

/// Call `get` until it gives something, failing with `what` after `timeout` ms.
async function until<T>(what: string, get: () => Promise<T | undefined>, timeout = 20_000): Promise<T> {
  const deadline = Date.now() + timeout;
  for (;;) {
    const value = await get();
    if (value) return value;
    if (Date.now() > deadline) throw new Error(`${what}: not within ${timeout} ms`);
    await Bun.sleep(100);
  }
}

type Status = { id: string; role: string; state: string; pid: number | null; connected: boolean; url?: string };

async function status(id: string): Promise<Status> {
  const { processes } = await mcp.json("list_processes");
  return processes.find((process: Status) => process.id === id);
}

/// Start a browser role as an agent does, and open its page in a new tab, as
/// the person's browser would: the address is read from the process's status
/// while `start_process`, which waits for the page to connect, is pending.
async function startPage(role: string) {
  const starting = mcp.json("start_process", { role });
  const listed = await until(`a running ${role} process`, async () => {
    const { processes } = await mcp.json("list_processes");
    return processes.find((process: Status) => process.role === role && process.state === "running") as Status;
  }, 120_000);
  const tab = await openPage(browser!, 960, 540);
  pages.push(tab.page);
  await tab.page.goto(listed.url!);
  const started: Status = await starting;
  return { listed, started, ...tab };
}

/// What the page shows in place of the game, once it shows anything.
function notice(page: Page): Promise<string | null> {
  return page.getByRole("alert").textContent();
}

/// Hold `action` on `process` for `ticks` steps, then let go.
async function hold(process: string, action: string, ticks: number) {
  await mcp.tool("inject_input", { process, action, state: "press" });
  await mcp.tool("step", { process, ticks });
  await mcp.tool("inject_input", { process, action, state: "release" });
  await mcp.tool("step", { process, ticks: 1 });
}

let web: Awaited<ReturnType<typeof startPage>>;
const WEB = "web-1";

test(
  "A browser role starts as a page with an address and no pid, and the page opened there is that process",
  async () => {
    web = await startPage("web");
    expect(web.listed).toMatchObject({ id: WEB, role: "web", state: "running", pid: null, connected: false });
    // start_process returns once the page has connected, or after 10 s.
    const joined = web.started.connected ? web.started : await until("the page connecting", async () => {
      const now = await status(WEB);
      return now.connected ? now : undefined;
    });
    expect(joined).toMatchObject({ id: WEB, pid: null, connected: true, url: web.listed.url });
    // The page is that process: a standalone game answering for it.
    const info = await mcp.json("scene_info", { process: WEB });
    expect(info.role).toBe("standalone");
    await expectPixels(web.page, "authoring-page", COURT, web.errors);
    await web.page.evaluate(() => {
      (window as unknown as { marker: string }).marker = "first load";
    });
  },
  RUN,
);

/// The marker set on the page's `window` when it first loaded, gone once
/// the page has loaded again.
function marker(page: Page): Promise<string | undefined> {
  return page.evaluate(() => (window as unknown as { marker?: string }).marker);
}

test(
  "screenshot over MCP is the page's game without the status line the page shows",
  async () => {
    await mcp.tool("pause", { process: WEB });
    // The scene from its start: paddles in the middle, the ball at rest.
    await mcp.tool("load_scene", { process: WEB, scene: "main" });
    const shot = await mcp.screenshot(WEB);
    await expectShot(shot, "authoring-mcp-paused", COURT);
    const image = decode(shot);
    expect(count(image, STATUS_BOX, PONG.background)).toBe(STATUS_PIXELS);
    // The page shows the same court, under "Paused by the agent".
    await expectScreenshot(web.page, "authoring-page-paused", (page) => {
      const wrong: string[] = [];
      const plain = count(page, STATUS_BOX, PONG.background);
      if (plain > STATUS_PIXELS / 2) wrong.push(`${plain} of ${STATUS_PIXELS} pixels under the status line are the court`);
      let differ = 0;
      for (let y = 0; y < ABOVE_STATUS; y++) {
        for (let x = 0; x < 960; x++) {
          const [a, b] = [image.pixel(x, y), page.pixel(x, y)];
          if (a.some((channel, i) => Math.abs(channel - b[i]) > 3)) differ++;
        }
      }
      if (differ > 0) wrong.push(`${differ} pixels above the status line differ from the MCP screenshot`);
      return wrong;
    }, web.errors);
  },
  RUN,
);

test(
  "inject_input moves a paddle, and an edited prefab is in the very next screenshot, with the page and its state kept",
  async () => {
    await hold(WEB, "left_up", ACROSS);
    await expectShot(await mcp.screenshot(WEB), "authoring-mcp-paddle-up", leftPaddleAt(TOP));
    await expectPixels(web.page, "authoring-page-paddle-up", leftPaddleAt(TOP), web.errors);

    // AUTH-14: the call right after the write sees it.
    write(WALL_PREFAB, replaced(read(WALL_PREFAB), "#2a3440", EDITED_WALL));
    await expectShot(await mcp.screenshot(WEB), "authoring-mcp-wall-edited", [
      ...walls(EDITED_WALL),
      { at: [480, 180], color: PONG.court, what: "centre line dash, another prefab" },
      ...leftPaddleAt(TOP),
    ]);
    const { last_reload } = await mcp.json("reload_status", { process: WEB });
    expect(last_reload.changed).toEqual([WALL_PREFAB]);
    expect(last_reload.reloaded).toEqual(["prefab `wall`"]);
    await expectPixels(web.page, "authoring-page-wall-edited", [...walls(EDITED_WALL), ...leftPaddleAt(TOP)], web.errors);
    expect(await marker(web.page)).toBe("first load");
  },
  RUN,
);

// The left paddle's keys, swapped, with a print: the edit a behaviour gets.
const STEER = 'direction = action_value("left_down") - action_value("left_up")';
const SWAPPED = 'direction = action_value("left_up") - action_value("left_down")\n            print("left keys swapped")';
const LEFT_TEST = "paddle::test_left_paddle_moves_with_w_and_s_and_stops_at_the_top";

test(
  "An edited behaviour changes what the game does, its print reaches read_logs, and the game's tests see it",
  async () => {
    const original = read(PADDLE_SCRIPT);
    write(PADDLE_SCRIPT, replaced(original, STEER, SWAPPED));
    // W now moves the left paddle down.
    await hold(WEB, "left_up", ACROSS);
    await expectShot(await mcp.screenshot(WEB), "authoring-mcp-keys-swapped", leftPaddleAt(BOTTOM));
    const { last_reload } = await mcp.json("reload_status", { process: WEB });
    expect(last_reload.changed).toEqual([PADDLE_SCRIPT]);
    expect(last_reload.reloaded).toEqual(["behaviour `paddle`"]);
    const logs = (await mcp.tool("read_logs", { process: WEB }))[0].text ?? "";
    expect(logs.split("\n")).toContain("[info] left keys swapped");

    // The page runs the game's tests on what it now holds: the left
    // paddle's test fails, as it would natively.
    const report = await mcp.json("run_tests", { process: WEB });
    const left = report.tests.find((test: { name: string }) => test.name === LEFT_TEST);
    expect(left?.passed).toBe(false);
    expect(await marker(web.page)).toBe("first load");
  },
  RUN,
);

test(
  "A script that does not parse leaves the game running and is reported with file and line; fixing it loads it",
  async () => {
    const working = read(PADDLE_SCRIPT);
    const broken = `${working}\npub fn broken( {\n`;
    const line = broken.split("\n").indexOf("pub fn broken( {") + 1;
    write(PADDLE_SCRIPT, broken);
    const { failing } = await mcp.json("reload_status", { process: WEB });
    expect(failing).toHaveLength(1);
    expect(failing[0]).toStartWith(`${PADDLE_SCRIPT}:${line}: `);
    const errors = (await mcp.tool("read_logs", { process: WEB, errors_only: true }))[0].text ?? "";
    expect(errors).toContain(`error ${PADDLE_SCRIPT}:${line}: `);
    // The last version that loaded still runs: S moves the left paddle up.
    await hold(WEB, "left_down", ACROSS);
    await expectShot(await mcp.screenshot(WEB), "authoring-mcp-broken-script", leftPaddleAt(TOP));

    // Pong's own script again: S moves it down, and every test passes.
    write(PADDLE_SCRIPT, readFileSync(join(REPO, "examples", "pong", PADDLE_SCRIPT), "utf8"));
    const fixed = await mcp.json("reload_status", { process: WEB });
    expect(fixed.failing ?? []).toEqual([]);
    expect(fixed.last_reload.reloaded).toEqual(["behaviour `paddle`"]);
    await hold(WEB, "left_down", ACROSS);
    await expectShot(await mcp.screenshot(WEB), "authoring-mcp-script-fixed", leftPaddleAt(BOTTOM));
    const report = await mcp.json("run_tests", { process: WEB });
    expect(report.failed ?? 0).toBe(0);
    expect(report.tests.find((test: { name: string }) => test.name === LEFT_TEST)?.passed).toBe(true);
    expect(await marker(web.page)).toBe("first load");
  },
  RUN,
);

test(
  "restart_process loads the page again under the same id, with the files as they are now",
  async () => {
    const restarted = await mcp.json("restart_process", { process: WEB });
    expect(restarted).toMatchObject({ id: WEB, pid: null, connected: true, url: web.listed.url });
    expect(await marker(web.page)).toBeUndefined();
    // A new game: the paddles in the middle, the wall as edited.
    await expectPixels(web.page, "authoring-page-restarted", [...COURT.slice(0, 2), ...walls(EDITED_WALL)], web.errors);
    expect((await mcp.json("scene_info", { process: WEB })).paused).toBe(false);
  },
  RUN,
);

test(
  "A second tab at the address replaces the first, and stop_process stops it",
  async () => {
    const second = await openPage(browser!, 960, 540);
    pages.push(second.page);
    await second.page.goto(web.listed.url!);
    expect(await notice(web.page)).toBe(REPLACED);
    await mcp.tool("pause", { process: WEB });
    await expectPixels(second.page, "authoring-second-tab", walls(EDITED_WALL), second.errors);
    expect(await status(WEB)).toMatchObject({ state: "running", connected: true });

    const stopped = await mcp.json("stop_process", { process: WEB });
    expect(stopped).toMatchObject({ id: WEB, state: "exited", exit: "stopped", connected: false });
    expect(await notice(second.page)).toBe(STOPPED);
    expect(await mcp.error("scene_info", { process: WEB })).toContain("gone");
  },
  RUN,
);

test(
  "A browser client joins the dev host's server, and both reload an edit",
  async () => {
    const server = await mcp.json("start_process", { role: "server" });
    expect(server).toMatchObject({ id: "server-1", connected: true });
    const client = await startPage("web-client");
    const id = client.listed.id;
    const joined = `Joined ${SERVER} as player 1`;
    const info = await until("the browser client joining", async () => {
      const now = await mcp.json("scene_info", { process: id });
      return now.connection === joined ? now : undefined;
    });
    expect(info.role).toBe("client");
    await expectPixels(client.page, "authoring-client-joined", [...COURT.slice(0, 2), ...walls(EDITED_WALL)], client.errors);

    write(WALL_PREFAB, replaced(read(WALL_PREFAB), EDITED_WALL, EDITED_AGAIN));
    for (const process of ["server-1", id]) {
      const { last_reload } = await mcp.json("reload_status", { process });
      expect(last_reload.changed).toEqual([WALL_PREFAB]);
    }
    // The server changes the walls and sends them; the client stays joined.
    await expectPixels(client.page, "authoring-client-reloaded", walls(EDITED_AGAIN), client.errors);
    await until("the browser client joined after the edit", async () => {
      const now = await mcp.json("scene_info", { process: id });
      return now.connection === joined ? now : undefined;
    });
  },
  RUN,
);
