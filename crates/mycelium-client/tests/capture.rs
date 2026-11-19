//! Renders known scenes offscreen and checks the captured pixels.

use std::time::Duration;

use mycelium_client::{
    ActionState, App, Capture, ClientConfig, Ctx, Drawable, Frame, Headless, TextureId, Vec2,
};

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const WHITE: [f32; 4] = [1.0; 4];
const BLACK: [u8; 4] = [0, 0, 0, 255];

struct Scene {
    camera_x: f32,
    sprite: Option<TextureId>,
}

impl App for Scene {
    fn init(&mut self, ctx: &mut Ctx<'_>) {
        // A 2×2 texture: red, green / blue, white.
        let png = Capture {
            width: 2,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
            ],
        }
        .to_png()
        .unwrap();
        self.sprite = Some(ctx.load_texture(&png).unwrap());
    }

    fn step(&mut self, _: &ActionState, _: f32) {}

    fn draw(&mut self, frame: &mut Frame, _alpha: f32) {
        frame.camera.center.x += self.camera_x;
        // Pushed first but drawn on top of the red rect: higher z.
        frame.push(
            1.0,
            Drawable::rect(Vec2::new(60.0, 50.0), Vec2::new(10.0, 10.0), WHITE),
        );
        frame.push(
            0.0,
            Drawable::rect(Vec2::new(50.0, 50.0), Vec2::new(40.0, 40.0), RED),
        );
        frame.push(0.0, Drawable::circle(Vec2::new(150.0, 50.0), 20.0, GREEN));
        frame.push(
            0.0,
            Drawable::line(Vec2::new(0.0, 90.0), Vec2::new(200.0, 90.0), 4.0, BLUE),
        );
        frame.push(
            0.0,
            Drawable::Sprite {
                texture: self.sprite.unwrap(),
                position: Vec2::new(250.0, 50.0),
                rotation: 0.0,
                scale: Vec2::splat(10.0),
                tint: WHITE,
            },
        );
        frame.push_screen(
            0.0,
            Drawable::text("HI", Vec2::new(10.0, 110.0), 24.0, WHITE),
        );
    }
}

fn render(camera_x: f32) -> Option<Capture> {
    let config = ClientConfig {
        canvas: (300, 150),
        ..ClientConfig::default()
    };
    let mut client = match Headless::new(&config) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("skipped: {e}");
            return None;
        }
    };
    let mut app = Scene {
        camera_x,
        sprite: None,
    };
    client.advance(&mut app, Duration::ZERO);
    Some(client.capture().unwrap())
}

fn assert_near(capture: &Capture, x: u32, y: u32, expected: [u8; 4]) {
    let got = capture.pixel(x, y).unwrap();
    let close = got.iter().zip(expected).all(|(g, e)| g.abs_diff(e) <= 2);
    assert!(close, "pixel ({x}, {y}) is {got:?}, expected {expected:?}");
}

#[test]
fn shapes_sprites_and_text_land_where_drawn() {
    let Some(c) = render(0.0) else { return };
    assert_eq!((c.width, c.height), (300, 150));
    assert_near(&c, 40, 50, [255, 0, 0, 255]);
    assert_near(&c, 60, 50, [255, 255, 255, 255]);
    assert_near(&c, 75, 50, BLACK);
    assert_near(&c, 150, 50, [0, 255, 0, 255]);
    // Inside the circle's bounding box but outside the circle.
    assert_near(&c, 166, 66, BLACK);
    assert_near(&c, 100, 90, [0, 0, 255, 255]);
    assert_near(&c, 100, 95, BLACK);
    // The 2×2 texture at 10× spans 240..260 × 40..60.
    assert_near(&c, 245, 45, [255, 0, 0, 255]);
    assert_near(&c, 255, 45, [0, 255, 0, 255]);
    assert_near(&c, 245, 55, [0, 0, 255, 255]);
    assert_near(&c, 255, 55, [255, 255, 255, 255]);
    let ink = |x0: u32, x1: u32, y0: u32, y1: u32| {
        (x0..x1)
            .flat_map(|x| (y0..y1).map(move |y| (x, y)))
            .filter(|&(x, y)| c.pixel(x, y).unwrap()[0] > 200)
            .count()
    };
    assert!(ink(10, 45, 110, 145) > 40, "text drawn below its top-left");
    assert_eq!(ink(50, 300, 105, 150), 0, "nothing else drawn there");
}

#[test]
fn the_camera_moves_world_items_but_not_screen_items() {
    let Some(c) = render(20.0) else { return };
    // The camera moved right by 20, so the red rect now spans 10..50.
    assert_near(&c, 15, 50, [255, 0, 0, 255]);
    assert_near(&c, 65, 50, BLACK);
    assert_near(&c, 130, 50, [0, 255, 0, 255]);
    let text_ink = (10..45)
        .flat_map(|x| (110..145).map(move |y| (x, y)))
        .filter(|&(x, y)| c.pixel(x, y).unwrap()[0] > 200)
        .count();
    assert!(text_ink > 40, "screen text stays put");
}
