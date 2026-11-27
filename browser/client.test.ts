// `mycelium-client` in a browser, through the probe page (`probe/`): the
// input kinds the example games do not bind, and capture.
import { afterAll, beforeAll, expect, test } from "bun:test";
import type { Browser, Page } from "playwright";
import { decode, exportWeb, launch, openPage, serve } from "./harness";

let browser: Browser;
let server: ReturnType<typeof serve>;

beforeAll(async () => {
  server = serve(exportWeb("browser/probe"));
  browser = await launch();
}, 600_000);

afterAll(async () => {
  await browser?.close();
  server?.stop();
});

/// Wait for the probe to report `held` as its held actions.
async function held(page: Page, expected: string) {
  await page.waitForFunction(
    (expected) => (window as unknown as { probeHeld?: string }).probeHeld === expected,
    expected,
    { timeout: 20_000 },
  );
}

test(
  "Capture reads the logical canvas back, and the game runs on after it",
  async () => {
    // A viewport unlike the 320 x 180 canvas: a capture is the canvas, not
    // the screen.
    const { page, errors } = await openPage(browser, 800, 600);
    await page.goto(server.url);
    await held(page, "");
    await page.keyboard.press("KeyC");
    await page.waitForFunction(() => "probeCapture" in window, undefined, { timeout: 20_000 });
    const capture = await page.evaluate(() => {
      const result = (window as unknown as { probeCapture: Uint8Array | string }).probeCapture;
      return typeof result === "string" ? result : Array.from(result);
    });
    if (typeof capture === "string") throw new Error(`capture failed: ${capture}`);
    const image = decode(Uint8Array.from(capture));
    expect([image.width, image.height]).toEqual([320, 180]);
    // The probe clears to blue and draws 60 x 60 squares: red centred on
    // (80, 90), green on (240, 90).
    expect(image.pixel(80, 90)).toEqual([255, 0, 0]);
    expect(image.pixel(240, 90)).toEqual([0, 255, 0]);
    expect(image.pixel(160, 90)).toEqual([0, 0, 255]);
    expect(image.pixel(80, 30)).toEqual([0, 0, 255]);

    // The renderer was lent to the capture; steps go on once it is back.
    await page.mouse.move(400, 300);
    await page.mouse.down();
    await held(page, "mouse");
    // A real canvas blur releases the held button before the browser sends
    // a mouse-up. The release handler must see the focus loss on that step.
    await page.locator("canvas").blur();
    await held(page, "");
    const releaseFocus = () => page.evaluate(() =>
      (window as unknown as { probeReleaseFocused?: boolean }).probeReleaseFocused);
    expect(await releaseFocus()).toBe(false);
    await page.mouse.up();
    await page.locator("canvas").focus();
    await page.mouse.down();
    await held(page, "mouse");
    await page.mouse.up();
    await held(page, "");
    expect(await releaseFocus()).toBe(true);
    expect(errors).toEqual([]);
    await page.close();
  },
  60_000,
);

test(
  "A controller's buttons and sticks drive the actions bound to them",
  async () => {
    const { page, errors } = await openPage(browser, 800, 600);
    // A controller as the Gamepad API reports one with the standard mapping:
    // button 0 is the south face button, axis 0 the left stick's X.
    await page.addInitScript(() => {
      const pad = {
        id: "Test pad (STANDARD GAMEPAD)",
        index: 0,
        connected: true,
        mapping: "standard",
        timestamp: 0,
        axes: [0, 0, 0, 0],
        buttons: Array.from({ length: 17 }, () => ({ pressed: false, touched: false, value: 0 })),
      };
      (window as unknown as { testPad: typeof pad }).testPad = pad;
      navigator.getGamepads = () => [pad as unknown as Gamepad];
    });
    await page.goto(server.url);
    await held(page, "");
    await page.evaluate(() => {
      const pad = (window as unknown as { testPad: { buttons: { pressed: boolean; value: number }[] } }).testPad;
      pad.buttons[0] = { pressed: true, value: 1 };
    });
    await held(page, "pad");
    await page.evaluate(() => {
      const pad = (window as unknown as { testPad: { axes: number[]; buttons: { pressed: boolean; value: number }[] } })
        .testPad;
      pad.buttons[0] = { pressed: false, value: 0 };
      pad.axes[0] = -1;
    });
    await held(page, "stick");
    await page.evaluate(() => {
      const pad = (window as unknown as { testPad: { axes: number[]; buttons: { pressed: boolean; touched: boolean; value: number }[] } })
        .testPad;
      pad.axes[0] = 0;
      // Standard Gamepad API button 6 is LeftTrigger (LT / L2) with analog value in 0..=1.
      pad.buttons[6] = { pressed: false, touched: true, value: 0.35 };
    });
    await held(page, "");
    // `gilrs` applies its default 0.1 deadzone remap on web trigger values:
    // (0.35 - 0.1) / (1.0 - 0.1) ≈ 0.278 — analog and below the 0.5 hold threshold.
    await page.waitForFunction(
      () => {
        const v = (window as unknown as { probeTriggerValue?: number }).probeTriggerValue ?? 0;
        return v > 0.2 && v < 0.45;
      },
      undefined,
      { timeout: 20_000 },
    );
    await page.evaluate(() => {
      const pad = (window as unknown as { testPad: { buttons: { pressed: boolean; touched: boolean; value: number }[] } })
        .testPad;
      pad.buttons[6] = { pressed: true, touched: true, value: 0.85 };
    });
    await held(page, "trigger");
    expect(errors).toEqual([]);
    await page.close();
  },
  60_000,
);
