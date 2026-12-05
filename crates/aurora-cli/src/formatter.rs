//! Aurora Source Code Formatter (aurora fmt).

use std::fs;
use std::io;
use std::path::Path;

/// Number of spaces used for a single indentation level.
const INDENT_WIDTH: usize = 4;

/// Formats raw Aurora source code according to the canonical language style guide.
///
/// The formatter is line oriented: it normalizes indentation, trailing
/// whitespace and spacing around common tokens while leaving string literals,
/// comments and block-comment bodies untouched.
#[must_use]
pub fn format_source(source: &str) -> String {
    // Strip a leading UTF-8 BOM so that byte offsets and output stay clean.
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);

    let mut formatted_lines: Vec<String> = Vec::new();
    let mut indent_level: usize = 0;
    let mut prev_was_empty = false;
    let mut block_comment_depth: usize = 0;

    for raw_line in source.lines() {
        let trimmed_end = raw_line.trim_end();

        // Inside a block comment: preserve the author's layout verbatim. Only
        // the trailing whitespace is normalized.
        if block_comment_depth > 0 {
            formatted_lines.push(trimmed_end.to_string());
            block_comment_depth = update_block_comment_depth(block_comment_depth, trimmed_end);
            continue;
        }

        let trimmed = trimmed_end.trim_start();

        // Collapse consecutive empty lines into a single blank line.
        if trimmed.is_empty() {
            if !prev_was_empty && !formatted_lines.is_empty() {
                formatted_lines.push(String::new());
                prev_was_empty = true;
            }
            continue;
        }
        prev_was_empty = false;

        // Dedent before printing when the line starts with one or more closing
        // braces (`}`, `};`, `} else {`, `}}`, ...).
        let leading_closes = trimmed.chars().take_while(|&c| c == '}').count();
        indent_level = indent_level.saturating_sub(leading_closes);

        // Comment-only lines are emitted as-is; everything else is normalized.
        let formatted_content = if trimmed.starts_with("//") || trimmed.starts_with("/*") {
            trimmed.to_string()
        } else {
            format_line_tokens(trimmed)
        };

        let indent = " ".repeat(indent_level * INDENT_WIDTH);
        formatted_lines.push(format!("{indent}{}", formatted_content.trim_end()));

        // Track multi-line block comments so their body is not reformatted.
        if !trimmed.starts_with("//") {
            block_comment_depth = update_block_comment_depth(block_comment_depth, trimmed);
        }

        // Update nesting depth based on real code braces (strings and comments
        // are ignored). `leading_closes` was subtracted before printing, so it
        // is added back here to compute the net depth after the whole line.
        let (opens, closes) = count_code_braces(trimmed);
        indent_level = indent_level
            .saturating_add(leading_closes)
            .saturating_add(opens)
            .saturating_sub(closes);
    }

    // Drop trailing blank lines.
    while formatted_lines.last().is_some_and(String::is_empty) {
        formatted_lines.pop();
    }

    let mut result = formatted_lines.join("\n");
    if !result.is_empty() {
        result.push('\n');
    }
    result
}

/// Normalizes spacing around operators, colons, commas and braces in a single
/// non-comment line. The implementation works on `char` indices and never
/// slices the original `&str` by those indices, which keeps it safe for
/// multi-byte UTF-8 input.
fn format_line_tokens(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 16);
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let len = chars.len();
    let mut in_string = false;
    let mut string_char = '"';
    let mut escaped = false;

    while i < len {
        let c = chars[i];

        // Track string literal boundaries to avoid modifying string contents.
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == string_char {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if c == '"' || c == '\'' {
            in_string = true;
            string_char = c;
            out.push(c);
            i += 1;
            continue;
        }

        // If a line comment starts, append the remainder untouched.
        if c == '/' && i + 1 < len && chars[i + 1] == '/' {
            out.extend(&chars[i..]);
            break;
        }

        // Commas: no space before, exactly one space after (trimmed at EOL).
        if c == ',' {
            trim_trailing_spaces(&mut out);
            out.push(',');
            out.push(' ');
            i += 1;
            while i < len && chars[i] == ' ' {
                i += 1;
            }
            continue;
        }

        // Colons in type annotations (e.g. `x: i64`), except `::`.
        if c == ':' && (i + 1 >= len || chars[i + 1] != ':') && (i == 0 || chars[i - 1] != ':') {
            trim_trailing_spaces(&mut out);
            out.push(':');
            out.push(' ');
            i += 1;
            while i < len && chars[i] == ' ' {
                i += 1;
            }
            continue;
        }

        // Two-character operators: `|>`, `->`, `=>`, `==`, `!=`, `<=`, `>=`,
        // `+=`, `-=`, `*=`, `/=`, `&&`, `||`.
        if i + 1 < len {
            let next = chars[i + 1];
            let pair = (c, next);
            if matches!(
                pair,
                ('|' | '-' | '=', '>')
                    | ('=' | '!' | '<' | '>' | '+' | '-' | '*' | '/', '=')
                    | ('&', '&')
                    | ('|', '|')
            ) {
                trim_trailing_spaces(&mut out);
                out.push(' ');
                out.push(c);
                out.push(next);
                out.push(' ');
                i += 2;
                while i < len && chars[i] == ' ' {
                    i += 1;
                }
                continue;
            }
        }

        // Single-character binary operators: `=`, `<`, `>`.
        if matches!(c, '=' | '<' | '>') {
            trim_trailing_spaces(&mut out);
            out.push(' ');
            out.push(c);
            out.push(' ');
            i += 1;
            while i < len && chars[i] == ' ' {
                i += 1;
            }
            continue;
        }

        // Opening brace `{`: ensure a single space before it if preceded by content.
        if c == '{' {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            out.push('{');
            i += 1;
            continue;
        }

        out.push(c);
        i += 1;
    }

    out
}

/// Removes trailing space characters from `out`.
fn trim_trailing_spaces(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
}

/// Counts opening and closing braces that are part of real code on `line`.
///
/// Braces inside string/char literals, line comments and block comments are
/// ignored. Block comments opened on a previous line are tracked separately by
/// the caller; only single-line comment spans are handled here.
fn count_code_braces(line: &str) -> (usize, usize) {
    let chars: Vec<char> = line.chars().collect();
    let mut opens = 0;
    let mut closes = 0;
    let mut i = 0;
    let mut in_string = false;
    let mut string_char = '"';
    let mut escaped = false;
    let mut block_comment_depth = 0;

    while i < chars.len() {
        let c = chars[i];

        if block_comment_depth > 0 {
            if i + 1 < chars.len() && c == '/' && chars[i + 1] == '*' {
                block_comment_depth += 1;
                i += 2;
            } else if i + 1 < chars.len() && c == '*' && chars[i + 1] == '/' {
                block_comment_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == string_char {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if c == '"' || c == '\'' {
            in_string = true;
            string_char = c;
            i += 1;
            continue;
        }

        if i + 1 < chars.len() && c == '/' && chars[i + 1] == '/' {
            break;
        }
        if i + 1 < chars.len() && c == '/' && chars[i + 1] == '*' {
            block_comment_depth += 1;
            i += 2;
            continue;
        }

        if c == '{' {
            opens += 1;
        } else if c == '}' {
            closes += 1;
        }
        i += 1;
    }

    (opens, closes)
}

/// Updates the block-comment nesting depth after scanning `line`.
///
/// Aurora supports nested block comments, hence the depth counter. When already
/// inside a comment everything is plain text; otherwise string literals and
/// `//` line comments are respected.
fn update_block_comment_depth(mut depth: usize, line: &str) -> usize {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut in_string = false;
    let mut string_char = '"';
    let mut escaped = false;

    while i < chars.len() {
        let c = chars[i];

        if depth > 0 {
            if i + 1 < chars.len() && c == '/' && chars[i + 1] == '*' {
                depth += 1;
                i += 2;
            } else if i + 1 < chars.len() && c == '*' && chars[i + 1] == '/' {
                depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == string_char {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if c == '"' || c == '\'' {
            in_string = true;
            string_char = c;
            i += 1;
            continue;
        }

        if i + 1 < chars.len() && c == '/' && chars[i + 1] == '/' {
            break;
        }
        if i + 1 < chars.len() && c == '/' && chars[i + 1] == '*' {
            depth += 1;
            i += 2;
            continue;
        }
        if i + 1 < chars.len() && c == '*' && chars[i + 1] == '/' {
            depth = depth.saturating_sub(1);
            i += 2;
            continue;
        }

        i += 1;
    }

    depth
}

/// Formats an Aurora file in place or checks whether formatting matches.
/// Returns `Ok(true)` if already formatted (or formatted successfully), `Ok(false)` if check failed.
pub fn format_file(path: &Path, check_only: bool) -> io::Result<bool> {
    let content = fs::read_to_string(path)?;
    let formatted = format_source(&content);

    if content == formatted {
        return Ok(true);
    }

    if check_only {
        return Ok(false);
    }

    fs::write(path, formatted)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_indentation_and_operators() {
        let unformatted = r"
fn calculate(x:i64,y:i64)->i64{
let mut total=x+y;
if total>10{
total+=5;
}
return total;
}
";

        let expected = "fn calculate(x: i64, y: i64) -> i64 {\n    let mut total = x+y;\n    if total > 10 {\n        total += 5;\n    }\n    return total;\n}\n";
        let formatted = format_source(unformatted);
        assert_eq!(formatted, expected);
    }

    #[test]
    fn test_format_else_branches_keep_indentation() {
        let unformatted = r"
fn sign(x: i64) -> i64 {
if x > 0 {
return 1;
} else if x < 0 {
return -1;
} else {
return 0;
}
}
";

        let expected = "fn sign(x: i64) -> i64 {\n    if x > 0 {\n        return 1;\n    } else if x < 0 {\n        return -1;\n    } else {\n        return 0;\n    }\n}\n";
        assert_eq!(format_source(unformatted), expected);
    }

    #[test]
    fn test_format_preserves_unicode_and_comments() {
        let source = "let mesaj = \"Türkçe\" // yorum\n";
        assert_eq!(format_source(source), source);
    }

    #[test]
    fn test_format_strips_utf8_bom() {
        let source = "\u{feff}fn main() {\n}\n";
        assert_eq!(format_source(source), "fn main() {\n}\n");
    }

    #[test]
    fn test_format_no_trailing_whitespace_after_comma() {
        let unformatted = "struct Point {\npub x: f64,\npub y: f64,\n}\n";
        let expected = "struct Point {\n    pub x: f64,\n    pub y: f64,\n}\n";
        assert_eq!(format_source(unformatted), expected);
    }

    #[test]
    fn test_format_preserves_block_comment_body() {
        let source = "/* Multi-line nested block comments\n   /* Inside inner comment */\n   Fully supported!\n*/\nlet x = 1\n";
        assert_eq!(format_source(source), source);
    }

    #[test]
    fn test_format_is_idempotent() {
        let source = "fn f(x: i64) -> i64 {\n    if x > 0 {\n        return 1;\n    } else {\n        return 0;\n    }\n}\n\n";
        let once = format_source(source);
        let twice = format_source(&once);
        assert_eq!(once, twice);
    }
}
