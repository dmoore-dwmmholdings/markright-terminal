use crate::source::Span;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// The construct was not interpreted. Its source is kept.
    Error,
    /// The construct was kept as ordinary Markdown or changed on export.
    Warning,
}

/// A source-local diagnostic. `code` is stable and machine-readable;
/// `message` is a readable sentence for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub severity: Severity,
    pub message: String,
    pub span: Span,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let level = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        write!(
            f,
            "line {}: {level} [{}]: {}",
            self.span.line, self.code, self.message
        )
    }
}
