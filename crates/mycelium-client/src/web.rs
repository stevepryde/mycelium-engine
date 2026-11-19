//! What only a browser needs: the canvas filling the viewport, and a message
//! on the page when the game cannot start.

use web_sys::HtmlCanvasElement;

/// Make `canvas` fill the viewport, whatever the page's own layout. The
/// renderer letterboxes the logical canvas into it.
pub(crate) fn fill_viewport(canvas: &HtmlCanvasElement) {
    let style = canvas.style();
    for (property, value) in [
        ("position", "fixed"),
        ("inset", "0"),
        ("width", "100%"),
        ("height", "100%"),
        // It takes focus for the keyboard; a focus ring round the whole
        // viewport marks nothing.
        ("outline", "none"),
    ] {
        // Setting a known property to a valid value does not fail.
        let _ = style.set_property(property, value);
    }
}

pub(crate) fn log_error(text: &str) {
    web_sys::console::error_1(&text.into());
}

/// Show `message` over the page in place of the game, and log it to the
/// console as an error. For a failure the game cannot start or go on after.
pub fn show_failure(message: &str) {
    log_error(message);
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let (Some(body), Ok(notice)) = (document.body(), document.create_element("p")) else {
        return;
    };
    notice.set_text_content(Some(message));
    // Neither attribute name nor value can be refused.
    let _ = notice.set_attribute("role", "alert");
    let _ = notice.set_attribute(
        "style",
        "position:fixed;inset:0;margin:0;padding:1rem;display:grid;place-items:center;\
         text-align:center;font:1rem system-ui,sans-serif;color:#e6e6e6;background:#111",
    );
    let _ = body.append_child(&notice);
}
