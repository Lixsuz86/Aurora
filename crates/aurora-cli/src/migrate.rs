//! `aurora migrate`: rewrite pre-0.2 Aurora sources to syntax v2.
//!
//! The migration is token based and preserves comments and formatting as much
//! as possible. Every edit is a byte-range replacement on the original source.
//! Constructs that cannot be rewritten mechanically are reported as notes so
//! the author can finish the migration by hand.

use aurora_lexer::{Lexer, Token, TokenKind};

/// Result of migrating one source file.
#[derive(Debug, Clone)]
pub struct MigrationReport {
    /// Rewritten source text.
    pub output: String,
    /// Human-readable notes about applied or unfinished rewrites.
    pub notes: Vec<String>,
    /// True when the migration changed the source text.
    pub changed: bool,
}

impl MigrationReport {
    fn new(source: &str, output: String, notes: Vec<String>) -> Self {
        let changed = source != output;
        Self {
            output,
            notes,
            changed,
        }
    }
}

/// One replacement on the original source.
#[derive(Debug, Clone)]
struct Edit {
    start: usize,
    end: usize,
    replacement: String,
}

/// Migrates `source` from the pre-0.2 syntax to syntax v2.
#[must_use]
pub fn migrate_source(source: &str) -> MigrationReport {
    let mut lexer = Lexer::new(source);
    let tokens = lexer.tokenize();
    let mut edits = Vec::new();
    let mut notes = Vec::new();

    if lexer
        .diagnostics()
        .iter()
        .any(|d| d.level == aurora_lexer::DiagnosticLevel::Error)
    {
        notes.push("source has lexical errors; migration is incomplete".to_string());
    }

    for index in 0..tokens.len() {
        let token = &tokens[index];
        match &token.kind {
            TokenKind::Ident(name) if name == "fn" => {
                edits.push(Edit {
                    start: token.span.start,
                    end: token.span.end,
                    replacement: "def".to_string(),
                });
            }
            TokenKind::Ident(name) if name == "trait" => {
                edits.push(Edit {
                    start: token.span.start,
                    end: token.span.end,
                    replacement: "protocol".to_string(),
                });
            }
            TokenKind::Ident(name) if name == "impl" => {
                migrate_impl(source, &tokens, index, &mut edits, &mut notes);
            }
            TokenKind::Ident(name) if name == "unsafe" => {
                let Some(next) = next_code(&tokens, index) else {
                    continue;
                };
                if is_ident(&tokens[next], "fn") {
                    // `unsafe fn` becomes `def` plus a `raw` body.
                    edits.push(Edit {
                        start: token.span.start,
                        end: tokens[next].span.start,
                        replacement: String::new(),
                    });
                    wrap_function_body_in_raw(&tokens, next, &mut edits, &mut notes);
                } else if tokens[next].kind == TokenKind::OpenBrace {
                    edits.push(Edit {
                        start: token.span.start,
                        end: token.span.end,
                        replacement: "raw".to_string(),
                    });
                } else {
                    notes.push(format!(
                        "unsafe at byte {} was not rewritten automatically",
                        token.span.start
                    ));
                }
            }
            TokenKind::Ident(name)
                if matches!(
                    name.as_str(),
                    "yield" | "mod" | "static" | "volatile" | "union" | "async" | "await"
                ) =>
            {
                notes.push(format!(
                    "keyword `{name}` no longer exists in v2; rewrite it by hand"
                ));
            }
            TokenKind::Let
                if next_code(&tokens, index).is_some_and(|n| {
                    is_ident(&tokens[n], "mut") || tokens[n].kind == TokenKind::Mut
                }) =>
            {
                let mutable = next_code(&tokens, index).unwrap_or(index);
                edits.push(Edit {
                    start: token.span.start,
                    end: tokens[mutable].span.end,
                    replacement: "var".to_string(),
                });
            }
            TokenKind::Fn => {
                edits.push(Edit {
                    start: token.span.start,
                    end: token.span.end,
                    replacement: "def".to_string(),
                });
            }
            TokenKind::Trait => {
                edits.push(Edit {
                    start: token.span.start,
                    end: token.span.end,
                    replacement: "protocol".to_string(),
                });
            }
            TokenKind::Impl => {
                migrate_impl(source, &tokens, index, &mut edits, &mut notes);
            }
            TokenKind::Unsafe => {
                let Some(next) = next_code(&tokens, index) else {
                    continue;
                };
                match tokens[next].kind {
                    TokenKind::Fn => {
                        // `unsafe fn` becomes `def` plus a `raw` body.
                        edits.push(Edit {
                            start: token.span.start,
                            end: tokens[next].span.start,
                            replacement: String::new(),
                        });
                        wrap_function_body_in_raw(&tokens, next, &mut edits, &mut notes);
                    }
                    TokenKind::OpenBrace => {
                        edits.push(Edit {
                            start: token.span.start,
                            end: token.span.end,
                            replacement: "raw".to_string(),
                        });
                    }
                    _ => notes.push(format!(
                        "unsafe at byte {} was not rewritten automatically",
                        token.span.start
                    )),
                }
            }
            TokenKind::DoubleColon => {
                let is_generic =
                    next_code(&tokens, index).is_some_and(|n| tokens[n].kind == TokenKind::Lt);
                if !is_generic {
                    edits.push(Edit {
                        start: token.span.start,
                        end: token.span.end,
                        replacement: ".".to_string(),
                    });
                }
            }
            TokenKind::Semicolon => {
                edits.push(Edit {
                    start: token.span.start,
                    end: token.span.end,
                    replacement: String::new(),
                });
            }
            TokenKind::Star => {
                if let Some((end_index, rendered)) = parse_pointer_type(&tokens, index, source) {
                    edits.push(Edit {
                        start: token.span.start,
                        end: tokens[end_index].span.end,
                        replacement: rendered,
                    });
                } else if is_expression_start(prev_unary(&tokens, index).map(|p| &tokens[p])) {
                    rewrite_deref(&tokens, index, &mut edits, &mut notes);
                }
            }
            TokenKind::Ampersand => {
                if is_expression_start(prev_unary(&tokens, index).map(|p| &tokens[p])) {
                    let (end, replacement) = if next_code(&tokens, index).is_some_and(|n| {
                        is_ident(&tokens[n], "mut") || tokens[n].kind == TokenKind::Mut
                    }) {
                        (
                            tokens[next_code(&tokens, index).unwrap_or(index)].span.end,
                            "ref mut".to_string(),
                        )
                    } else {
                        (token.span.end, "ref ".to_string())
                    };
                    edits.push(Edit {
                        start: token.span.start,
                        end,
                        replacement,
                    });
                }
            }
            TokenKind::OpenBrace => {
                if is_struct_literal(&tokens, index) {
                    if let Some(close) = matching_close(&tokens, index) {
                        let start = prev_code(&tokens, index)
                            .map_or(token.span.start, |name| tokens[name].span.end);
                        edits.push(Edit {
                            start,
                            end: token.span.end,
                            replacement: "(".to_string(),
                        });
                        edits.push(Edit {
                            start: tokens[close].span.start,
                            end: tokens[close].span.end,
                            replacement: ")".to_string(),
                        });
                    }
                }
            }
            TokenKind::Yield
            | TokenKind::Mod
            | TokenKind::Static
            | TokenKind::Volatile
            | TokenKind::Union
            | TokenKind::Async
            | TokenKind::Await => {
                notes.push(format!(
                    "keyword `{}` no longer exists in v2; rewrite it by hand",
                    token.kind
                ));
            }
            _ => {}
        }
    }

    let output = apply_edits(source, &mut edits);
    MigrationReport::new(source, output, notes)
}

fn migrate_impl(
    source: &str,
    tokens: &[Token],
    index: usize,
    edits: &mut Vec<Edit>,
    notes: &mut Vec<String>,
) {
    let Some(open) = find_body_open(tokens, index) else {
        edits.push(Edit {
            start: tokens[index].span.start,
            end: tokens[index].span.end,
            replacement: "extend".to_string(),
        });
        return;
    };

    if let Some(for_index) = find_token_at_depth(tokens, index, open, &TokenKind::For) {
        let trait_text = source[tokens[index].span.end..tokens[for_index].span.start].trim();
        let type_text = source[tokens[for_index].span.end..tokens[open].span.start].trim();
        if trait_text.is_empty() || type_text.is_empty() {
            notes.push(format!(
                "impl at byte {} could not be converted to extend",
                tokens[index].span.start
            ));
            return;
        }
        edits.push(Edit {
            start: tokens[index].span.start,
            end: tokens[open].span.start,
            replacement: format!("extend {type_text}: {trait_text} "),
        });
    } else {
        edits.push(Edit {
            start: tokens[index].span.start,
            end: tokens[index].span.end,
            replacement: "extend".to_string(),
        });
    }
}

fn wrap_function_body_in_raw(
    tokens: &[Token],
    fn_index: usize,
    edits: &mut Vec<Edit>,
    notes: &mut Vec<String>,
) {
    let Some(open) = find_body_open(tokens, fn_index) else {
        notes.push(format!(
            "unsafe fn at byte {} has no body to wrap in raw",
            tokens[fn_index].span.start
        ));
        return;
    };
    let Some(close) = matching_close(tokens, open) else {
        notes.push(format!(
            "unsafe fn at byte {} has an unbalanced body",
            tokens[fn_index].span.start
        ));
        return;
    };

    edits.push(Edit {
        start: tokens[open].span.end,
        end: tokens[open].span.end,
        replacement: " raw {".to_string(),
    });
    edits.push(Edit {
        start: tokens[close].span.start,
        end: tokens[close].span.start,
        replacement: " } ".to_string(),
    });
}

fn rewrite_deref(tokens: &[Token], index: usize, edits: &mut Vec<Edit>, notes: &mut Vec<String>) {
    let Some(first) = next_code(tokens, index) else {
        return;
    };
    if !matches!(&tokens[first].kind, TokenKind::Ident(_)) {
        notes.push(format!(
            "dereference at byte {} needs a manual rewrite to `[0]`",
            tokens[index].span.start
        ));
        return;
    }

    let mut end = first;
    while let Some(dot) = next_code(tokens, end) {
        if tokens[dot].kind != TokenKind::Dot {
            break;
        }
        let Some(field) = next_code(tokens, dot) else {
            break;
        };
        if !matches!(&tokens[field].kind, TokenKind::Ident(_)) {
            break;
        }
        end = field;
    }

    edits.push(Edit {
        start: tokens[index].span.start,
        end: tokens[index].span.end,
        replacement: String::new(),
    });
    edits.push(Edit {
        start: tokens[end].span.end,
        end: tokens[end].span.end,
        replacement: "[0]".to_string(),
    });
}

/// Parses an old `*mut T` / `*const T` type and renders `MutPtr<T>` / `Ptr<T>`.
fn parse_pointer_type(tokens: &[Token], index: usize, source: &str) -> Option<(usize, String)> {
    if !is_type_position(prev_code(tokens, index).map(|p| &tokens[p])) {
        return None;
    }
    parse_pointer_type_at(tokens, index, source)
}

fn parse_pointer_type_at(tokens: &[Token], index: usize, source: &str) -> Option<(usize, String)> {
    if tokens[index].kind != TokenKind::Star {
        return None;
    }
    let mutable_index = next_code(tokens, index)?;
    let is_mut = is_ident(&tokens[mutable_index], "mut");
    let is_const = is_ident(&tokens[mutable_index], "const");
    let mutable = if is_mut {
        true
    } else if is_const {
        false
    } else {
        match &tokens[mutable_index].kind {
            TokenKind::Mut => true,
            TokenKind::Const => false,
            _ => return None,
        }
    };
    let inner_index = next_code(tokens, mutable_index)?;

    let (end, inner) = if tokens[inner_index].kind == TokenKind::Star {
        parse_pointer_type_at(tokens, inner_index, source)?
    } else if matches!(&tokens[inner_index].kind, TokenKind::Ident(_)) {
        let mut end = inner_index;
        if let Some(lt) = next_code(tokens, end) {
            if tokens[lt].kind == TokenKind::Lt {
                end = matching_angle(tokens, lt)?;
            }
        }
        let text = source[tokens[inner_index].span.start..tokens[end].span.end].to_string();
        (end, text)
    } else {
        return None;
    };

    let rendered = if mutable {
        format!("MutPtr<{inner}>")
    } else {
        format!("Ptr<{inner}>")
    };
    Some((end, rendered))
}

fn matching_angle(tokens: &[Token], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        match &token.kind {
            TokenKind::Lt => depth += 1,
            TokenKind::Gt => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index);
                }
            }
            TokenKind::Shr => {
                depth = depth.saturating_sub(2);
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_type_position(previous: Option<&Token>) -> bool {
    previous.is_none_or(|token| {
        matches!(
            token.kind,
            TokenKind::Colon
                | TokenKind::Arrow
                | TokenKind::Comma
                | TokenKind::OpenParen
                | TokenKind::OpenBracket
                | TokenKind::Lt
                | TokenKind::Star
                | TokenKind::Ampersand
                | TokenKind::Type
        )
    })
}

fn is_expression_start(previous: Option<&Token>) -> bool {
    previous.is_none_or(|token| {
        matches!(
            token.kind,
            TokenKind::OpenParen
                | TokenKind::OpenBracket
                | TokenKind::OpenBrace
                | TokenKind::Comma
                | TokenKind::Colon
                | TokenKind::Equal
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
                | TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::Percent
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
                | TokenKind::Tilde
                | TokenKind::FatArrow
                | TokenKind::Arrow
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
                | TokenKind::Newline
                | TokenKind::Semicolon
        )
    })
}

fn is_struct_literal(tokens: &[Token], index: usize) -> bool {
    let Some(name_index) = prev_code(tokens, index) else {
        return false;
    };
    let TokenKind::Ident(name) = &tokens[name_index].kind else {
        return false;
    };
    if !name.starts_with(|ch: char| ch.is_ascii_uppercase()) {
        return false;
    }

    if let Some(before) = prev_code(tokens, name_index) {
        if matches!(
            tokens[before].kind,
            TokenKind::Struct
                | TokenKind::Enum
                | TokenKind::Trait
                | TokenKind::Impl
                | TokenKind::Protocol
                | TokenKind::Extend
                | TokenKind::Union
        ) {
            return false;
        }
    }

    let Some(first) = next_code(tokens, index) else {
        return false;
    };
    match &tokens[first].kind {
        TokenKind::CloseBrace => true,
        TokenKind::Ident(_) => next_code(tokens, first).is_some_and(|next| {
            matches!(
                tokens[next].kind,
                TokenKind::Colon | TokenKind::Comma | TokenKind::CloseBrace
            )
        }),
        _ => false,
    }
}

fn find_body_open(tokens: &[Token], start: usize) -> Option<usize> {
    let mut paren: isize = 0;
    let mut bracket: isize = 0;
    for (index, token) in tokens.iter().enumerate().skip(start + 1) {
        match &token.kind {
            TokenKind::OpenParen => paren += 1,
            TokenKind::CloseParen => paren -= 1,
            TokenKind::OpenBracket => bracket += 1,
            TokenKind::CloseBracket => bracket -= 1,
            TokenKind::OpenBrace if paren == 0 && bracket == 0 => return Some(index),
            TokenKind::Semicolon | TokenKind::CloseBrace if paren == 0 && bracket == 0 => {
                return None;
            }
            _ => {}
        }
    }
    None
}

fn find_token_at_depth(
    tokens: &[Token],
    start: usize,
    end: usize,
    wanted: &TokenKind,
) -> Option<usize> {
    let mut paren: isize = 0;
    let mut bracket: isize = 0;
    for (index, token) in tokens.iter().enumerate().take(end).skip(start + 1) {
        match &token.kind {
            TokenKind::OpenParen => paren += 1,
            TokenKind::CloseParen => paren -= 1,
            TokenKind::OpenBracket => bracket += 1,
            TokenKind::CloseBracket => bracket -= 1,
            _ if paren == 0 && bracket == 0 && token.kind == *wanted => return Some(index),
            _ => {}
        }
    }
    None
}

fn matching_close(tokens: &[Token], open: usize) -> Option<usize> {
    let (open_kind, close_kind) = match &tokens[open].kind {
        TokenKind::OpenBrace => (TokenKind::OpenBrace, TokenKind::CloseBrace),
        TokenKind::OpenParen => (TokenKind::OpenParen, TokenKind::CloseParen),
        TokenKind::OpenBracket => (TokenKind::OpenBracket, TokenKind::CloseBracket),
        _ => return None,
    };

    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        if token.kind == open_kind {
            depth += 1;
        } else if token.kind == close_kind {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

fn is_ident(token: &Token, name: &str) -> bool {
    matches!(&token.kind, TokenKind::Ident(actual) if actual == name)
}

fn next_code(tokens: &[Token], index: usize) -> Option<usize> {
    let mut cursor = index + 1;
    while cursor < tokens.len() {
        if !matches!(
            tokens[cursor].kind,
            TokenKind::Newline | TokenKind::Semicolon | TokenKind::Eof
        ) {
            return Some(cursor);
        }
        cursor += 1;
    }
    None
}

fn prev_code(tokens: &[Token], index: usize) -> Option<usize> {
    let mut cursor = index;
    while cursor > 0 {
        cursor -= 1;
        if !matches!(
            tokens[cursor].kind,
            TokenKind::Newline | TokenKind::Semicolon | TokenKind::Eof
        ) {
            return Some(cursor);
        }
    }
    None
}

/// Previous token for unary-operator detection. Newlines are meaningful here:
/// a `*` or `&` at the start of a line begins an expression.
fn prev_unary(tokens: &[Token], index: usize) -> Option<usize> {
    let mut cursor = index;
    while cursor > 0 {
        cursor -= 1;
        if !matches!(tokens[cursor].kind, TokenKind::Semicolon | TokenKind::Eof) {
            return Some(cursor);
        }
    }
    None
}

fn apply_edits(source: &str, edits: &mut [Edit]) -> String {
    edits.sort_by_key(|edit| (edit.start, edit.end));

    let mut output = String::with_capacity(source.len());
    let mut cursor = 0usize;
    for edit in edits.iter() {
        if edit.start < cursor {
            continue;
        }
        output.push_str(&source[cursor..edit.start]);
        output.push_str(&edit.replacement);
        cursor = edit.end;
    }
    output.push_str(&source[cursor..]);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn migrate(source: &str) -> String {
        migrate_source(source).output
    }

    #[test]
    fn test_migrate_keywords_and_semicolons() {
        let source = "fn add(a: i32, b: i32) -> i32 {\n    let mut total = a + b;\n    total\n}\n";
        let expected = "def add(a: i32, b: i32) -> i32 {\n    var total = a + b\n    total\n}\n";
        assert_eq!(migrate(source), expected);
    }

    #[test]
    fn test_migrate_paths_and_generics() {
        let source = "let a = Status::Active;\nlet b = identity::<i64>(1);\n";
        let expected = "let a = Status.Active\nlet b = identity::<i64>(1)\n";
        assert_eq!(migrate(source), expected);
    }

    #[test]
    fn test_migrate_trait_impl() {
        let source = "trait Draw {\n    fn draw(self);\n}\nimpl Draw for Circle {\n    fn draw(self) { }\n}\n";
        let expected = "protocol Draw {\n    def draw(self)\n}\nextend Circle: Draw {\n    def draw(self) { }\n}\n";
        assert_eq!(migrate(source), expected);
    }

    #[test]
    fn test_migrate_pointers_and_ref() {
        let source = "fn f(p: *mut u8, q: *const u8) {\n    let r = &x;\n    *p = 1;\n}\n";
        let expected = "def f(p: MutPtr<u8>, q: Ptr<u8>) {\n    let r = ref x\n    p[0] = 1\n}\n";
        assert_eq!(migrate(source), expected);
    }

    #[test]
    fn test_migrate_unsafe_fn_wraps_raw() {
        let source = "unsafe fn poke(p: *mut u8) {\n    *p = 1;\n}\n";
        let expected = "def poke(p: MutPtr<u8>) { raw {\n    p[0] = 1\n } }\n";
        assert_eq!(migrate(source), expected);
    }

    #[test]
    fn test_migrate_struct_literal() {
        let source = "let p = Point {\n    x: 1,\n    y: 2,\n};\n";
        let expected = "let p = Point(\n    x: 1,\n    y: 2,\n)\n";
        assert_eq!(migrate(source), expected);
    }
}
