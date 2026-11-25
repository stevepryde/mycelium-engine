// Shared by the browser tests: export a game, serve a web export with a
// plain static file server, open it in a WebGPU-capable Chromium and read
// pixels from a screenshot of the page; run a game's dev host and drive it
// over MCP.
import { mkdirSync } from "node:fs";
import { join, normalize, resolve } from "node:path";
import { chromium, type Browser, type Page } from "playwright";
import { PNG } from "pngjs";

export const REPO = resolve(import.meta.dir, "..");
/// Every build here shares one cargo target directory, so the engine is
/// built for the browser once.
export const TARGET_DIR = join(REPO, "target", "browser");
const SHOTS = join(import.meta.dir, "shots");

/// Run `command` in `cwd` with the shared target directory; its stdout.
export function run(command: string[], cwd: string): string {
  const result = Bun.spawnSync(command, {
    cwd,
    env: { ...process.env, CARGO_TARGET_DIR: TARGET_DIR },
    stdout: "pipe",
    stderr: "inherit",
  });
  if (result.exitCode !== 0) throw new Error(`${command.join(" ")} failed in ${cwd}`);
  return result.stdout.toString();
}

let myce: string | undefined;

/// The `myce` executable, built on first use.
export function myceExecutable(): string {
  if (!myce) {
    const messages = run(["cargo", "build", "-p", "myce", "--message-format=json"], REPO);
    myce = messages
      .split("\n")
      .filter((line) => line.startsWith("{"))
      .map((line) => JSON.parse(line))
      .find((message) => message.reason === "compiler-artifact" && message.target.name === "myce")?.executable;
    if (!myce) throw new Error("cargo did not report the myce executable");
  }
  return myce;
}

/// Export the game repository at `project` (relative to this repository)
/// for `target` as a person would, with `myce export <target>` there, and
/// return its `export/<target>/`.
export function exportGame(project: string, target: "web" | "server" | "native"): string {
  const cwd = join(REPO, project);
  run([myceExecutable(), "export", target], cwd);
  return join(cwd, "export", target);
}

/// `myce export web`: see [`exportGame`].
export function exportWeb(project: string): string {
  return exportGame(project, "web");
}

const TYPES: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript",
  ".wasm": "application/wasm",
};

/// Serve `dir` as static files under `mount` (`/`, or a sub-path ending in
/// `/`) on a free loopback port. No logic beyond mapping a directory URL to
/// its `index.html`.
export function serve(dir: string, mount = "/") {
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      const path = decodeURIComponent(new URL(request.url).pathname);
      if (!path.startsWith(mount)) return new Response("not found", { status: 404 });
      const relative = normalize(path.slice(mount.length) || "index.html");
      if (relative.startsWith("..")) return new Response("not found", { status: 404 });
      const file = Bun.file(join(dir, relative));
      if (!(await file.exists())) return new Response("not found", { status: 404 });
      const type = TYPES[relative.slice(relative.lastIndexOf("."))] ?? "application/octet-stream";
      return new Response(file, { headers: { "content-type": type } });
    },
  });
  return { url: `http://127.0.0.1:${server.port}${mount}`, stop: () => server.stop(true) };
}

/// Playwright's default headless shell exposes no WebGPU adapter on macOS;
/// the `chromium` channel is the full browser in its new headless mode,
/// which exposes the GPU's.
export function launch(): Promise<Browser> {
  return chromium.launch({ channel: "chromium" });
}

/// A page with a viewport of `width` x `height` CSS pixels at one device
/// pixel each, and everything the page reported as an error.
export async function openPage(browser: Browser, width: number, height: number) {
  const page = await browser.newPage({ viewport: { width, height }, deviceScaleFactor: 1 });
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(`page error: ${error.stack ?? error}`));
  page.on("console", (message) => {
    if (message.type() === "error") errors.push(`console error: ${message.text()}`);
  });
  return { page, errors };
}

export type Rgb = [number, number, number];
export type Expectation = { at: [number, number]; color: Rgb; what: string };

/// `#rrggbb` as the game's content writes colours.
export function hex(color: string): Rgb {
  const value = Number.parseInt(color.slice(1), 16);
  return [value >> 16, (value >> 8) & 255, value & 255];
}

/// Screenshot rounding and colour management may move a channel by a step
/// or two; the colours told apart here differ by far more.
const TOLERANCE = 3;

export function decode(png: Buffer | Uint8Array) {
  const image = PNG.sync.read(Buffer.from(png));
  return {
    width: image.width,
    height: image.height,
    pixel(x: number, y: number): Rgb {
      const i = (y * image.width + x) * 4;
      return [image.data[i], image.data[i + 1], image.data[i + 2]];
    },
  };
}

export type Image = ReturnType<typeof decode>;

function mismatches(image: Image, expected: Expectation[]): string[] {
  return expected.flatMap(({ at: [x, y], color, what }) => {
    const got = image.pixel(x, y);
    const close = got.every((channel, i) => Math.abs(channel - color[i]) <= TOLERANCE);
    return close ? [] : [`${what} at (${x}, ${y}): expected ${color}, saw ${got}`];
  });
}

/// What screenshots are taken of: a page, or anything else that gives a PNG
/// (a native game's `screenshot` tool).
export type Shooter = Page | (() => Promise<Uint8Array>);

/// Wait until a screenshot shows every expected pixel, and save that
/// screenshot as `shots/<name>.png`. Polling lets a moving object (the
/// ball) cross a sampled pixel without failing the test.
export function expectPixels(source: Shooter, name: string, expected: Expectation[], errors: string[] = []) {
  return expectScreenshot(source, name, (image) => mismatches(image, expected), errors);
}

/// Check one screenshot, taken once, for every expected pixel, and save it
/// as `shots/<name>.png`.
export async function expectShot(shot: Uint8Array, name: string, expected: Expectation[]) {
  mkdirSync(SHOTS, { recursive: true });
  await Bun.write(join(SHOTS, `${name}.png`), shot);
  const wrong = mismatches(decode(shot), expected);
  if (wrong.length > 0) throw new Error([`${name}:`, ...wrong].join("\n"));
}

/// Wait until `check` finds nothing wrong with a screenshot, and save that
/// screenshot as `shots/<name>.png`; fail with what it found wrong in the
/// last one after 20 seconds.
export async function expectScreenshot(
  source: Shooter,
  name: string,
  check: (image: Image) => string[],
  errors: string[] = [],
) {
  const deadline = Date.now() + 20_000;
  for (;;) {
    const shot = typeof source === "function" ? await source() : await source.screenshot();
    const image = decode(shot);
    const wrong = check(image);
    if (wrong.length === 0 || Date.now() > deadline) {
      mkdirSync(SHOTS, { recursive: true });
      await Bun.write(join(SHOTS, `${name}.png`), shot);
      if (wrong.length > 0) throw new Error([`${name}:`, ...wrong, ...errors].join("\n"));
      return image;
    }
    await new Promise((done) => setTimeout(done, 100));
  }
}

/// How many pixels in the box `left, top, width, height` have `color`.
export function count(image: Image, [left, top, width, height]: number[], color: Rgb): number {
  let n = 0;
  for (let y = top; y < top + height; y++) {
    for (let x = left; x < left + width; x++) {
      if (image.pixel(x, y).every((channel, i) => Math.abs(channel - color[i]) <= TOLERANCE)) n++;
    }
  }
  return n;
}

/// The lines a process writes to one of its streams, kept as they come.
export class Lines {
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

export type Content = { type: string; text?: string; data?: string };

/// An MCP session with a dev host: streamable HTTP, JSON-RPC.
export class Mcp {
  private session = "";
  private id = 0;

  constructor(private readonly url: string) {}

  private async post(message: object): Promise<Response> {
    const headers: Record<string, string> = {
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
    };
    if (this.session) headers["mcp-session-id"] = this.session;
    // One connection per request: with Bun 1.3.9, connections kept open to
    // a dev host that then exits break the pipe of a browser launched later
    // in the same run, which then never answers.
    const response = await fetch(this.url, {
      method: "POST",
      headers,
      body: JSON.stringify(message),
      keepalive: false,
    });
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

  /// Call a tool; its content and whether it is an error.
  private async call(name: string, args: object): Promise<{ content: Content[]; isError: boolean }> {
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
    return { content: reply.result.content, isError: reply.result.isError === true };
  }

  /// Call a tool; its content, or an error with the tool's message.
  async tool(name: string, args: object = {}): Promise<Content[]> {
    const { content, isError } = await this.call(name, args);
    if (isError) {
      throw new Error(`${name} ${JSON.stringify(args)}: ${content.map((part) => part.text).join("\n")}`);
    }
    return content;
  }

  /// Call a tool that must fail; its message.
  async error(name: string, args: object = {}): Promise<string> {
    const { content, isError } = await this.call(name, args);
    const text = content.map((part) => part.text).join("\n");
    if (!isError) throw new Error(`${name} ${JSON.stringify(args)} succeeded: ${text.slice(0, 500)}`);
    return text;
  }

  /// A game process's `screenshot`, as PNG bytes.
  async screenshot(process: string): Promise<Uint8Array> {
    const image = (await this.tool("screenshot", { process })).find((part) => part.type === "image");
    if (!image?.data) throw new Error(`${process}'s screenshot has no image`);
    return Buffer.from(image.data, "base64");
  }

  async json(name: string, args: object = {}) {
    return JSON.parse((await this.tool(name, args))[0].text ?? "");
  }
}

/// The page's console, where a client logs each change in where its session
/// stands, as `Log: <change>`.
export function consoleLines(page: Page): Lines {
  const stream = new TransformStream<Uint8Array, Uint8Array>();
  const writer = stream.writable.getWriter();
  const encoder = new TextEncoder();
  page.on("console", (message) => void writer.write(encoder.encode(`${message.text()}\n`)));
  page.on("close", () => void writer.close());
  return new Lines(stream.readable);
}

/// `myce dev` in the game repository at `project`, building into the shared
/// target directory and opening no browser (a page's address is in its
/// status, for the test to open), and an MCP session with it.
export async function startDevHost(project: string) {
  const child = Bun.spawn([myceExecutable(), "dev"], {
    cwd: project,
    env: { ...process.env, CARGO_TARGET_DIR: TARGET_DIR, BROWSER: "none" },
    stdout: "inherit",
    stderr: "pipe",
  });
  const log = new Lines(child.stderr as ReadableStream<Uint8Array>);
  const endpoint = await log.wait(/MCP endpoint at (http:\S+)/, "the dev host", 120_000);
  const mcp = new Mcp(endpoint[1]);
  await mcp.open();
  return { child, log, mcp };
}
