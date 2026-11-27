// Browser audio playback (#60): a Nybl behaviour calling `play_sound` in an
// exported browser client decodes the bundled WAV clip and plays it through
// Web Audio (`AudioContext`, `decodeAudioData`, `AudioBufferSourceNode`).
import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Browser } from "playwright";
import { REPO, launch, myceExecutable, openPage, run, serve } from "./harness";

let browser: Browser;
let server: ReturnType<typeof serve>;
let projectDir: string;

/// Build a valid 16-bit mono PCM WAV sine tone (~50 ms at 44.1 kHz).
function synthesizeWav(): Uint8Array {
  const sampleRate = 44_100;
  const numSamples = 2205;
  const dataBytes = numSamples * 2;
  const buf = new ArrayBuffer(44 + dataBytes);
  const view = new DataView(buf);
  const writeStr = (offset: number, s: string) => {
    for (let i = 0; i < s.length; i++) view.setUint8(offset + i, s.charCodeAt(i));
  };
  writeStr(0, "RIFF");
  view.setUint32(4, 36 + dataBytes, true);
  writeStr(8, "WAVE");
  writeStr(12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true); // PCM
  view.setUint16(22, 1, true); // mono
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  writeStr(36, "data");
  view.setUint32(40, dataBytes, true);
  for (let i = 0; i < numSamples; i++) {
    const sample = Math.round(Math.sin((2 * Math.PI * 440 * i) / sampleRate) * 16_000);
    view.setInt16(44 + i * 2, sample, true);
  }
  return new Uint8Array(buf);
}

beforeAll(async () => {
  projectDir = mkdtempSync(join(tmpdir(), "mycelium-browser-audio-"));
  mkdirSync(join(projectDir, "shells", "client", "src"), { recursive: true });
  mkdirSync(join(projectDir, "shells", "dev", "src"), { recursive: true });
  mkdirSync(join(projectDir, "game", "audio"), { recursive: true });

  const enginePath = join(REPO, "crates", "mycelium-engine").replaceAll("\\", "/");
  const devPath = join(REPO, "crates", "mycelium-dev").replaceAll("\\", "/");
  writeFileSync(
    join(projectDir, "Cargo.toml"),
    `[workspace]
members = ["shells/*"]
resolver = "3"

[workspace.dependencies]
mycelium-engine = { path = "${enginePath}" }
mycelium-dev = { path = "${devPath}" }
`,
  );
  writeFileSync(
    join(projectDir, "shells", "dev", "Cargo.toml"),
    `[package]
name = "dev"
version = "0.1.0"
edition = "2024"
publish = false

[dependencies]
mycelium-dev.workspace = true
`,
  );
  writeFileSync(
    join(projectDir, "shells", "dev", "src", "main.rs"),
    `fn main() -> std::process::ExitCode {
    mycelium_dev::main(".", std::env::args().skip(1))
}
`,
  );
  writeFileSync(
    join(projectDir, "shells", "client", "Cargo.toml"),
    `[package]
name = "client"
version = "0.1.0"
edition = "2024"
publish = false

[dependencies]
mycelium-engine = { workspace = true, features = ["client"] }
`,
  );
  writeFileSync(
    join(projectDir, "shells", "client", "src", "main.rs"),
    `fn main() {
    if let Err(error) = mycelium_engine::run("game") {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
`,
  );
  writeFileSync(
    join(projectDir, "myce.ron"),
    `(
    mcp_port: 7899,
    roles: {
        "standalone": (package: "client"),
        "web": (package: "client", browser: true),
    },
)
`,
  );
  writeFileSync(
    join(projectDir, "game", "game.ron"),
    `(
    title: "Audio Probe",
    start_scene: "main",
    tick_rate: 60,
    canvas: (320, 180),
    background: "#102030",
    actions: (
        beep: ["Space"],
    ),
)
`,
  );
  writeFileSync(
    join(projectDir, "game", "main.prefab.ron"),
    `(
    children: [
        (
            components: (
                transform: (position: (160.0, 90.0)),
                rect: (size: (40.0, 40.0), color: "#22cc66"),
            ),
            behaviours: ["beeper"],
        ),
    ],
)
`,
  );
  writeFileSync(
    join(projectDir, "game", "beeper.behaviour.nybl"),
    `components("rect")

pub fn on_action_pressed(me, event) {
    if event.action == "beep" {
        play_sound("audio/beep.wav", 0.8)
        me.rect.color = "#ffaa00"
    }
    return me
}
`,
  );
  writeFileSync(join(projectDir, "game", "audio", "beep.wav"), synthesizeWav());

  run([myceExecutable(), "export", "web"], projectDir);
  server = serve(join(projectDir, "export", "web"));
  browser = await launch();
}, 600_000);

afterAll(async () => {
  await browser?.close();
  server?.stop();
  if (projectDir) {
    rmSync(projectDir, { recursive: true, force: true });
  }
});

test(
  "A browser client plays a sound triggered by a Nybl behaviour via Web Audio",
  async () => {
    const { page, errors } = await openPage(browser, 640, 360);
    // Observe real Web Audio calls without stubbing or altering playback.
    await page.addInitScript(() => {
      const log = {
        contexts: 0,
        decoded: 0,
        decodeErrors: 0,
        started: 0,
        lastState: "",
      };
      (window as unknown as { audioProbe: typeof log }).audioProbe = log;

      const NativeAudioContext = window.AudioContext;
      const origDecode = NativeAudioContext.prototype.decodeAudioData;
      NativeAudioContext.prototype.decodeAudioData = function (
        buffer: ArrayBuffer,
        ok?: DecodeSuccessCallback | null,
        err?: DecodeErrorCallback | null,
      ) {
        const p = origDecode.call(this, buffer, ok ?? undefined, err ?? undefined);
        p.then(
          () => {
            log.decoded += 1;
          },
          () => {
            log.decodeErrors += 1;
          },
        );
        return p;
      };

      const origStart = AudioBufferSourceNode.prototype.start;
      AudioBufferSourceNode.prototype.start = function (...args: Parameters<typeof origStart>) {
        log.started += 1;
        log.lastState = this.context.state;
        return origStart.apply(this, args);
      };

      const Wrapped = function (this: AudioContext, options?: AudioContextOptions) {
        const ctx = new NativeAudioContext(options);
        log.contexts += 1;
        log.lastState = ctx.state;
        ctx.addEventListener("statechange", () => {
          log.lastState = ctx.state;
        });
        return ctx;
      } as unknown as typeof AudioContext;
      Wrapped.prototype = NativeAudioContext.prototype;
      window.AudioContext = Wrapped;
    });

    await page.goto(server.url);
    await page.waitForFunction(
      () => ((window as unknown as { audioProbe?: { contexts: number } }).audioProbe?.contexts ?? 0) >= 1,
      undefined,
      { timeout: 20_000 },
    );

    // Focus the canvas and press Space (user gesture unlocks AudioContext and
    // triggers `play_sound("audio/beep.wav", 0.8)` in `beeper.nybl`).
    await page.locator("canvas").click();
    await page.keyboard.press("Space");

    await page.waitForFunction(
      () => {
        const p = (window as unknown as {
          audioProbe?: { decoded: number; started: number; lastState: string };
        }).audioProbe;
        return p !== undefined && p.decoded >= 1 && p.started >= 1 && p.lastState === "running";
      },
      undefined,
      { timeout: 20_000 },
    );

    const result = await page.evaluate(
      () => (window as unknown as { audioProbe: { contexts: number; decoded: number; decodeErrors: number; started: number; lastState: string } }).audioProbe,
    );
    expect(result.contexts).toBeGreaterThanOrEqual(1);
    expect(result.decoded).toBeGreaterThanOrEqual(1);
    expect(result.decodeErrors).toBe(0);
    expect(result.started).toBeGreaterThanOrEqual(1);
    expect(result.lastState).toBe("running");
    expect(errors).toEqual([]);
    await page.close();
  },
  60_000,
);
