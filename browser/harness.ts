// Shared by the browser tests: export a game, serve a web export with a
// plain static file server, open it in a WebGPU-capable Chromium and read
// pixels from a screenshot of the page.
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
    const wrong = check(decode(shot));
    if (wrong.length === 0 || Date.now() > deadline) {
      mkdirSync(SHOTS, { recursive: true });
      await Bun.write(join(SHOTS, `${name}.png`), shot);
      if (wrong.length > 0) throw new Error([`${name}:`, ...wrong, ...errors].join("\n"));
      return;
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
