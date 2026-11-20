// Two-player Pong over the network: Pong's exported server, a native client
// started by Pong's dev host and Pong's web export in a browser play one
// match. Every expected pixel and text comes from the game's content
// (`examples/pong/game`, as in `games.test.ts`: world (x, y) is canvas
// pixel (x + 480, y + 270) on both clients), from `myce.ron`, or from what
// the engine documents a client shows and a server logs.
//
// The native client is the dev host's `client` role, an editor build of the
// same client shell, driven and observed over MCP: an exported native
// client has no control channel. `myce.ron` points that role at
// 127.0.0.1:7813, so the exported server listens there, as the guide runs
// it (`./pong-server --port 7813`), rather than on a free port.
import { afterAll, beforeAll, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import type { Browser, Page } from "playwright";
import {
  count,
  decode,
  type Expectation,
  expectPixels,
  expectScreenshot,
  exportGame,
  hex,
  type Image,
  launch,
  myceExecutable,
  openPage,
  REPO,
  run,
  serve,
  TARGET_DIR,
} from "./harness";

const BUILD = 900_000;
const RUN = 120_000;
const PROJECT = join(REPO, "examples", "pong");

// myce.ron: the `client` role's `--connect` argument.
const ADDRESS = /"client":\s*\([^)]*"--connect",\s*"([^"]+)"/.exec(readFileSync(join(PROJECT, "myce.ron"), "utf8"))?.[1];
if (!ADDRESS) throw new Error("myce.ron names no address for the client role");
const PORT = Number(ADDRESS.split(":").at(-1));

// examples/pong/game: main.prefab.ron, the paddle, dash, wall, ball and
// score label prefabs.
const PONG = {
  background: hex("#101418"),
  court: hex("#2a3440"),
  left: hex("#4fc3f7"),
  right: hex("#ff8a65"),
};

// The paddles (14 x 90) at (-440, 0) and (440, 0), the walls 8 thick at
// y = -266 and 266, a dash (4 x 18) every 30 down the centre line.
const COURT: Expectation[] = [
  { at: [40, 270], color: PONG.left, what: "left paddle" },
  { at: [920, 270], color: PONG.right, what: "right paddle" },
  { at: [480, 180], color: PONG.court, what: "centre line dash" },
  { at: [480, 195], color: PONG.background, what: "gap between dashes" },
  { at: [200, 4], color: PONG.court, what: "top wall" },
  { at: [200, 536], color: PONG.court, what: "bottom wall" },
  { at: [200, 270], color: PONG.background, what: "court" },
];

// A client that has not joined draws why over the middle of its canvas, on
// a dark box: where the court shows beside the ball, nothing covers it.
const NO_MESSAGE: Expectation[] = [
  { at: [400, 270], color: PONG.background, what: "court left of the middle, under no message" },
  { at: [560, 270], color: PONG.background, what: "court right of the middle, under no message" },
];

// A paddle moves at 480 a second until a wall stops it: its 90 then spans
// 8..98 from the top wall, or 442..532 from the bottom one.
const TOP = 30;
const BOTTOM = 510;

// The scores are 72 high, centred on (-120, -200) and (120, -200).
const SCORES: [number[], [number, number, number]][] = [
  [[300, 20, 120, 100], PONG.left],
  [[540, 20, 120, 100], PONG.right],
];

/// Where each score's colour shows, as a pattern of pixels: a new digit
/// changes it.
function ink(image: Image): boolean[][] {
  return SCORES.map(([[left, top, width, height], color]) => {
    const at: boolean[] = [];
    for (let y = top; y < top + height; y++) {
      for (let x = left; x < left + width; x++) at.push(count(image, [x, y, 1, 1], color) === 1);
    }
    return at;
  });
}

/// The lines a process writes to one of its streams, kept as they come.
class Lines {
  readonly all: string[] = [];
  private closed = false;

  constructor(stream: ReadableStream<Uint8Array>) {
    void this.read(stream);
  }

  private async read(stream: ReadableStream<Uint8Array>) {
    const decoder = new TextDecoder();
    let rest = "";
    for await (const chunk of stream) {
      rest += decoder.decode(chunk, { stream: true });
      const lines = rest.split("\n");
      rest = lines.pop() ?? "";
      this.all.push(...lines);
    }
    if (rest) this.all.push(rest);
    this.closed = true;
  }

  /// The first line from index `from` on that matches `pattern`, waiting up
  /// to `timeout` ms for it to be written.
  async wait(pattern: RegExp, what: string, timeout: number, from = 0): Promise<RegExpMatchArray> {
    const deadline = Date.now() + timeout;
    for (;;) {
      for (const line of this.all.slice(from)) {
        const found = line.match(pattern);
        if (found) return found;
      }
      if (this.closed || Date.now() > deadline) {
        const ended = this.closed ? "the stream ended" : `not within ${timeout} ms`;
        throw new Error([`${what}: ${ended}; it wrote:`, ...this.all.slice(-40)].join("\n"));
      }
      await Bun.sleep(25);
    }
  }
}

type Content = { type: string; text?: string; data?: string };

/// An MCP session with a dev host: streamable HTTP, JSON-RPC.
class Mcp {
  private session = "";
  private id = 0;

  constructor(private readonly url: string) {}

  private async post(message: object): Promise<Response> {
    const headers: Record<string, string> = {
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
    };
    if (this.session) headers["mcp-session-id"] = this.session;
    const response = await fetch(this.url, { method: "POST", headers, body: JSON.stringify(message) });
    if (!response.ok) throw new Error(`MCP ${response.status}: ${await response.text()}`);
    return response;
  }

  async open() {
    const init = await this.post({
      jsonrpc: "2.0",
      id: 0,
      method: "initialize",
      params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "browser-tests", version: "0" } },
    });
    await init.text();
    this.session = init.headers.get("mcp-session-id") ?? "";
    if (!this.session) throw new Error("the dev host gave no MCP session");
    await (await this.post({ jsonrpc: "2.0", method: "notifications/initialized" })).text();
  }

  /// Call a tool; its content, or an error with the tool's message.
  async tool(name: string, args: object = {}): Promise<Content[]> {
    const id = ++this.id;
    const body = await (
      await this.post({ jsonrpc: "2.0", id, method: "tools/call", params: { name, arguments: args } })
    ).text();
    // The answer comes as server-sent events, or as one JSON body.
    const messages = body
      .split("\n")
      .filter((line) => line.startsWith("data:"))
      .map((line) => line.slice(5).trim());
    if (messages.length === 0) messages.push(body);
    const reply = messages
      .filter((text) => text.startsWith("{"))
      .map((text) => JSON.parse(text))
      .find((message) => message.id === id);
    if (!reply) throw new Error(`${name}: no answer in ${body.slice(0, 500)}`);
    if (reply.error) throw new Error(`${name}: ${JSON.stringify(reply.error)}`);
    const content: Content[] = reply.result.content;
    if (reply.result.isError) {
      throw new Error(`${name} ${JSON.stringify(args)}: ${content.map((part) => part.text).join("\n")}`);
    }
    return content;
  }

  async json(name: string, args: object = {}) {
    return JSON.parse((await this.tool(name, args))[0].text ?? "");
  }
}

let server: ReturnType<typeof Bun.spawn> | undefined;
let serverLog: Lines;
let devHost: ReturnType<typeof Bun.spawn> | undefined;
let devHostLog: Lines;
let mcp: Mcp | undefined;
let native = "";
let nativePid = 0;
let web: ReturnType<typeof serve> | undefined;
let browser: Browser | undefined;

beforeAll(async () => {
  const exported = exportGame("examples/pong", "server");
  const page = exportGame("examples/pong", "web");
  // What the dev host builds when it starts, so that a first build counts
  // against this, not against a tool call.
  run(["cargo", "build", "-p", "dev"], PROJECT);
  run(["cargo", "build", "-p", "client", "--features", "editor"], PROJECT);

  // The exported server alone: run from its directory, with nothing of a
  // dev host in its environment.
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith("MYCELIUM_")));
  server = Bun.spawn([join(exported, "pong-server"), "--port", String(PORT)], {
    cwd: exported,
    env,
    stdout: "pipe",
    stderr: "inherit",
  });
  serverLog = new Lines(server.stdout as ReadableStream<Uint8Array>);
  const ready = await serverLog.wait(/server listening on port (\d+)/, "the exported server's ready line", 20_000);
  expect(Number(ready[1])).toBe(PORT);

  devHost = Bun.spawn([myceExecutable(), "dev"], {
    cwd: PROJECT,
    env: { ...process.env, CARGO_TARGET_DIR: TARGET_DIR },
    stdout: "inherit",
    stderr: "pipe",
  });
  devHostLog = new Lines(devHost.stderr as ReadableStream<Uint8Array>);
  const endpoint = await devHostLog.wait(/MCP endpoint at (http:\S+)/, "Pong's dev host", 120_000);
  mcp = new Mcp(endpoint[1]);
  await mcp.open();

  web = serve(page);
  browser = await launch();
}, BUILD);

afterAll(async () => {
  // Each step is bounded, so that one that hangs cannot keep the rest from
  // stopping what the test started.
  const bounded = (work: Promise<unknown> | undefined) =>
    Promise.race([work?.catch(() => {}), Bun.sleep(10_000).then(() => "timed out")]);
  await bounded(browser?.close());
  web?.stop();
  if (devHost) {
    // Ctrl-C: the dev host kills the processes it started as it exits.
    devHost.kill("SIGINT");
    if ((await bounded(devHost.exited)) === "timed out") {
      devHost.kill("SIGKILL");
      // Killed, it leaves its children running.
      try {
        if (nativePid) process.kill(nativePid, "SIGKILL");
      } catch {
        // Already gone.
      }
    }
  }
  server?.kill();
  await bounded(server?.exited);
}, 60_000);

/// A screenshot of the native client's window.
async function nativeShot(): Promise<Uint8Array> {
  const image = (await mcp!.tool("screenshot", { process: native })).find((part) => part.type === "image");
  if (!image?.data) throw new Error("the native client's screenshot has no image");
  return Buffer.from(image.data, "base64");
}

/// The native client's texts, as the scene places them: the left and right
/// scores at x = -120 and 120, the scoreboard's message at x = 0.
async function nativeTexts(): Promise<{ left: string; right: string; message: string }> {
  const code = `
let texts = []
for id in find("text") {
    texts.push([get(id, "transform").position.x, get(id, "text").text])
}
texts`;
  const { value } = await mcp!.json("eval", { process: native, code });
  const at = (x: number) => (value as [number, string][]).find(([position]) => position === x)?.[1] ?? "";
  return { left: at(-120), right: at(120), message: at(0) };
}

/// Wait until the native client's texts satisfy `ok`; fail with the last
/// ones after `timeout` ms.
async function expectTexts(what: string, ok: (texts: Awaited<ReturnType<typeof nativeTexts>>) => boolean, timeout = 20_000) {
  const deadline = Date.now() + timeout;
  for (;;) {
    const texts = await nativeTexts();
    if (ok(texts)) return texts;
    if (Date.now() > deadline) throw new Error(`native client, ${what}: it shows ${JSON.stringify(texts)}`);
    await Bun.sleep(100);
  }
}

function inject(action: string, state: "press" | "release" | "tap") {
  return mcp!.tool("inject_input", { process: native, action, state });
}

/// The page's console, where a client logs each change in where its session
/// stands, as `Log: <change>`.
function consoleLines(page: Page): Lines {
  const stream = new TransformStream<Uint8Array, Uint8Array>();
  const writer = stream.writable.getWriter();
  const encoder = new TextEncoder();
  page.on("console", (message) => void writer.write(encoder.encode(`${message.text()}\n`)));
  page.on("close", () => void writer.close());
  return new Lines(stream.readable);
}

test(
  "A native client and a browser client play Pong on the exported server, each steering their own paddle",
  async () => {
    // The native client joins first, so it is player 1, who steers the left
    // paddle once two play; the browser joins second as player 2.
    const started = await mcp!.json("start_process", { role: "client" });
    native = started.id;
    nativePid = started.pid;
    expect(started.connected).toBe(true);
    await mcp!.tool("block_real_input", { process: native });
    const joined = `Joined ${ADDRESS} as player 1`;
    let info = await mcp!.json("scene_info", { process: native });
    for (const deadline = Date.now() + 20_000; info.connection !== joined && Date.now() < deadline; ) {
      await Bun.sleep(100);
      info = await mcp!.json("scene_info", { process: native });
    }
    // Joining at all proves the dev client's game/ hashes as the exported
    // server's bundle does (which leaves the game's tests out).
    expect(info.role).toBe("client");
    expect(info.connection).toBe(joined);
    expect(info.players).toEqual([1]);
    await serverLog.wait(/connection \d+ joined as player 1/, "the server: the native client joining", 1_000);

    const { page, errors } = await openPage(browser!, 960, 540);
    const log = consoleLines(page);
    await page.goto(`${web!.url}?connect=${ADDRESS}`);
    await log.wait(new RegExp(`^Log: Joined ${ADDRESS} as player 2$`), "the browser client joining", 20_000);
    await serverLog.wait(/connection \d+ joined as player 2/, "the server: the browser client joining", 1_000);
    await expectPixels(page, "multiplayer-browser-joined", [...COURT, ...NO_MESSAGE], errors);
    await expectPixels(nativeShot, "multiplayer-native-joined", [...COURT, ...NO_MESSAGE]);

    // Player 2's W, the key that alone would steer the left paddle, moves
    // their own right paddle, as the native client shows; the left one stays.
    await page.keyboard.down("KeyW");
    await expectPixels(nativeShot, "multiplayer-native-sees-browser-steer", [
      { at: [920, TOP], color: PONG.right, what: "right paddle against the top wall" },
      { at: [920, 270], color: PONG.background, what: "where the right paddle was" },
      { at: [40, 270], color: PONG.left, what: "left paddle, not moved" },
    ]);
    await page.keyboard.up("KeyW");
    // Player 1's down arrow, which alone would steer the right paddle, moves
    // their own left paddle, as the browser shows; the right one stays.
    await inject("right_down", "press");
    await expectPixels(
      page,
      "multiplayer-browser-sees-native-steer",
      [
        { at: [40, BOTTOM], color: PONG.left, what: "left paddle against the bottom wall" },
        { at: [40, 270], color: PONG.background, what: "where the left paddle was" },
        { at: [920, TOP], color: PONG.right, what: "right paddle, still at the top" },
      ],
      errors,
    );

    // With both paddles away from the middle every serve scores, so the
    // match runs to its end (5 points, the scoreboard's target): both show
    // the winner, the browser on a box over the centre line at (0, 110).
    const ended = await expectTexts("the end of the match", ({ message }) => message.includes("player wins"), 60_000);
    expect(Math.max(Number(ended.left), Number(ended.right))).toBe(5);
    await expectScreenshot(
      page,
      "multiplayer-browser-match-over",
      (image) => (count(image, [480, 360, 1, 1], PONG.court) === 0 ? [] : ["the centre line shows through, no winner's box"]),
      errors,
    );
    // Space from the browser starts a new match for both.
    await page.keyboard.down("Space");
    await expectTexts("a new match", ({ left, right, message }) => left === "0" && right === "0" && message === "");
    await expectPixels(page, "multiplayer-browser-new-match", [
      { at: [480, 360], color: PONG.court, what: "centre line dash, no winner's box over it" },
    ]);
    await page.keyboard.up("Space");
    const before = ink(decode(await page.screenshot()));
    for (const digit of before) expect(digit.filter(Boolean).length).toBeGreaterThan(50);

    // The new scene's paddles start in the middle: each player holds theirs
    // away again. The ball rests on the middle for a second, then is served.
    await page.keyboard.down("KeyW");
    await inject("right_down", "release");
    await inject("right_down", "press");
    await expectPixels(
      page,
      "multiplayer-browser-serve",
      [
        { at: [480, 270], color: PONG.court, what: "the centre dash, which the served ball has left" },
        { at: [40, BOTTOM], color: PONG.left, what: "left paddle against the bottom wall" },
        { at: [920, TOP], color: PONG.right, what: "right paddle against the top wall" },
      ],
      errors,
    );
    // A point: one score's digit changes in the browser, and the native
    // client's score on that side is no longer 0.
    let side = -1;
    await expectScreenshot(
      page,
      "multiplayer-browser-point",
      (image) => {
        const changed = ink(image).map((digit, i) => digit.filter((on, j) => on !== before[i][j]).length);
        side = changed.findIndex((pixels) => pixels > 100);
        return side >= 0 ? [] : [`neither score changed: ${changed} pixels differ`];
      },
      errors,
    );
    await expectTexts(`a point to the ${side === 0 ? "left" : "right"}`, (texts) =>
      side === 0 ? texts.left !== "0" : texts.right !== "0",
    );
    await page.keyboard.up("KeyW");
    expect(errors).toEqual([]);

    // The browser player leaves: closing the page closes its WebSocket, and
    // the server hears it at once rather than after its 10 s timeout.
    const from = serverLog.all.length;
    await page.close();
    const left = await serverLog.wait(/player 2 left \(connection \d+\): (.*)/, "the server: the browser player leaving", 3_000, from);
    expect(left[1]).toBe("the client closed the connection");
    // Alone, player 1 has the whole keyboard: the down arrow they still hold
    // now steers the right paddle, and nothing steers the left.
    await expectPixels(nativeShot, "multiplayer-native-alone", [
      { at: [920, BOTTOM], color: PONG.right, what: "right paddle against the bottom wall" },
      { at: [920, TOP], color: PONG.background, what: "where the right paddle was" },
      { at: [40, BOTTOM], color: PONG.left, what: "left paddle, still at the bottom" },
    ]);
    await inject("right_down", "release");
  },
  RUN,
);

test(
  "A browser client whose game differs is refused, and shows the server's reason",
  async () => {
    // The web export with one file of its game edited: a bundle is the magic
    // `MYCB1`, a u32 file count, then for each file a u32 path length, the
    // path, a u64 data length and the data (mycelium-core's bundle.rs).
    const original = new Uint8Array(readFileSync(join(PROJECT, "export", "web", "game.bundle")));
    const edited = editBundle(original, "ball/ball.prefab.ron", (text) => text.replace("#f5f5f5", "#f5f5f6"));
    const { page } = await openPage(browser!, 960, 540);
    const log = consoleLines(page);
    await page.route("**/game.bundle", (route) => route.fulfill({ status: 200, body: Buffer.from(edited) }));
    const from = serverLog.all.length;
    await page.goto(`${web!.url}?connect=${ADDRESS}`);

    const refused = await log.wait(new RegExp(`^Log: Not connected to ${ADDRESS}: (.*)$`), "the refused browser client", 20_000);
    // docs/guide/multiplayer.md, "When a client is not joined".
    const reason = "This game's files differ from the server's. Play with the same version of the game as the server.";
    expect(refused[1]).toBe(reason);
    await serverLog.wait(/connection \d+ refused: (.*)/, "the server: the refusal", 1_000, from);
    // On the canvas: no court, and the reason in white on a dark box across
    // the middle.
    await expectScreenshot(page, "multiplayer-refused", (image) => {
      const wrong: string[] = [];
      if (count(image, [40, 270, 1, 1], PONG.left) === 1) wrong.push("the left paddle is drawn");
      if (count(image, [0, 0, 960, 8], PONG.court) > 0) wrong.push("the top wall is drawn");
      const white = count(image, [0, 250, 960, 40], [255, 255, 255]);
      if (white < 200) wrong.push(`${white} white pixels of text across the middle`);
      if (count(image, [200, 270, 1, 1], PONG.background) === 1) wrong.push("no box over the court at (200, 270)");
      return wrong;
    });
    expect(log.all.filter((line) => line.includes("Joined"))).toEqual([]);
    await page.close();
  },
  RUN,
);

/// `bundle` with the text of the file at `path` changed by `edit`.
function editBundle(bundle: Uint8Array, path: string, edit: (text: string) => string): Uint8Array {
  const view = new DataView(bundle.buffer, bundle.byteOffset, bundle.byteLength);
  const magic = 5;
  const files = view.getUint32(magic, true);
  const parts: Uint8Array[] = [bundle.slice(0, magic + 4)];
  let at = magic + 4;
  for (let i = 0; i < files; i++) {
    const pathLength = view.getUint32(at, true);
    const name = new TextDecoder().decode(bundle.slice(at + 4, at + 4 + pathLength));
    const dataAt = at + 4 + pathLength + 8;
    const length = Number(view.getBigUint64(at + 4 + pathLength, true));
    let data = bundle.slice(dataAt, dataAt + length);
    if (name === path) data = new TextEncoder().encode(edit(new TextDecoder().decode(data)));
    const header = new Uint8Array(4 + pathLength + 8);
    const headerView = new DataView(header.buffer);
    headerView.setUint32(0, pathLength, true);
    header.set(bundle.slice(at + 4, at + 4 + pathLength), 4);
    headerView.setBigUint64(4 + pathLength, BigInt(data.length), true);
    parts.push(header, data);
    at = dataAt + length;
  }
  return Buffer.concat(parts);
}
