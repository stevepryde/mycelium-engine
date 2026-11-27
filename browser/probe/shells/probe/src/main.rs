//! Two squares on a 320×180 canvas, and input and capture reported to the
//! page for `client.test.ts`:
//!
//! - `window.probeHeld`: the held actions among `mouse` (left button),
//!   `pad` (south button) and `stick` (left stick pushed left), in that
//!   order, comma separated, as of the latest step.
//! - `window.probeReleaseFocused`: effective focus on the latest mouse release.
//! - `window.probeCapture`: the PNG of a capture, as a `Uint8Array`, taken
//!   when `capture` (C) is pressed; or the error as a string.

#[cfg(target_arch = "wasm32")]
fn main() {
    use mycelium_client::{
        ActionState, App, Binding, Bindings, ClientConfig, Ctx, Drawable, Frame, KeyCode,
        MouseButton, PadAxis, PadButton, Stepping, Vec2,
    };
    use wasm_bindgen::JsValue;

    fn report(name: &str, value: &JsValue) {
        // Setting a property on the global object does not fail.
        let _ = js_sys::Reflect::set(&js_sys::global(), &name.into(), value);
    }

    struct Probe {
        capture: bool,
    }

    impl App for Probe {
        fn init(&mut self, ctx: &mut Ctx<'_>) {
            use mycelium_client::AxisDir;
            ctx.input().set_bindings(
                Bindings::default()
                    .bind("mouse", Binding::Mouse(MouseButton::Left))
                    .bind("pad", Binding::PadButton(PadButton::South))
                    .bind(
                        "stick",
                        Binding::PadAxis(PadAxis::LeftStickX, AxisDir::Negative),
                    )
                    .bind(
                        "trigger",
                        Binding::PadAxis(PadAxis::LeftTrigger, AxisDir::Positive),
                    )
                    .bind("capture", Binding::Key(KeyCode::KeyC)),
            );
        }

        fn frame(&mut self, ctx: &mut Ctx<'_>) -> Stepping {
            if std::mem::take(&mut self.capture) {
                let capture = ctx.capture_async();
                wasm_bindgen_futures::spawn_local(async move {
                    let png = capture.await.and_then(|capture| capture.to_png());
                    match png {
                        Ok(png) => report("probeCapture", &js_sys::Uint8Array::from(&png[..])),
                        Err(error) => report("probeCapture", &error.to_string().into()),
                    }
                });
            }
            Stepping::Run
        }

        fn step(&mut self, actions: &ActionState, _dt: f32) {
            let held: Vec<&str> = ["mouse", "pad", "stick", "trigger"]
                .into_iter()
                .filter(|name| actions.get(name).held)
                .collect();
            report("probeHeld", &held.join(",").into());
            report("probeTriggerValue", &actions.value("trigger").into());
            if actions.released("mouse") {
                report("probeReleaseFocused", &actions.focused().into());
            }
            self.capture |= actions.get("capture").pressed;
        }

        fn draw(&mut self, frame: &mut Frame, _alpha: f32) {
            let size = Vec2::splat(60.0);
            frame.push(
                0.0,
                Drawable::rect(Vec2::new(80.0, 90.0), size, [1.0, 0.0, 0.0, 1.0]),
            );
            frame.push(
                0.0,
                Drawable::rect(Vec2::new(240.0, 90.0), size, [0.0, 1.0, 0.0, 1.0]),
            );
        }
    }

    let config = ClientConfig {
        title: "probe".to_owned(),
        canvas: (320, 180),
        clear_color: [0.0, 0.0, 1.0],
        ..ClientConfig::default()
    };
    if let Err(error) = mycelium_client::run(config, Probe { capture: false }) {
        mycelium_client::show_failure(&error.to_string());
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("the probe runs in a browser: see browser/README.md");
}
