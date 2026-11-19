// The example games exported for the web and played in a browser. Every
// expected pixel comes from the game's content (`examples/*/game`): where a
// prefab puts a thing, its size and its colour. Both games centre the camera
// on world (0, 0) and draw on a 960 x 540 canvas, so world (x, y) is canvas
// pixel (x + 480, y + 270); a 960 x 540 viewport shows the canvas 1:1.
import { afterAll, beforeAll, expect, test } from "bun:test";
import type { Browser } from "playwright";
import {
  count,
  decode,
  type Expectation,
  expectPixels,
  expectScreenshot,
  exportWeb,
  hex,
  type Image,
  launch,
  openPage,
  type Rgb,
  serve,
} from "./harness";

const BUILD = 600_000;
const RUN = 60_000;

let browser: Browser;
let pong: string;
let breakout: string;
const servers: { stop(): void }[] = [];

function host(dir: string, mount = "/"): string {
  const server = serve(dir, mount);
  servers.push(server);
  return server.url;
}

beforeAll(async () => {
  pong = exportWeb("examples/pong");
  breakout = exportWeb("examples/breakout");
  browser = await launch();
}, BUILD);

afterAll(async () => {
  await browser?.close();
  for (const server of servers) server.stop();
});

// examples/pong/game: main.prefab.ron, paddle, dash and wall prefabs.
const PONG = {
  background: hex("#101418"),
  court: hex("#2a3440"),
  left: hex("#4fc3f7"),
  right: hex("#ff8a65"),
};

// The paddles are 14 x 90 at (-440, 0) and (440, 0); the centre line has a
// 4 x 18 dash every 30 from (0, -240); the walls are 8 thick at y = -266 and
// y = 266. The ball rests on the dash at (0, 0), so another dash is sampled.
const PONG_AT_REST: Expectation[] = [
  { at: [40, 270], color: PONG.left, what: "left paddle" },
  { at: [920, 270], color: PONG.right, what: "right paddle" },
  { at: [480, 180], color: PONG.court, what: "centre line dash" },
  { at: [480, 195], color: PONG.background, what: "gap between dashes" },
  { at: [200, 4], color: PONG.court, what: "top wall" },
  { at: [200, 536], color: PONG.court, what: "bottom wall" },
  { at: [200, 270], color: PONG.background, what: "court" },
];

test(
  "Pong draws its court, and each player's keys move that paddle to its wall",
  async () => {
    const { page, errors } = await openPage(browser, 960, 540);
    await page.goto(host(pong));
    expect(await page.title()).toBe("pong");
    await expectPixels(page, "pong", PONG_AT_REST, errors);

    // A paddle moves at 480 a second until a wall stops it: its 90 then
    // spans 8..98 from the top wall, or 442..532 from the bottom one.
    await page.keyboard.down("KeyW");
    await expectPixels(page, "pong-left-up", [
      { at: [40, 30], color: PONG.left, what: "left paddle against the top wall" },
      { at: [40, 270], color: PONG.background, what: "where the left paddle was" },
      { at: [920, 270], color: PONG.right, what: "right paddle, not moved" },
    ]);
    await page.keyboard.up("KeyW");
    await page.keyboard.down("ArrowDown");
    await expectPixels(page, "pong-right-down", [
      { at: [920, 510], color: PONG.right, what: "right paddle against the bottom wall" },
      { at: [920, 270], color: PONG.background, what: "where the right paddle was" },
      { at: [40, 30], color: PONG.left, what: "left paddle, still at the top" },
    ]);
    await page.keyboard.up("ArrowDown");
    expect(errors).toEqual([]);
    await page.close();
  },
  RUN,
);

test(
  "Pong plays: the ball is served after its pause, misses the paddles and scores a point",
  async () => {
    // examples/pong/game: the ball (8 radius, #f5f5f5) rests at (0, 0) until
    // its one-second timer serves it at up to 0.35 rad from horizontal, so
    // it is within 160 of the middle when it reaches a paddle. With both
    // paddles held against the walls it passes them, reaches a goal, and
    // the other player's 72-point score, centred on (-120, -200) or
    // (120, -200), turns from 0 to 1.
    const { page, errors } = await openPage(browser, 960, 540);
    await page.goto(host(pong));
    await expectPixels(page, "pong-rally-start", PONG_AT_REST, errors);
    // Where a score's colour shows, as a pattern of pixels: a new digit
    // changes it.
    const SCORES: [number[], Rgb][] = [
      [[300, 20, 120, 100], PONG.left],
      [[540, 20, 120, 100], PONG.right],
    ];
    const ink = (image: Image) =>
      SCORES.map(([[left, top, width, height], color]) => {
        const at: boolean[] = [];
        for (let y = top; y < top + height; y++) {
          for (let x = left; x < left + width; x++) at.push(count(image, [x, y, 1, 1], color) === 1);
        }
        return at;
      });
    const before = ink(decode(await page.screenshot()));
    for (const digit of before) expect(digit.filter(Boolean).length).toBeGreaterThan(50);
    await page.keyboard.down("KeyW");
    await page.keyboard.down("ArrowDown");
    await expectPixels(page, "pong-serve", [
      { at: [480, 270], color: PONG.court, what: "the centre dash, which the served ball has left" },
      { at: [40, 30], color: PONG.left, what: "left paddle against the top wall" },
      { at: [920, 510], color: PONG.right, what: "right paddle against the bottom wall" },
    ]);
    await expectScreenshot(
      page,
      "pong-point",
      (image) => {
        const changed = ink(image).map((digit, side) => digit.filter((on, i) => on !== before[side][i]).length);
        return changed.some((pixels) => pixels > 100) ? [] : [`neither score changed: ${changed} pixels differ`];
      },
      errors,
    );
    await page.keyboard.up("KeyW");
    await page.keyboard.up("ArrowDown");
    expect(errors).toEqual([]);
    await page.close();
  },
  RUN,
);

test(
  "The canvas fills the viewport and letterboxes the game, as the native window does",
  async () => {
    // 960 x 540 fits a 1000 x 800 viewport at 1000/960: 1000 x 562.5,
    // centred, with a black bar of 118.75 above and below.
    const { page, errors } = await openPage(browser, 1000, 800);
    await page.goto(host(pong));
    await expectPixels(
      page,
      "pong-letterboxed",
      [
        { at: [500, 60], color: [0, 0, 0], what: "bar above the game" },
        { at: [500, 740], color: [0, 0, 0], what: "bar below the game" },
        { at: [200, 123], color: PONG.court, what: "top wall, under the bar" },
        { at: [200, 400], color: PONG.background, what: "court" },
        { at: [42, 400], color: PONG.left, what: "left paddle" },
        { at: [958, 400], color: PONG.right, what: "right paddle" },
      ],
      errors,
    );
    expect(errors).toEqual([]);
    await page.close();
  },
  RUN,
);

test(
  "An export hosted under a sub-path loads everything from that path",
  async () => {
    const { page, errors } = await openPage(browser, 960, 540);
    const outside: string[] = [];
    page.on("request", (request) => {
      const path = new URL(request.url()).pathname;
      if (!path.startsWith("/games/pong/")) outside.push(path);
    });
    await page.goto(host(pong, "/games/pong/"));
    await expectPixels(page, "pong-sub-path", PONG_AT_REST, errors);
    expect(outside).toEqual([]);
    expect(errors).toEqual([]);
    await page.close();
  },
  RUN,
);

test(
  "Breakout draws its wall of bricks, and the keys move the paddle to the side walls",
  async () => {
    // examples/breakout/game: bricks are 88 x 22, the first at (-423, -190),
    // stepping (94, 28), six rows coloured top to bottom; the paddle is
    // 110 x 14 at (0, 225); the side walls are 8 wide at x = -476 and 476.
    const background = hex("#0d1117");
    const paddle = hex("#e6edf3");
    const wall = hex("#2a3444");
    const { page, errors } = await openPage(browser, 960, 540);
    await page.goto(host(breakout));
    expect(await page.title()).toBe("Breakout");
    await expectPixels(
      page,
      "breakout",
      [
        { at: [57, 80], color: hex("#ff5c5c"), what: "first brick of the top row" },
        { at: [433, 136], color: hex("#feca57"), what: "fifth brick of the third row" },
        { at: [903, 220], color: hex("#a29bfe"), what: "last brick of the bottom row" },
        { at: [104, 80], color: background, what: "gap between two bricks" },
        { at: [480, 34], color: wall, what: "top wall" },
        { at: [4, 285], color: wall, what: "left wall" },
        { at: [956, 285], color: wall, what: "right wall" },
        { at: [480, 495], color: paddle, what: "paddle" },
        { at: [100, 300], color: background, what: "court" },
      ],
      errors,
    );

    // The paddle moves at 480 a second until a side wall's inner edge
    // (x = 472 or -472) stops it with its centre at 417 or -417.
    await page.keyboard.down("ArrowRight");
    await expectPixels(page, "breakout-right", [
      { at: [897, 495], color: paddle, what: "paddle against the right wall" },
      { at: [480, 495], color: background, what: "where the paddle was" },
    ]);
    await page.keyboard.up("ArrowRight");
    // `left` is bound to A as well as the left arrow.
    await page.keyboard.down("KeyA");
    await expectPixels(page, "breakout-left", [
      { at: [63, 495], color: paddle, what: "paddle against the left wall" },
      { at: [897, 495], color: background, what: "where the paddle was" },
    ]);
    await page.keyboard.up("KeyA");
    expect(errors).toEqual([]);
    await page.close();
  },
  RUN,
);

test(
  "Breakout plays: Space launches the ball, which breaks a brick",
  async () => {
    // examples/breakout/game: the ball (7 radius, white) rides the paddle
    // at (0, 208) until `launch`, then goes up at most 21 degrees from
    // vertical into the bottom row of bricks at y = -50, and a brick it
    // hits is removed. Brick centres are (-423 + 94 c, -190 + 28 r).
    const background = hex("#0d1117");
    const bricks: [number, number][] = [];
    for (let row = 0; row < 6; row++) {
      for (let column = 0; column < 10; column++) bricks.push([57 + 94 * column, 80 + 28 * row]);
    }
    const { page, errors } = await openPage(browser, 960, 540);
    await page.goto(host(breakout));
    await expectPixels(
      page,
      "breakout-serve",
      [
        { at: [480, 478], color: hex("#ffffff"), what: "ball resting on the paddle" },
        { at: [57, 220], color: hex("#a29bfe"), what: "first brick of the bottom row" },
      ],
      errors,
    );
    // Held, as a player's key is for a few steps: the world sees `held`
    // change at a step, so a press and release between two steps is lost.
    await page.keyboard.down("Space");
    await expectScreenshot(
      page,
      "breakout-launch",
      (image) => {
        const broken = bricks.some(([x, y]) => count(image, [x, y, 1, 1], background) === 1);
        return broken ? [] : ["no brick has been broken"];
      },
      errors,
    );
    await page.keyboard.up("Space");
    expect(errors).toEqual([]);
    await page.close();
  },
  RUN,
);

test(
  "A browser without WebGPU gets a message on the page",
  async () => {
    const { page } = await openPage(browser, 960, 540);
    await page.addInitScript(() => {
      Object.defineProperty(Navigator.prototype, "gpu", { get: () => undefined });
    });
    await page.goto(host(pong));
    const alert = page.getByRole("alert");
    await alert.waitFor({ timeout: 20_000 });
    expect(await alert.textContent()).toContain("WebGPU");
    await page.close();
  },
  RUN,
);

test(
  "A host without the game bundle gets a message on the page",
  async () => {
    const { page } = await openPage(browser, 960, 540);
    await page.route("**/game.bundle", (route) => route.fulfill({ status: 404, body: "not found" }));
    await page.goto(host(pong));
    const alert = page.getByRole("alert");
    await alert.waitFor({ timeout: 20_000 });
    const text = await alert.textContent();
    expect(text).toContain("game.bundle");
    expect(text).toContain("404");
    await page.close();
  },
  RUN,
);
