//! What went wrong, for the embedding app to drain and show.

use serde::Serialize;

/// Reports kept until the app drains them. Past this, new reports are
/// counted but not kept, so a script that fails or prints every step cannot
/// grow memory without bound.
const MAX_PENDING: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum DiagnosticKind {
    /// A content file could not be loaded: bad RON, a value that does not
    /// match its declaration, a script that does not parse.
    Content,
    /// A script failed while running, or asked for something impossible.
    Script,
    /// An event was dropped at a loop bound.
    EventDropped,
    /// A script called `print`.
    Log,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    /// Path within the content directory, `/`-separated. Empty when the
    /// report belongs to no file.
    pub file: String,
    pub line: Option<u32>,
    pub message: String,
}

#[derive(Default)]
pub(crate) struct Diagnostics {
    pending: Vec<Diagnostic>,
    overflow: usize,
}

impl Diagnostics {
    pub fn push(
        &mut self,
        kind: DiagnosticKind,
        file: &str,
        line: Option<u32>,
        message: impl Into<String>,
    ) {
        if self.pending.len() >= MAX_PENDING {
            self.overflow += 1;
            return;
        }
        self.pending.push(Diagnostic {
            kind,
            file: file.to_string(),
            line: line.filter(|line| *line > 0),
            message: message.into(),
        });
    }

    pub fn drain(&mut self) -> Vec<Diagnostic> {
        let mut drained = std::mem::take(&mut self.pending);
        if self.overflow > 0 {
            drained.push(Diagnostic {
                kind: DiagnosticKind::Log,
                file: String::new(),
                line: None,
                message: format!(
                    "{} more reports were discarded because none were drained",
                    self.overflow
                ),
            });
            self.overflow = 0;
        }
        drained
    }
}
