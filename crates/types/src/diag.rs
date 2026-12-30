use levitas_diagnostics::{Severity, Span};

/// One compile-gate diagnostic with optional source path, line/column,
/// byte span, and secondary notes (for example expected/found types).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeDiagnostic {
    pub severity: Severity,
    pub path: Option<String>,
    pub line: usize,
    pub col: usize,
    pub span: Option<Span>,
    pub message: String,
    pub notes: Vec<String>,
}

impl TypeDiagnostic {
    pub fn error(
        path: Option<String>,
        line: usize,
        col: usize,
        span: Option<Span>,
        message: impl Into<String>,
    ) -> Self {
        TypeDiagnostic {
            severity: Severity::Error,
            path,
            line: line.max(1),
            col: col.max(1),
            span,
            message: message.into(),
            notes: Vec::new(),
        }
    }

    pub fn warning(
        path: Option<String>,
        line: usize,
        col: usize,
        span: Option<Span>,
        message: impl Into<String>,
    ) -> Self {
        TypeDiagnostic {
            severity: Severity::Warning,
            path,
            line: line.max(1),
            col: col.max(1),
            span,
            message: message.into(),
            notes: Vec::new(),
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    pub fn with_type_notes(mut self, expected: &str, found: &str) -> Self {
        self.notes.push(format!("expected type: {expected}"));
        self.notes.push(format!("found type: {found}"));
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity.is_error()
    }

    /// Render as `PATH:LINE:COL: severity: MESSAGE` (SPEC §12.1).
    pub fn render(&self) -> String {
        let path = self.path.as_deref().unwrap_or("<source>");
        format!(
            "{}:{}:{}: {}: {}",
            path,
            self.line,
            self.col,
            self.severity.as_str(),
            self.message
        )
    }

    /// Render the diagnostic followed by indented notes.
    pub fn render_with_notes(&self) -> String {
        let mut out = self.render();
        for note in &self.notes {
            out.push('\n');
            out.push_str("  note: ");
            out.push_str(note);
        }
        out
    }
}
