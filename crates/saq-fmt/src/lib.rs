//! Deterministic token-based Saq formatter.

use saq_lexer::{lex, LexError, Token, TokenKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
}

impl Default for LineEnding {
    fn default() -> Self {
        Self::Lf
    }
}

#[derive(Clone, Debug)]
pub struct FormatOptions {
    pub indent_width: usize,
    pub use_tabs: bool,
    pub line_ending: LineEnding,
    pub final_newline: bool,
    /// Maximum line width for layout wrapping. `0` disables wrapping.
    pub max_width: usize,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            indent_width: 4,
            use_tabs: false,
            line_ending: LineEnding::Lf,
            final_newline: true,
            max_width: 100,
        }
    }
}

/// Format a Saq source file. The formatter is idempotent and preserves all
/// tokens (including doc comments); ordinary comments are skipped by the
/// lexer.
pub fn format_source(source: &str) -> Result<String, Vec<LexError>> {
    format_source_with_options(source, &FormatOptions::default())
}

/// Format with explicit indentation and line-ending options.
pub fn format_source_with_options(
    source: &str,
    options: &FormatOptions,
) -> Result<String, Vec<LexError>> {
    let output = lex(source);
    if !output.errors.is_empty() {
        return Err(output.errors);
    }
    let tokens = output
        .tokens
        .iter()
        .filter(|token| !matches!(token.kind, TokenKind::Eof))
        .collect::<Vec<_>>();
    let mut formatted = Formatter::new(source, &tokens, options).format();
    formatted = wrap_long_lines(&formatted, options);
    if !options.final_newline {
        while formatted.ends_with('\n') {
            formatted.pop();
        }
    }
    if options.line_ending == LineEnding::Crlf {
        formatted = formatted.replace('\n', "\r\n");
    }
    Ok(formatted)
}

struct Formatter<'a> {
    source: &'a str,
    tokens: &'a [&'a Token],
    out: String,
    indent: usize,
    line_start: bool,
    paren_depth: usize,
    angle_depth: usize,
    options: FormatOptions,
}

impl<'a> Formatter<'a> {
    fn new(source: &'a str, tokens: &'a [&'a Token], options: &FormatOptions) -> Self {
        Self {
            source,
            tokens,
            out: String::new(),
            indent: 0,
            line_start: true,
            paren_depth: 0,
            angle_depth: 0,
            options: options.clone(),
        }
    }

    fn indent_unit(&self) -> String {
        if self.options.use_tabs {
            "\t".to_string()
        } else {
            " ".repeat(self.options.indent_width.max(1))
        }
    }

    fn text(&self, token: &Token) -> &'a str {
        &self.source[token.span.start..token.span.end]
    }

    fn write(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.line_start {
            self.out.push_str(&self.indent_unit().repeat(self.indent));
            self.line_start = false;
        }
        self.out.push_str(text);
    }

    fn space(&mut self) {
        if self.line_start {
            return;
        }
        if !self.out.ends_with([' ', '\n']) {
            self.out.push(' ');
        }
    }

    fn newline(&mut self) {
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        if !self.out.ends_with('\n') {
            self.out.push('\n');
        }
        self.line_start = true;
    }

    fn format(mut self) -> String {
        let mut index = 0;
        while index < self.tokens.len() {
            let token = self.tokens[index];
            let next = self.tokens.get(index + 1).copied();
            let prev = index.checked_sub(1).map(|i| self.tokens[i]);
            match &token.kind {
                TokenKind::LBrace => {
                    self.angle_depth = 0;
                    if matches!(next.map(|token| &token.kind), Some(TokenKind::RBrace)) {
                        self.space();
                        self.write("{}");
                        let after = self.tokens.get(index + 2).copied();
                        match after.map(|token| &token.kind) {
                            Some(TokenKind::Else)
                            | Some(TokenKind::Semicolon)
                            | Some(TokenKind::Comma)
                            | Some(TokenKind::RParen)
                            | Some(TokenKind::RBracket)
                            | Some(TokenKind::Dot) => {}
                            _ => self.newline(),
                        }
                        index += 2;
                        continue;
                    }
                    self.space();
                    self.write("{");
                    self.newline();
                    self.indent += 1;
                }
                TokenKind::RBrace => {
                    self.angle_depth = 0;
                    self.indent = self.indent.saturating_sub(1);
                    if !self.line_start {
                        self.newline();
                    }
                    self.write("}");
                    match next.map(|token| &token.kind) {
                        Some(TokenKind::Else) => self.space(),
                        Some(TokenKind::Semicolon)
                        | Some(TokenKind::Comma)
                        | Some(TokenKind::RParen)
                        | Some(TokenKind::RBracket)
                        | Some(TokenKind::Dot) => {}
                        _ => self.newline(),
                    }
                }
                TokenKind::Semicolon => {
                    self.angle_depth = 0;
                    self.write(";");
                    self.newline();
                }
                TokenKind::Comma => {
                    self.write(",");
                    self.space();
                }
                TokenKind::Colon => {
                    self.write(":");
                    self.space();
                }
                TokenKind::ColonColon => self.write("::"),
                TokenKind::Lt => {
                    if self.is_generic_open(token, prev, next) {
                        self.angle_depth += 1;
                        self.write("<");
                    } else {
                        self.space();
                        self.write("<");
                        self.space();
                    }
                }
                TokenKind::Gt => {
                    if self.angle_depth > 0 {
                        self.angle_depth -= 1;
                        self.write(">");
                    } else {
                        self.space();
                        self.write(">");
                        self.space();
                    }
                }
                TokenKind::Dot | TokenKind::DotDot | TokenKind::DotDotEq => {
                    self.write(self.text(token))
                }
                TokenKind::LParen => {
                    self.write("(");
                    self.paren_depth += 1;
                }
                TokenKind::RParen => {
                    self.paren_depth = self.paren_depth.saturating_sub(1);
                    self.write(")");
                }
                TokenKind::LBracket => self.write("["),
                TokenKind::RBracket => self.write("]"),
                TokenKind::DocComment(_) => {
                    if !self.line_start {
                        self.newline();
                    }
                    self.write(self.text(token).trim_end());
                    self.newline();
                }
                TokenKind::Arrow | TokenKind::FatArrow => {
                    self.space();
                    self.write(self.text(token));
                    self.space();
                }
                TokenKind::Amp => {
                    if !matches!(
                        prev.map(|token| &token.kind),
                        Some(TokenKind::LParen)
                            | Some(TokenKind::LBracket)
                            | Some(TokenKind::LBrace)
                            | Some(TokenKind::Comma)
                            | Some(TokenKind::Colon)
                            | Some(TokenKind::ColonColon)
                            | Some(TokenKind::Dot)
                    ) {
                        self.space();
                    }
                    self.write("&");
                }
                TokenKind::Star if is_binary_position(prev) => {
                    self.space();
                    self.write("*");
                    self.space();
                }
                TokenKind::Minus if is_binary_position(prev) => {
                    self.space();
                    self.write("-");
                    self.space();
                }
                TokenKind::Star | TokenKind::Minus | TokenKind::Bang | TokenKind::Tilde => {
                    self.write(self.text(token));
                }
                kind if is_operator(kind) => {
                    self.space();
                    self.write(self.text(token));
                    self.space();
                }
                TokenKind::Mut if matches!(prev.map(|token| &token.kind), Some(TokenKind::Amp)) => {
                    self.write("mut");
                }
                _ => {
                    if self.needs_space(prev) {
                        self.space();
                    }
                    self.write(self.text(token));
                }
            }
            index += 1;
        }
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
        self.out
    }

    fn is_generic_open(&self, current: &Token, prev: Option<&Token>, next: Option<&Token>) -> bool {
        let Some(prev) = prev else {
            return false;
        };
        let Some(next) = next else {
            return false;
        };
        if current.span.start != prev.span.end {
            return false;
        }
        matches!(
            prev.kind,
            TokenKind::Ident(_) | TokenKind::SelfType | TokenKind::Gt
        ) && matches!(
            next.kind,
            TokenKind::Ident(_)
                | TokenKind::Lifetime(_)
                | TokenKind::SelfType
                | TokenKind::Amp
                | TokenKind::LBracket
                | TokenKind::Lt
                | TokenKind::Dyn
        )
    }

    fn needs_space(&self, prev: Option<&Token>) -> bool {
        let Some(prev) = prev else {
            return false;
        };
        match &prev.kind {
            TokenKind::LParen
            | TokenKind::LBracket
            | TokenKind::Dot
            | TokenKind::DotDot
            | TokenKind::DotDotEq
            | TokenKind::ColonColon
            | TokenKind::Amp
            | TokenKind::Bang
            | TokenKind::Star
            | TokenKind::Minus
            | TokenKind::Lt => false,
            TokenKind::Colon => true,
            TokenKind::Comma => false,
            TokenKind::Mut if matches!(prev.kind, TokenKind::Mut) => true,
            _ => true,
        }
    }
}

fn is_operator(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Plus
            | TokenKind::Slash
            | TokenKind::Percent
            | TokenKind::Eq
            | TokenKind::EqEq
            | TokenKind::Ne
            | TokenKind::Le
            | TokenKind::Ge
            | TokenKind::AmpAmp
            | TokenKind::PipePipe
            | TokenKind::PlusEq
            | TokenKind::MinusEq
            | TokenKind::StarEq
            | TokenKind::SlashEq
            | TokenKind::PercentEq
            | TokenKind::Pipe
            | TokenKind::Caret
            | TokenKind::Shl
            | TokenKind::Shr
    )
}

fn is_binary_position(prev: Option<&Token>) -> bool {
    let Some(prev) = prev else {
        return false;
    };
    matches!(
        prev.kind,
        TokenKind::Ident(_)
            | TokenKind::Int { .. }
            | TokenKind::Float { .. }
            | TokenKind::Str(_)
            | TokenKind::Char(_)
            | TokenKind::True
            | TokenKind::False
            | TokenKind::SelfValue
            | TokenKind::SelfType
            | TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::RBrace
    )
}

fn wrap_long_lines(text: &str, options: &FormatOptions) -> String {
    if options.max_width == 0 {
        return text.to_string();
    }
    let mut wrapped = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            wrapped.push('\n');
        }
        if line.chars().count() <= options.max_width {
            wrapped.push_str(line);
        } else {
            wrapped.push_str(&wrap_line(line, options));
        }
    }
    wrapped
}

fn wrap_line(line: &str, options: &FormatOptions) -> String {
    let base_indent_length = line.len() - line.trim_start_matches([' ', '\t']).len();
    let base_indent = &line[..base_indent_length];
    let continuation = format!(
        "{base_indent}{}",
        if options.use_tabs {
            "\t".to_string()
        } else {
            " ".repeat(options.indent_width.max(1))
        }
    );
    let mut result = String::new();
    let mut prefix = base_indent.to_string();
    let mut remaining = line.trim_start();
    loop {
        if prefix.chars().count() + remaining.chars().count() <= options.max_width {
            result.push_str(&prefix);
            result.push_str(remaining.trim_end());
            break;
        }
        let candidates = split_candidates(remaining);
        if candidates.is_empty() {
            result.push_str(&prefix);
            result.push_str(remaining.trim_end());
            break;
        }
        let available = options.max_width.saturating_sub(prefix.chars().count());
        let mut cut = None;
        for candidate in &candidates {
            if *candidate <= available {
                cut = Some(*candidate);
            } else {
                break;
            }
        }
        let cut = cut.unwrap_or(candidates[0]);
        let (head, tail) = remaining.split_at(cut);
        result.push_str(&prefix);
        result.push_str(head.trim_end());
        result.push('\n');
        remaining = tail.trim_start();
        if remaining.is_empty() {
            break;
        }
        prefix = continuation.clone();
    }
    result
}

/// Split positions after commas and spaced binary operators that are safe to
/// turn into newlines. String literals are skipped; char literals cannot
/// contain the multi-character operator patterns used here.
fn split_candidates(text: &str) -> Vec<usize> {
    const OPERATORS: &[&str] = &[
        " && ", " || ", " + ", " - ", " * ", " / ", " == ", " != ", " <= ", " >= ",
    ];
    let bytes = text.as_bytes();
    let mut candidates = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    for (index, byte) in bytes.iter().enumerate() {
        let ch = *byte as char;
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            continue;
        }
        if ch == ',' {
            if bytes
                .get(index + 1)
                .is_some_and(|next| *next == b' ' || *next == b'\t')
                && !text[index + 1..].trim_start().is_empty()
            {
                candidates.push(index + 1);
            }
            continue;
        }
        if let Some(rest) = text.get(index..) {
            for operator in OPERATORS {
                if rest.starts_with(operator) {
                    let cut = index + operator.len() - 1;
                    if !text[cut..].trim().is_empty() {
                        candidates.push(cut);
                    }
                    break;
                }
            }
        }
    }
    candidates.sort_unstable();
    candidates.dedup();
    candidates
}
