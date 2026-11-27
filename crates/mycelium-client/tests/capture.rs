//! Renders known scenes offscreen and checks the captured pixels.

use std::time::Duration;

use mycelium_client::{
    ActionState, App, Capture, ClientConfig, Ctx, Drawable, Frame, Headless, SourceRect, TextureId,
    Vec2,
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
                src: None,
            },
        );
        // Right half of the 2×2 texture (green on top, white on bottom) at 10×:
        // 1×2 source pixels -> spans 10×20 centred at (280, 50) = 275..285 × 40..60.
        frame.push(
            0.0,
            Drawable::Sprite {
                texture: self.sprite.unwrap(),
                position: Vec2::new(280.0, 50.0),
                rotation: 0.0,
                scale: Vec2::splat(10.0),
                tint: WHITE,
                src: Some(SourceRect::new(1.0, 0.0, 1.0, 2.0)),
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
    // The 1×2 SourceRect slice at 10× spans 275..285 × 40..60 (green/white, no red/blue).
    assert_near(&c, 273, 45, BLACK);
    assert_near(&c, 280, 45, [0, 255, 0, 255]);
    assert_near(&c, 280, 55, [255, 255, 255, 255]);
    assert_near(&c, 287, 45, BLACK);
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

#[test]
fn rotated_camera_and_rotated_text_render_at_rotated_positions() {
    use std::f32::consts::FRAC_PI_2;
    use mycelium_client::Align;

    struct RotatedScene;
    impl App for RotatedScene {
        fn step(&mut self, _: &ActionState, _: f32) {}
        fn draw(&mut self, frame: &mut Frame, _: f32) {
            // Camera centred at (100, 100), rotated +90 deg clockwise:
            // world (100, 140) (40 below center) moves to screen right (140, 100).
            frame.camera.center = Vec2::new(100.0, 100.0);
            frame.camera.rotation = FRAC_PI_2;
            frame.push(
                0.0,
                Drawable::rect(Vec2::new(100.0, 140.0), Vec2::splat(20.0), RED),
            );
            // Screen text anchored at (40, 30) rotated +90 deg clockwise runs
            // vertically downward along x ~ 20..40, y ~ 30..110 instead of
            // horizontally along x ~ 40..120, y ~ 30..50.
            frame.push_screen(
                1.0,
                Drawable::Text {
                    text: "HELLO".to_owned(),
                    position: Vec2::new(40.0, 30.0),
                    size: 20.0,
                    rotation: FRAC_PI_2,
                    color: WHITE,
                    align: Align::Left,
                },
            );
        }
    }

    let config = ClientConfig {
        canvas: (200, 200),
        ..ClientConfig::default()
    };
    let Ok(mut client) = Headless::new(&config) else {
        return;
    };
    client.advance(&mut RotatedScene, Duration::ZERO);
    let c = client.capture().unwrap();

    // Rotated camera moved the red rect from (100, 140) to (140, 100).
    assert_near(&c, 140, 100, [255, 0, 0, 255]);
    assert_near(&c, 100, 140, BLACK);

    // Rotated text has ink vertically below (40, 30), not horizontally to its right.
    let count_white = |x0: u32, x1: u32, y0: u32, y1: u32| {
        (x0..x1)
            .flat_map(|x| (y0..y1).map(move |y| (x, y)))
            .filter(|&(x, y)| c.pixel(x, y).unwrap()[0] > 180 && c.pixel(x, y).unwrap()[2] > 180)
            .count()
    };
    assert!(
        count_white(15, 45, 55, 115) > 40,
        "expected rotated text ink along vertical downward span"
    );
    assert_eq!(
        count_white(65, 130, 25, 55),
        0,
        "unrotated horizontal span must stay blank"
    );
}

#[test]
fn zoomed_world_text_rasterizes_sharply_at_camera_zoom() {
    struct ZoomText {
        zoom: f32,
        text_size: f32,
    }
    impl App for ZoomText {
        fn step(&mut self, _: &ActionState, _: f32) {}
        fn draw(&mut self, frame: &mut Frame, _: f32) {
            frame.camera.center = Vec2::new(100.0, 50.0);
            frame.camera.zoom = self.zoom;
            // Anchor so the letter 'O' lands centered on the canvas in both cases.
            frame.push(
                0.0,
                Drawable::text(
                    "O",
                    Vec2::new(100.0 - self.text_size * 0.35, 50.0 - self.text_size * 0.6),
                    self.text_size,
                    WHITE,
                ),
            );
        }
    }

    let config = ClientConfig {
        canvas: (200, 100),
        ..ClientConfig::default()
    };
    let Ok(mut client) = Headless::new(&config) else {
        return;
    };
    // 10px world text at 4x zoom occupies ~40px on screen, rasterized at 40px.
    client.advance(
        &mut ZoomText {
            zoom: 4.0,
            text_size: 10.0,
        },
        Duration::ZERO,
    );
    let zoomed = client.capture().unwrap();

    // Count distinct non-black, non-full-white antialiased edge gray levels:
    // a glyph rasterized natively at 40px has smooth per-pixel antialiased curves,
    // whereas upscaling a 10px bitmap by 4x repeats 4x4 identical blocks.
    let mut transitions = 0usize;
    for y in 10..90 {
        for x in 60..140 {
            let a = zoomed.pixel(x, y).unwrap()[0];
            let b = zoomed.pixel(x + 1, y).unwrap()[0];
            if a != b && (a > 0 && a < 255 || b > 0 && b < 255) {
                transitions += 1;
            }
        }
    }
    assert!(
        transitions > 80,
        "expected crisp per-pixel antialiased edges on 4x zoomed world text, saw {transitions} transitions"
    );
}

/// The nearer blue sphere hides the red box. Removing it uncovers the box.
/// Its second blue instance stays visible. The white HUD sits above both.
#[test]
#[cfg(feature = "render-3d")]
fn depth_and_screen_hud_survive_capture_and_instance_removal() {
    use mycelium_client::{Camera3d, Mat4, Mesh3d, MeshInstance3d, Sun3d, Vec3};

    struct Room {
        show_near: bool,
        illuminance: f32,
        camera_x: f32,
        side_scale: f32,
        errors: Vec<String>,
    }
    impl App for Room {
        fn frame(&mut self, ctx: &mut Ctx<'_>) -> mycelium_client::Stepping {
            self.errors.extend(ctx.scene_errors());
            mycelium_client::Stepping::Pause
        }
        fn step(&mut self, _: &ActionState, _: f32) {}
        fn draw(&mut self, frame: &mut Frame, _: f32) {
            frame.scene3d.camera = Some(Camera3d {
                world: Mat4::from_translation(Vec3::new(self.camera_x, 0., 0.)),
                fov_y: 60_f32.to_radians(),
                near: 0.1,
                ..Default::default()
            });
            frame.scene3d.lights.push(Sun3d {
                direction: Vec3::NEG_Z,
                illuminance: self.illuminance,
                shadow_distance: 0.,
                color: [1.; 3],
                ..Default::default()
            });
            for (entity, x, z, mesh) in [
                (1, 0., -3., Mesh3d::Sphere(BLUE)),
                (2, 1.5, -3., Mesh3d::Sphere(BLUE)),
                (3, 0., -4., Mesh3d::Box(RED)),
            ] {
                if entity == 1 && !self.show_near {
                    continue;
                }
                let scale = if entity == 2 { self.side_scale } else { 1. };
                frame.scene3d.meshes.push(MeshInstance3d::new(
                    entity,
                    mesh,
                    Mat4::from_translation(Vec3::new(x, 0., z))
                        * Mat4::from_scale(Vec3::splat(scale)),
                ));
            }
            frame.push_screen(0., Drawable::text("HUD", Vec2::new(10., 4.), 16., WHITE));
        }
    }
    let config = ClientConfig {
        canvas: (160, 100),
        ..Default::default()
    };
    let mut client = match Headless::new(&config) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("skipped: {e}");
            return;
        }
    };
    let mut room = Room {
        show_near: true,
        illuminance: 3.,
        camera_x: 0.,
        side_scale: 1.,
        errors: Vec::new(),
    };
    let mut render = |room: &mut Room| {
        client.advance(room, Duration::ZERO);
        client.capture().unwrap()
    };
    let capture = render(&mut room);
    let blue = |pixel: [u8; 4]| pixel[2] > 80 && pixel[2] > pixel[0].saturating_add(36);
    let red = |pixel: [u8; 4]| pixel[0] > 80 && pixel[0] > pixel[2].saturating_add(36);
    assert!(blue(capture.pixel(80, 50).unwrap()));
    assert!(
        (4..23)
            .flat_map(|y| (10..50).map(move |x| (x, y)))
            .filter(|&(x, y)| capture.pixel(x, y).unwrap()[..3]
                .iter()
                .all(|value| *value > 170))
            .count()
            > 25,
        "glyphs appear in the captured screen channel"
    );
    room.show_near = false;
    let capture = render(&mut room);
    let lit = capture.pixel(80, 50).unwrap();
    assert!(red(lit));
    assert!(blue(capture.pixel(123, 50).unwrap()));
    room.illuminance = 0.;
    let filled = render(&mut room).pixel(80, 50).unwrap();
    assert!(
        filled[0] > 15 && lit[0] > filled[0] + 10,
        "light and fill {lit:?} {filled:?}"
    );
    room.camera_x = 1.5;
    assert!(blue(render(&mut room).pixel(80, 50).unwrap()));

    // A singular pose on a live rigid instance is refused by SGL. The
    // remainder of the scene keeps drawing and fixing the scale restores it.
    room.side_scale = 0.;
    assert_near(&render(&mut room), 80, 50, BLACK);
    render(&mut room);
    room.side_scale = 1.;
    assert!(blue(render(&mut room).pixel(80, 50).unwrap()));
    assert_eq!(room.errors.len(), 1, "one diagnostic for the invalid pose");
    assert!(room.errors[0].contains("entity 2"));
}
