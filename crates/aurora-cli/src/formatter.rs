//! Aurora Source Code Formatter (aurora fmt).
//!
//! The formatter is token based: each code line is re-lexed and printed with
//! canonical spacing. Indentation is derived from brace nesting, comments and
//! string literals are preserved verbatim, and legacy semicolons are removed.

use aurora_lexer::{DiagnosticLevel, Lexer, Token, TokenKind};
use std::fs;
use std::io;
use std::path::Path;

/// Number of spaces used for a single indentation level.
const INDENT_WIDTH: usize = 4;

/// Formats raw Aurora source code according to the canonical language style guide.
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
        // braces (`}`, `} else {`, `}}`, ...).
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

/// Formats one code line with canonical token spacing. A trailing `//` comment
/// is preserved as-is.
fn format_line_tokens(line: &str) -> String {
    let (code, comment) = split_line_comment(line);
    let formatted = format_code_tokens(code.trim_end());

    match comment {
        Some(comment) if formatted.is_empty() => comment.to_string(),
        Some(comment) => format!("{formatted} {comment}"),
        None => formatted,
    }
}

/// Splits a line into code and an optional `//` comment, ignoring `//` inside
/// string and char literals.
fn split_line_comment(line: &str) -> (&str, Option<&str>) {
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut in_string = false;
    let mut string_char = '"';
    let mut escaped = false;

    let mut i = 0;
    while i < chars.len() {
        let (offset, c) = chars[i];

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

        if c == '/' && i + 1 < chars.len() && chars[i + 1].1 == '/' {
            return (&line[..offset], Some(&line[offset..]));
        }
        i += 1;
    }

    (line, None)
}

/// Re-lexes a code fragment and prints it with canonical spacing.
fn format_code_tokens(code: &str) -> String {
    if code.is_empty() {
        return String::new();
    }

    let mut lexer = Lexer::new(code);
    let tokens = lexer.tokenize();
    if lexer
        .diagnostics()
        .iter()
        .any(|d| d.level == DiagnosticLevel::Error)
    {
        // Never corrupt a line that the lexer cannot understand.
        return code.trim_end().to_string();
    }

    let mut out = String::with_capacity(code.len() + 8);
    let mut prev: Option<&Token> = None;
    let mut prev_prev: Option<&Token> = None;
    let mut prev_generic = false;

    let generic_open = generic_angle_flags(&tokens);

    for (index, token) in tokens.iter().enumerate() {
        if matches!(
            token.kind,
            TokenKind::Eof | TokenKind::Newline | TokenKind::Semicolon
        ) {
            continue;
        }

        let text = &code[token.span.start..token.span.end];
        let cur_generic = generic_open[index];
        if needs_space(prev, prev_prev, token, cur_generic, prev_generic)
            && !out.is_empty()
            && !out.ends_with(' ')
        {
            out.push(' ');
        }
        out.push_str(text);
        prev_prev = prev;
        prev = Some(token);
        prev_generic = cur_generic;
    }

    out.trim_end().to_string()
}

/// Marks `<`, `>`, and `>>` tokens that belong to generic argument lists.
fn generic_angle_flags(tokens: &[Token]) -> Vec<bool> {
    let mut flags = vec![false; tokens.len()];
    let mut depth: usize = 0;

    for (index, token) in tokens.iter().enumerate() {
        match token.kind {
            TokenKind::Lt => {
                let prev = index.checked_sub(1).and_then(|i| tokens.get(i));
                let next = tokens.get(index + 1);
                let is_generic = depth > 0 || prev.is_some_and(|p| opens_generic(p, next));
                if is_generic {
                    flags[index] = true;
                    depth += 1;
                }
            }
            TokenKind::Gt if depth > 0 => {
                flags[index] = true;
                depth -= 1;
            }
            TokenKind::Shr if depth >= 2 => {
                flags[index] = true;
                depth -= 2;
            }
            _ => {}
        }
    }

    flags
}

fn opens_generic(prev: &Token, next: Option<&Token>) -> bool {
    match &prev.kind {
        TokenKind::DoubleColon => true,
        TokenKind::Ident(name) => {
            starts_upper(name)
                || next.is_some_and(|token| match &token.kind {
                    TokenKind::Ident(next_name) => starts_upper(next_name),
                    _ => false,
                })
        }
        _ => false,
    }
}

fn starts_upper(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_uppercase())
}

/// Decides whether `cur` should be preceded by a single space.
fn needs_space(
    prev: Option<&Token>,
    prev_prev: Option<&Token>,
    cur: &Token,
    cur_generic: bool,
    prev_generic: bool,
) -> bool {
    let Some(prev) = prev else {
        return false;
    };
    let pk = &prev.kind;
    let ck = &cur.kind;

    if cur_generic {
        return false;
    }

    // Inside a generic argument list types follow `<` directly (no space).
    if prev_generic
        && matches!(
            ck,
            TokenKind::Ident(_)
                | TokenKind::SelfType
                | TokenKind::OpenParen
                | TokenKind::OpenBracket
        )
    {
        return false;
    }

    // No space before closing delimiters and separators.
    if matches!(
        ck,
        TokenKind::CloseParen
            | TokenKind::CloseBracket
            | TokenKind::Comma
            | TokenKind::Colon
            | TokenKind::Dot
            | TokenKind::DoubleColon
            | TokenKind::Question
            | TokenKind::DotDot
            | TokenKind::DotDotEq
    ) {
        return false;
    }

    if matches!(pk, TokenKind::DotDot | TokenKind::DotDotEq) {
        return false;
    }

    // No space after opening delimiters, dots and `@`.
    if matches!(
        pk,
        TokenKind::OpenParen
            | TokenKind::OpenBracket
            | TokenKind::Dot
            | TokenKind::DoubleColon
            | TokenKind::At
    ) {
        return false;
    }

    if matches!(pk, TokenKind::Comma | TokenKind::Colon) {
        return true;
    }

    if matches!(ck, TokenKind::OpenParen) {
        return !(matches!(
            pk,
            TokenKind::Ident(_)
                | TokenKind::CloseParen
                | TokenKind::CloseBracket
                | TokenKind::Sizeof
                | TokenKind::Alignof
                | TokenKind::Ref
                | TokenKind::SelfValue
                | TokenKind::SelfType
        ) || prev_generic);
    }

    if matches!(ck, TokenKind::OpenBracket) {
        return !(matches!(
            pk,
            TokenKind::Ident(_) | TokenKind::CloseParen | TokenKind::CloseBracket
        ) || prev_generic);
    }

    if matches!(ck, TokenKind::OpenBrace) {
        return !matches!(
            pk,
            TokenKind::OpenBrace | TokenKind::OpenParen | TokenKind::OpenBracket
        );
    }

    if matches!(pk, TokenKind::OpenBrace) {
        return !matches!(ck, TokenKind::CloseBrace);
    }

    if matches!(ck, TokenKind::CloseBrace) {
        return !matches!(pk, TokenKind::OpenBrace);
    }

    if is_operator(ck) {
        return true;
    }

    if is_operator(pk) {
        return !is_prefix_operator(pk, prev_prev);
    }

    true
}

fn is_operator(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Percent
            | TokenKind::StarStar
            | TokenKind::PlusEq
            | TokenKind::MinusEq
            | TokenKind::StarEq
            | TokenKind::SlashEq
            | TokenKind::PercentEq
            | TokenKind::AmpEq
            | TokenKind::PipeEq
            | TokenKind::CaretEq
            | TokenKind::ShlEq
            | TokenKind::ShrEq
            | TokenKind::Equal
            | TokenKind::EqEq
            | TokenKind::Lt
            | TokenKind::LtEq
            | TokenKind::Gt
            | TokenKind::GtEq
            | TokenKind::BangEq
            | TokenKind::AmpAmp
            | TokenKind::PipePipe
            | TokenKind::Ampersand
            | TokenKind::Pipe
            | TokenKind::Caret
            | TokenKind::Tilde
            | TokenKind::Shl
            | TokenKind::Shr
            | TokenKind::DotDot
            | TokenKind::DotDotEq
            | TokenKind::PipeGt
            | TokenKind::Arrow
            | TokenKind::FatArrow
            | TokenKind::QuestionQuestion
            | TokenKind::Bang
    )
}

fn is_prefix_operator(kind: &TokenKind, before: Option<&Token>) -> bool {
    let unary_candidate = matches!(
        kind,
        TokenKind::Minus
            | TokenKind::Plus
            | TokenKind::Bang
            | TokenKind::Tilde
            | TokenKind::Star
            | TokenKind::Ampersand
    );
    if !unary_candidate {
        return false;
    }

    before.is_none_or(|token| {
        matches!(
            token.kind,
            TokenKind::OpenParen
                | TokenKind::OpenBracket
                | TokenKind::OpenBrace
                | TokenKind::Comma
                | TokenKind::Colon
                | TokenKind::Equal
                | TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::Percent
                | TokenKind::StarStar
                | TokenKind::PlusEq
                | TokenKind::MinusEq
                | TokenKind::StarEq
                | TokenKind::SlashEq
                | TokenKind::PercentEq
                | TokenKind::AmpEq
                | TokenKind::PipeEq
                | TokenKind::CaretEq
                | TokenKind::ShlEq
                | TokenKind::ShrEq
                | TokenKind::EqEq
                | TokenKind::BangEq
                | TokenKind::Lt
                | TokenKind::LtEq
                | TokenKind::Gt
                | TokenKind::GtEq
                | TokenKind::AmpAmp
                | TokenKind::PipePipe
                | TokenKind::Ampersand
                | TokenKind::Pipe
                | TokenKind::Caret
                | TokenKind::DotDot
                | TokenKind::DotDotEq
                | TokenKind::Arrow
                | TokenKind::FatArrow
                | TokenKind::PipeGt
                | TokenKind::QuestionQuestion
                | TokenKind::Return
                | TokenKind::Let
                | TokenKind::Var
                | TokenKind::In
                | TokenKind::If
                | TokenKind::While
                | TokenKind::Match
                | TokenKind::Break
        )
    })
}

/// Counts opening and closing braces that are part of real code on `line`.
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
    // The formatter always emits LF. Treat CRLF input as formatted when its
    // normalized form is canonical so Windows checkouts pass `fmt --check`.
    let uses_crlf = content.contains("\r\n");
    let normalized = content.replace("\r\n", "\n");
    let formatted = format_source(&normalized);

    if normalized == formatted {
        return Ok(true);
    }

    if check_only {
        return Ok(false);
    }

    let output = if uses_crlf {
        formatted.replace('\n', "\r\n")
    } else {
        formatted
    };
    fs::write(path, output)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_indentation_and_operators() {
        let unformatted = r"
def calculate(x:i64,y:i64)->i64{
var total=x+y
if total>10{
total+=5
}
total
}
";

        let expected = "def calculate(x: i64, y: i64) -> i64 {\n    var total = x + y\n    if total > 10 {\n        total += 5\n    }\n    total\n}\n";
        let formatted = format_source(unformatted);
        assert_eq!(formatted, expected);
    }

    #[test]
    fn test_format_else_branches_keep_indentation() {
        let unformatted = r"
def sign(x: i64) -> i64 {
if x > 0 {
return 1
} else if x < 0 {
return -1
} else {
return 0
}
}
";

        let expected = "def sign(x: i64) -> i64 {\n    if x > 0 {\n        return 1\n    } else if x < 0 {\n        return -1\n    } else {\n        return 0\n    }\n}\n";
        assert_eq!(format_source(unformatted), expected);
    }

    #[test]
    fn test_format_preserves_unicode_and_comments() {
        let source = "let mesaj = \"Türkçe\" // yorum\n";
        assert_eq!(format_source(source), source);
    }

    #[test]
    fn test_format_strips_utf8_bom() {
        let source = "\u{feff}def main() {\n}\n";
        assert_eq!(format_source(source), "def main() {\n}\n");
    }

    #[test]
    fn test_format_removes_semicolons() {
        let unformatted = "def main() {\n    let x = 1;\n}\n";
        let expected = "def main() {\n    let x = 1\n}\n";
        assert_eq!(format_source(unformatted), expected);
    }

    #[test]
    fn test_format_preserves_block_comment_body() {
        let source = "/* Multi-line nested block comments\n   /* Inside inner comment */\n   Fully supported!\n*/\nlet x = 1\n";
        assert_eq!(format_source(source), source);
    }

    #[test]
    fn test_format_is_idempotent() {
        let source = "def f(x: i64) -> i64 {\n    if x > 0 {\n        return 1\n    } else {\n        return 0\n    }\n}\n\n";
        let once = format_source(source);
        let twice = format_source(&once);
        assert_eq!(once, twice);
    }

    #[test]
    fn test_format_generics_and_enum_variants() {
        let source = "def area(shape: Shape) -> f64 {\n    match shape {\n        Shape.Circle(r) => r * r\n        Shape.Empty => 0.0\n    }\n}\n";
        assert_eq!(format_source(source), source);
    }
}
