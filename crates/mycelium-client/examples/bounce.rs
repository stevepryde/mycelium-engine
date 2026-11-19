//! A rectangle bouncing at a fixed step, a circle and text. Space, the left
//! mouse button or the controller's south button reverses the rectangle.
//!
//! ```text
//! cargo run -p mycelium-client --example bounce -- [--frames N] [--capture out.png] [--hidden] [--headless]
//! ```
//!
//! `--frames N` quits after N frames; with `--capture` the last rendered
//! frame is written as a PNG first. `--hidden` keeps the window hidden;
//! `--headless` runs with no window, advancing exactly one tick per frame.

use std::path::PathBuf;

use mycelium_client::{
    ActionState, App, Binding, Bindings, ClientConfig, Ctx, Drawable, Frame, Headless, KeyCode,
    MouseButton, PadButton, Stepping, Vec2,
};

const CANVAS: Vec2 = Vec2::new(480.0, 270.0);
const SIZE: Vec2 = Vec2::new(60.0, 30.0);
const SPEED: f32 = 120.0;

struct Bounce {
    previous: Vec2,
    position: Vec2,
    velocity: Vec2,
    ticks: u64,
    frames: u64,
    stop_after: Option<u64>,
    capture: Option<PathBuf>,
}

impl App for Bounce {
    fn init(&mut self, ctx: &mut Ctx<'_>) {
        ctx.input().set_bindings(
            Bindings::default()
                .bind("reverse", Binding::Key(KeyCode::Space))
                .bind("reverse", Binding::Mouse(MouseButton::Left))
                .bind("reverse", Binding::PadButton(PadButton::South)),
        );
    }

    fn frame(&mut self, ctx: &mut Ctx<'_>) -> Stepping {
        if Some(self.frames) == self.stop_after {
            if let Some(path) = &self.capture {
                let png = ctx.capture().and_then(|c| c.to_png()).expect("capture");
                std::fs::write(path, png).expect("write capture");
            }
            ctx.quit();
        }
        self.frames += 1;
        Stepping::Run
    }

    fn step(&mut self, actions: &ActionState, dt: f32) {
        self.previous = self.position;
        if actions.pressed("reverse") {
            self.velocity = -self.velocity;
        }
        self.position += self.velocity * dt;
        let half = SIZE * 0.5;
        if self.position.x - half.x < 0.0 || self.position.x + half.x > CANVAS.x {
            self.velocity.x = -self.velocity.x;
            self.position.x = self.position.x.clamp(half.x, CANVAS.x - half.x);
        }
        self.ticks += 1;
    }

    fn draw(&mut self, frame: &mut Frame, alpha: f32) {
        let at = self.previous.lerp(self.position, alpha);
        frame.push(0.0, Drawable::rect(at, SIZE, [0.95, 0.55, 0.2, 1.0]));
        frame.push(
            0.0,
            Drawable::circle(Vec2::new(360.0, 190.0), 40.0, [0.3, 0.7, 1.0, 1.0]),
        );
        frame.push(
            0.0,
            Drawable::line(
                Vec2::new(0.0, 240.0),
                Vec2::new(480.0, 240.0),
                2.0,
                [1.0; 4],
            ),
        );
        frame.push_screen(
            1.0,
            Drawable::text(
                format!("tick {}", self.ticks),
                Vec2::new(12.0, 8.0),
                24.0,
                [1.0; 4],
            ),
        );
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (mut stop_after, mut capture, mut hidden, mut headless) = (None, None, false, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--frames" => stop_after = Some(args.next().ok_or("--frames N")?.parse()?),
            "--capture" => capture = Some(PathBuf::from(args.next().ok_or("--capture PATH")?)),
            "--hidden" => hidden = true,
            "--headless" => headless = true,
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    let config = ClientConfig {
        title: "bounce".to_owned(),
        canvas: (CANVAS.x as u32, CANVAS.y as u32),
        window_size: Some((960, 540)),
        clear_color: [0.08, 0.09, 0.12],
        visible: !hidden,
        ..ClientConfig::default()
    };
    let start = Vec2::new(CANVAS.x * 0.5, 100.0);
    let mut app = Bounce {
        previous: start,
        position: start,
        velocity: Vec2::new(SPEED, 0.0),
        ticks: 0,
        frames: 0,
        stop_after,
        capture,
    };
    if headless {
        let mut client = Headless::new(&config)?;
        while !client.quit_requested() {
            let tick = client.tick();
            client.advance(&mut app, tick);
        }
        return Ok(());
    }
    mycelium_client::run(config, app)?;
    Ok(())
}
