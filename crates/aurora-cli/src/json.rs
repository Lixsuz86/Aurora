//! Minimal JSON emission helpers used by the machine-readable CLI modes.

use aurora_ast::SourceFile;
use aurora_lexer::Diagnostic;
use std::fmt::Write as _;

/// Escapes `input` so it can be embedded in a JSON string literal.
#[must_use]
pub fn escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out
}

/// Serializes a diagnostic as a JSON object with line/column information.
#[must_use]
pub fn diagnostic_object(diagnostic: &Diagnostic, file: &SourceFile) -> String {
    let location = file.location(diagnostic.span.start);
    let label = diagnostic
        .label
        .as_ref()
        .map_or_else(|| "null".to_string(), |label| {
            format!("\"{}\"", escape(label))
        });
    let hints = diagnostic
        .hints
        .iter()
        .map(|hint| format!("\"{}\"", escape(hint)))
        .collect::<Vec<_>>()
        .join(",");

    format!(
        "{{\"level\":\"{}\",\"message\":\"{}\",\"line\":{},\"column\":{},\"start\":{},\"end\":{},\"label\":{},\"hints\":[{}]}}",
        diagnostic.level,
        escape(&diagnostic.message),
        location.line,
        location.column,
        diagnostic.span.start,
        diagnostic.span.end,
        label,
        hints
    )
}

/// Splits diagnostics into `errors` and `warnings` JSON arrays.
#[must_use]
pub fn diagnostic_arrays(diagnostics: &[Diagnostic], file: &SourceFile) -> (String, String) {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    for diagnostic in diagnostics {
        let object = diagnostic_object(diagnostic, file);
        if diagnostic.level == aurora_lexer::DiagnosticLevel::Error {
            errors.push(object);
        } else {
            warnings.push(object);
        }
    }

    (errors.join(","), warnings.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_escape_control_characters() {
        assert_eq!(escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
