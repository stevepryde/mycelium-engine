//! Clipboard commands use stdin, never a shell or command-line interpolation.
#[cfg(not(target_arch = "wasm32"))]
fn clipboard(write: bool) -> std::process::Command {
    use std::process::Command;
    #[cfg(target_os = "macos")]
    return Command::new(if write {
        "/usr/bin/pbcopy"
    } else {
        "/usr/bin/pbpaste"
    });
    #[cfg(target_os = "windows")]
    {
        if write {
            return Command::new("clip.exe");
        }
        let mut command = Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-Command",
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-Clipboard -Raw",
        ]);
        command
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            return Command::new(if write { "wl-copy" } else { "wl-paste" });
        }
        let mut command = Command::new("xclip");
        command.args(["-selection", "clipboard", if write { "-i" } else { "-o" }]);
        command
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn copy(text: &str) -> Result<(), String> {
    use std::{io::Write, process::Stdio};
    let mut child = clipboard(true)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let result = child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(text.as_bytes());
    let status = child.wait().map_err(|e| e.to_string())?;
    result.map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err("Clipboard unavailable".into())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn paste() -> Result<String, String> {
    let output = clipboard(false).output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("Clipboard unavailable".into());
    }
    String::from_utf8(output.stdout).map_err(|e| e.to_string())
}

#[cfg(target_arch = "wasm32")]
pub(super) mod browser {
    use std::{cell::Cell, rc::Rc};

    use mycelium_director::DirectorController;
    use wasm_bindgen::{JsCast, closure::Closure};
    use wasm_bindgen_futures::{JsFuture, spawn_local};
    use web_sys::{ClipboardEvent, Element, KeyboardEvent};

    #[derive(Default)]
    pub(in crate::window_app) struct Clipboard {
        paste: Option<Paste>,
        copy_failed: Rc<Cell<bool>>,
    }

    impl Clipboard {
        pub(in crate::window_app) fn copy(&self, text: &str) -> Result<(), String> {
            let clipboard = web_sys::window()
                .ok_or("No window")?
                .navigator()
                .clipboard();
            if clipboard.is_undefined() || clipboard.is_null() {
                return Err("Clipboard unavailable".into());
            }
            let writing = clipboard.write_text(text);
            let failed = Rc::clone(&self.copy_failed);
            spawn_local(async move {
                if JsFuture::from(writing).await.is_err() {
                    failed.set(true);
                }
            });
            Ok(())
        }

        pub(in crate::window_app) fn poll(&mut self, dir: &mut DirectorController) {
            if self.copy_failed.take() {
                dir.editor.error = Some("Browser blocked copying to the clipboard".into());
            }
            if !dir.active || dir.hide_ui || !dir.editor.captures_keyboard() {
                self.paste = None;
            } else if let Some(paste) = &self.paste {
                if let Some(text) = paste.text.take() {
                    dir.editor.insert_text(&text);
                }
            } else {
                self.paste = Paste::install();
            }
        }
    }

    /// Listen on the game canvas only while editing. Winit otherwise prevents
    /// the keydown default, so the browser never raises its trusted paste event.
    struct Paste {
        canvas: Element,
        text: Rc<Cell<Option<String>>>,
        key: Closure<dyn FnMut(KeyboardEvent)>,
        paste: Closure<dyn FnMut(ClipboardEvent)>,
    }

    impl Paste {
        fn install() -> Option<Self> {
            let canvas = web_sys::window()?
                .document()?
                .get_element_by_id("mycelium-canvas")?;
            let text = Rc::new(Cell::new(None));
            let target = Rc::clone(&text);
            let key = Closure::wrap(Box::new(move |event: KeyboardEvent| {
                if (event.meta_key() || event.ctrl_key()) && event.code() == "KeyV" {
                    event.stop_immediate_propagation();
                }
            }) as Box<dyn FnMut(KeyboardEvent)>);
            let paste = Closure::wrap(Box::new(move |event: ClipboardEvent| {
                if let Some(data) = event.clipboard_data()
                    && let Ok(value) = data.get_data("text/plain")
                    && !value.is_empty()
                {
                    target.set(Some(value));
                    event.prevent_default();
                }
            }) as Box<dyn FnMut(ClipboardEvent)>);
            let listener = Self {
                canvas,
                text,
                key,
                paste,
            };
            listener
                .canvas
                .add_event_listener_with_callback_and_bool(
                    "keydown",
                    listener.key.as_ref().unchecked_ref(),
                    true,
                )
                .ok()?;
            listener
                .canvas
                .add_event_listener_with_callback("paste", listener.paste.as_ref().unchecked_ref())
                .ok()?;
            Some(listener)
        }
    }

    impl Drop for Paste {
        fn drop(&mut self) {
            let _ = self.canvas.remove_event_listener_with_callback_and_bool(
                "keydown",
                self.key.as_ref().unchecked_ref(),
                true,
            );
            let _ = self
                .canvas
                .remove_event_listener_with_callback("paste", self.paste.as_ref().unchecked_ref());
        }
    }
}
