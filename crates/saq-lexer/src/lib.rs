//! Lossless-enough lexer for Saq source files (`.saq`).
//!
//! The lexer records byte spans for every token and never panics on malformed
//! input; errors are collected so editor/tooling consumers can keep going.

use saq_common::Span;
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    // Literals
    Ident(String),
    Lifetime(String),
    Int { value: u128, suffix: Option<String> },
    Float { value: f64, suffix: Option<String> },
    Str(String),
    Char(char),
    DocComment(String),

    // Keywords
    Module,
    Import,
    As,
    Export,
    Pub,
    Let,
    Mut,
    Const,
    Struct,
    Enum,
    Trait,
    Impl,
    Fn,
    If,
    Else,
    While,
    For,
    In,
    Loop,
    Match,
    Return,
    Break,
    Continue,
    True,
    False,
    Async,
    Await,
    Effect,
    Contract,
    Requires,
    Ensures,
    Old,
    Result,
    Invariant,
    Unsafe,
    Extern,
    Type,
    Where,
    Dyn,
    SelfValue,
    SelfType,
    Pure,
    Move,

    // Delimiters and punctuation
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Semicolon,
    Comma,
    Colon,
    ColonColon,
    Dot,
    DotDot,
    DotDotEq,
    Arrow,
    FatArrow,
    Eq,
    EqEq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Amp,
    AmpAmp,
    Pipe,
    PipePipe,
    Caret,
    Bang,
    Tilde,
    Question,
    At,
    Hash,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    AmpEq,
    PipeEq,
    CaretEq,
    Shl,
    Shr,
    ShlEq,
    ShrEq,
    Eof,
}

impl TokenKind {
    pub fn describe(&self) -> &'static str {
        match self {
            TokenKind::Ident(_) => "identifier",
            TokenKind::Lifetime(_) => "lifetime",
            TokenKind::Int { .. } => "integer literal",
            TokenKind::Float { .. } => "float literal",
            TokenKind::Str(_) => "string literal",
            TokenKind::Char(_) => "character literal",
            TokenKind::DocComment(_) => "doc comment",
            TokenKind::Module => "`module`",
            TokenKind::Import => "`import`",
            TokenKind::As => "`as`",
            TokenKind::Export => "`export`",
            TokenKind::Pub => "`pub`",
            TokenKind::Let => "`let`",
            TokenKind::Mut => "`mut`",
            TokenKind::Const => "`const`",
            TokenKind::Struct => "`struct`",
            TokenKind::Enum => "`enum`",
            TokenKind::Trait => "`trait`",
            TokenKind::Impl => "`impl`",
            TokenKind::Fn => "`fn`",
            TokenKind::If => "`if`",
            TokenKind::Else => "`else`",
            TokenKind::While => "`while`",
            TokenKind::For => "`for`",
            TokenKind::In => "`in`",
            TokenKind::Loop => "`loop`",
            TokenKind::Match => "`match`",
            TokenKind::Return => "`return`",
            TokenKind::Break => "`break`",
            TokenKind::Continue => "`continue`",
            TokenKind::True => "`true`",
            TokenKind::False => "`false`",
            TokenKind::Async => "`async`",
            TokenKind::Await => "`await`",
            TokenKind::Effect => "`effect`",
            TokenKind::Contract => "`contract`",
            TokenKind::Requires => "`requires`",
            TokenKind::Ensures => "`ensures`",
            TokenKind::Old => "`old`",
            TokenKind::Result => "`result`",
            TokenKind::Invariant => "`invariant`",
            TokenKind::Unsafe => "`unsafe`",
            TokenKind::Extern => "`extern`",
            TokenKind::Type => "`type`",
            TokenKind::Where => "`where`",
            TokenKind::Dyn => "`dyn`",
            TokenKind::SelfValue => "`self`",
            TokenKind::SelfType => "`Self`",
            TokenKind::Pure => "`pure`",
            TokenKind::Move => "`move`",
            TokenKind::LBrace => "`{`",
            TokenKind::RBrace => "`}`",
            TokenKind::LParen => "`(`",
            TokenKind::RParen => "`)`",
            TokenKind::LBracket => "`[`",
            TokenKind::RBracket => "`]`",
            TokenKind::Semicolon => "`;`",
            TokenKind::Comma => "`,`",
            TokenKind::Colon => "`:`",
            TokenKind::ColonColon => "`::`",
            TokenKind::Dot => "`.`",
            TokenKind::DotDot => "`..`",
            TokenKind::DotDotEq => "`..=`",
            TokenKind::Arrow => "`->`",
            TokenKind::FatArrow => "`=>`",
            TokenKind::Eq => "`=`",
            TokenKind::EqEq => "`==`",
            TokenKind::Ne => "`!=`",
            TokenKind::Lt => "`<`",
            TokenKind::Le => "`<=`",
            TokenKind::Gt => "`>`",
            TokenKind::Ge => "`>=`",
            TokenKind::Plus => "`+`",
            TokenKind::Minus => "`-`",
            TokenKind::Star => "`*`",
            TokenKind::Slash => "`/`",
            TokenKind::Percent => "`%`",
            TokenKind::Amp => "`&`",
            TokenKind::AmpAmp => "`&&`",
            TokenKind::Pipe => "`|`",
            TokenKind::PipePipe => "`||`",
            TokenKind::Caret => "`^`",
            TokenKind::Bang => "`!`",
            TokenKind::Tilde => "`~`",
            TokenKind::Question => "`?`",
            TokenKind::At => "`@`",
            TokenKind::Hash => "`#`",
            TokenKind::PlusEq => "`+=`",
            TokenKind::MinusEq => "`-=`",
            TokenKind::StarEq => "`*=`",
            TokenKind::SlashEq => "`/=`",
            TokenKind::PercentEq => "`%=`",
            TokenKind::AmpEq => "`&=`",
            TokenKind::PipeEq => "`|=`",
            TokenKind::CaretEq => "`^=`",
            TokenKind::Shl => "`<<`",
            TokenKind::Shr => "`>>`",
            TokenKind::ShlEq => "`<<=`",
            TokenKind::ShrEq => "`>>=`",
            TokenKind::Eof => "end of file",
        }
    }

    pub fn is_keyword(&self) -> bool {
        use TokenKind::*;
        matches!(
            self,
            Module
                | Import
                | As
                | Export
                | Pub
                | Let
                | Mut
                | Const
                | Struct
                | Enum
                | Trait
                | Impl
                | Fn
                | If
                | Else
                | While
                | For
                | In
                | Loop
                | Match
                | Return
                | Break
                | Continue
                | True
                | False
                | Async
                | Await
                | Effect
                | Contract
                | Requires
                | Ensures
                | Old
                | Result
                | Invariant
                | Unsafe
                | Extern
                | Type
                | Where
                | Dyn
                | SelfValue
                | SelfType
                | Pure
                | Move
        )
    }

    /// A stable spelling for diagnostics and token dumps.
    pub fn spelling(&self) -> String {
        match self {
            TokenKind::Ident(value) => value.clone(),
            TokenKind::Lifetime(value) => format!("'{value}"),
            TokenKind::Int { value, suffix } => {
                format!("{value}{}", suffix.as_deref().unwrap_or(""))
            }
            TokenKind::Float { value, suffix } => {
                format!("{value}{}", suffix.as_deref().unwrap_or(""))
            }
            TokenKind::Str(value) => format!("{value:?}"),
            TokenKind::Char(value) => format!("{value:?}"),
            TokenKind::DocComment(value) => format!("///{value}"),
            other => other.describe().trim_matches('`').to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    pub fn new(kind: TokenKind, span: Span) -> Self {
        Self { kind, span }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message} at {span}")]
pub struct LexError {
    pub message: String,
    pub span: Span,
}

impl LexError {
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span,
        }
    }
}

impl fmt::Display for TokenKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.describe())
    }
}

#[derive(Clone, Debug, Default)]
pub struct LexOutput {
    pub tokens: Vec<Token>,
    pub errors: Vec<LexError>,
}

/// Lex an entire source file. Always terminates with an `Eof` token.
pub fn lex(source: &str) -> LexOutput {
    Lexer::new(source).run()
}

pub struct Lexer<'a> {
    source: &'a str,
    chars: Vec<char>,
    offsets: Vec<usize>,
    pos: usize,
    tokens: Vec<Token>,
    errors: Vec<LexError>,
    last_span: Span,
}

impl<'a> Lexer<'a> {
    pub fn new(source: &'a str) -> Self {
        let mut chars = Vec::with_capacity(source.len());
        let mut offsets = Vec::with_capacity(source.len() + 1);
        for (offset, ch) in source.char_indices() {
            chars.push(ch);
            offsets.push(offset);
        }
        offsets.push(source.len());
        Self {
            source,
            chars,
            offsets,
            pos: 0,
            tokens: Vec::new(),
            errors: Vec::new(),
            last_span: Span::empty(0),
        }
    }

    pub fn run(mut self) -> LexOutput {
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() {
                self.bump();
                continue;
            }
            let start = self.pos;
            match ch {
                '/' if self.peek_at(1) == Some('/') => self.line_comment(),
                '/' if self.peek_at(1) == Some('*') => self.block_comment(),
                '"' => self.string_literal(),
                '\'' => self.char_literal_or_lifetime(),
                '@' => {
                    self.bump();
                    self.push(TokenKind::At, start);
                }
                '#' => {
                    self.bump();
                    self.push(TokenKind::Hash, start);
                }
                _ if ch.is_ascii_digit() => self.number_literal(),
                _ if is_ident_start(ch) => self.identifier(),
                _ => {
                    if let Some(kind) = self.punctuation() {
                        self.push(kind, start);
                    } else {
                        self.bump();
                        self.errors.push(LexError::new(
                            format!("unexpected character {ch:?}"),
                            self.span_from(start),
                        ));
                    }
                }
            }
        }
        let end = self.source.len();
        self.tokens
            .push(Token::new(TokenKind::Eof, Span::empty(end)));
        LexOutput {
            tokens: self.tokens,
            errors: self.errors,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn offset(&self) -> usize {
        *self.offsets.get(self.pos).unwrap_or(&self.source.len())
    }

    fn span_from(&self, start: usize) -> Span {
        let start_byte = *self.offsets.get(start).unwrap_or(&self.source.len());
        LEX_COUNTER.with(|_| ());
        Span::new(start_byte, self.offset())
    }

    fn push(&mut self, kind: TokenKind, start: usize) {
        let span = self.span_from(start);
        self.last_span = span;
        self.tokens.push(Token::new(kind, span));
    }

    fn line_comment(&mut self) {
        let start = self.pos;
        self.bump();
        self.bump();
        if self.peek() == Some('/') {
            // Documentation comment: keep the text for tooling.
            self.bump();
            let text_start = self.pos;
            while let Some(ch) = self.peek() {
                if ch == '\n' {
                    break;
                }
                self.bump();
            }
            let text = self.slice_chars(text_start, self.pos);
            self.push(TokenKind::DocComment(text.trim_end().to_string()), start);
            return;
        }
        while let Some(ch) = self.peek() {
            if ch == '\n' {
                break;
            }
            self.bump();
        }
    }

    fn block_comment(&mut self) {
        let start = self.pos;
        self.bump();
        self.bump();
        let mut depth = 1usize;
        while let Some(ch) = self.peek() {
            if ch == '/' && self.peek_at(1) == Some('*') {
                self.bump();
                self.bump();
                depth += 1;
            } else if ch == '*' && self.peek_at(1) == Some('/') {
                self.bump();
                self.bump();
                depth -= 1;
                if depth == 0 {
                    self.last_span = self.span_from(start);
                    return;
                }
            } else {
                self.bump();
            }
        }
        self.errors.push(LexError::new(
            "unterminated block comment",
            self.span_from(start),
        ));
        self.last_span = self.span_from(start);
    }

    fn slice_chars(&self, start: usize, end: usize) -> String {
        self.chars[start..end].iter().collect()
    }

    fn identifier(&mut self) {
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if is_ident_continue(ch) {
                self.bump();
            } else {
                break;
            }
        }
        let text = self.slice_chars(start, self.pos);
        let kind = keyword(&text).unwrap_or(TokenKind::Ident(text));
        self.push(kind, start);
    }

    fn number_literal(&mut self) {
        let start = self.pos;
        let mut radix = 10u32;
        let mut is_float = false;

        if self.peek() == Some('0') {
            match self.peek_at(1) {
                Some('x') | Some('X') => {
                    self.bump();
                    self.bump();
                    radix = 16;
                }
                Some('b') | Some('B') => {
                    self.bump();
                    self.bump();
                    radix = 2;
                }
                Some('o') | Some('O') => {
                    self.bump();
                    self.bump();
                    radix = 8;
                }
                _ => {}
            }
        }

        if radix == 10 {
            let digits_start = self.pos;
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() || ch == '_' {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.peek() == Some('.') && self.peek_at(1) != Some('.') {
                let next = self.peek_at(1);
                if next.map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    is_float = true;
                    self.bump();
                    while let Some(ch) = self.peek() {
                        if ch.is_ascii_digit() || ch == '_' {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                }
            }
            if matches!(self.peek(), Some('e') | Some('E')) {
                let save = self.pos;
                self.bump();
                if matches!(self.peek(), Some('+') | Some('-')) {
                    self.bump();
                }
                if self.peek().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    is_float = true;
                    while let Some(ch) = self.peek() {
                        if ch.is_ascii_digit() || ch == '_' {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                } else {
                    // Not an exponent; rewind and let the suffix logic see `e`.
                    self.pos = save;
                }
            }
            let _ = digits_start;
        } else {
            while let Some(ch) = self.peek() {
                if ch.is_ascii_hexdigit() || ch == '_' {
                    self.bump();
                } else {
                    break;
                }
            }
        }

        let raw_end = self.pos;
        let suffix = if self.peek().map(is_ident_start).unwrap_or(false) {
            let suffix_start = self.pos;
            while let Some(ch) = self.peek() {
                if is_ident_continue(ch) {
                    self.bump();
                } else {
                    break;
                }
            }
            Some(self.slice_chars(suffix_start, self.pos))
        } else {
            None
        };

        let digits = self.slice_chars(start, raw_end).replace('_', "");
        let digits = if radix == 10 {
            digits
        } else {
            digits[2..].to_string()
        };

        if is_float {
            match digits.parse::<f64>() {
                Ok(value) => self.push(
                    TokenKind::Float {
                        value,
                        suffix: suffix.clone(),
                    },
                    start,
                ),
                Err(_) => self.errors.push(LexError::new(
                    format!("invalid floating-point literal `{digits}`"),
                    self.span_from(start),
                )),
            }
            return;
        }

        match u128::from_str_radix(&digits, radix) {
            Ok(value) => self.push(TokenKind::Int { value, suffix }, start),
            Err(_) => self.errors.push(LexError::new(
                format!("invalid integer literal `{digits}`"),
                self.span_from(start),
            )),
        }
    }

    fn string_literal(&mut self) {
        let start = self.pos;
        self.bump(); // opening quote
        let mut value = String::new();
        loop {
            match self.peek() {
                None => {
                    self.errors.push(LexError::new(
                        "unterminated string literal",
                        self.span_from(start),
                    ));
                    break;
                }
                Some('"') => {
                    self.bump();
                    break;
                }
                Some('\\') => {
                    self.bump();
                    match self.escape(start) {
                        Some(ch) => value.push(ch),
                        None => {}
                    }
                }
                Some('\n') => {
                    self.errors.push(LexError::new(
                        "newline in string literal (use \\n)",
                        self.span_from(start),
                    ));
                    self.bump();
                    value.push('\n');
                }
                Some(ch) => {
                    self.bump();
                    value.push(ch);
                }
            }
        }
        self.push(TokenKind::Str(value), start);
    }

    fn char_literal_or_lifetime(&mut self) {
        let start = self.pos;
        // A lifetime is `'` followed by an identifier and not a closing quote.
        if self.peek_at(1).map(is_ident_start).unwrap_or(false) && self.peek_at(2) != Some('\'') {
            self.bump();
            let name_start = self.pos;
            while let Some(ch) = self.peek() {
                if is_ident_continue(ch) {
                    self.bump();
                } else {
                    break;
                }
            }
            self.push(
                TokenKind::Lifetime(self.slice_chars(name_start, self.pos)),
                start,
            );
            return;
        }

        self.bump(); // opening quote
        let value = match self.peek() {
            None | Some('\'') => {
                self.errors.push(LexError::new(
                    "empty character literal",
                    self.span_from(start),
                ));
                self.bump();
                '\0'
            }
            Some('\\') => {
                self.bump();
                self.escape(start).unwrap_or('\0')
            }
            Some(ch) => {
                self.bump();
                ch
            }
        };
        if self.peek() == Some('\'') {
            self.bump();
        } else {
            self.errors.push(LexError::new(
                "unterminated character literal",
                self.span_from(start),
            ));
            while let Some(ch) = self.peek() {
                if ch == '\'' || ch == '\n' {
                    break;
                }
                self.bump();
            }
            if self.peek() == Some('\'') {
                self.bump();
            }
        }
        self.push(TokenKind::Char(value), start);
    }

    fn escape(&mut self, literal_start: usize) -> Option<char> {
        let ch = self.bump()?;
        Some(match ch {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '0' => '\0',
            '\\' => '\\',
            '\'' => '\'',
            '"' => '"',
            'u' => {
                if self.peek() != Some('{') {
                    self.errors.push(LexError::new(
                        "expected `{` after \\u",
                        self.span_from(literal_start),
                    ));
                    return None;
                }
                self.bump();
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if c == '}' {
                        break;
                    }
                    if !c.is_ascii_hexdigit() {
                        break;
                    }
                    self.bump();
                }
                let digits = self.slice_chars(start, self.pos);
                if self.peek() != Some('}') {
                    self.errors.push(LexError::new(
                        "unterminated unicode escape",
                        self.span_from(literal_start),
                    ));
                    return None;
                }
                self.bump();
                match u32::from_str_radix(&digits, 16)
                    .ok()
                    .and_then(char::from_u32)
                {
                    Some(value) => value,
                    None => {
                        self.errors.push(LexError::new(
                            "invalid unicode scalar value",
                            self.span_from(literal_start),
                        ));
                        return None;
                    }
                }
            }
            other => {
                self.errors.push(LexError::new(
                    format!("unknown escape sequence `\\{other}`"),
                    self.span_from(literal_start),
                ));
                other
            }
        })
    }

    fn punctuation(&mut self) -> Option<TokenKind> {
        use TokenKind::*;
        let c = self.peek()?;
        let c1 = self.peek_at(1);
        let c2 = self.peek_at(2);
        let (kind, width) = match c {
            '{' => (LBrace, 1),
            '}' => (RBrace, 1),
            '(' => (LParen, 1),
            ')' => (RParen, 1),
            '[' => (LBracket, 1),
            ']' => (RBracket, 1),
            ';' => (Semicolon, 1),
            ',' => (Comma, 1),
            '~' => (Tilde, 1),
            '?' => (Question, 1),
            ':' if c1 == Some(':') => (ColonColon, 2),
            ':' => (Colon, 1),
            '.' if c1 == Some('.') && c2 == Some('=') => (DotDotEq, 3),
            '.' if c1 == Some('.') => (DotDot, 2),
            '.' => (Dot, 1),
            '-' if c1 == Some('>') => (Arrow, 2),
            '-' if c1 == Some('=') => (MinusEq, 2),
            '-' => (Minus, 1),
            '=' if c1 == Some('=') => (EqEq, 2),
            '=' if c1 == Some('>') => (FatArrow, 2),
            '=' => (Eq, 1),
            '!' if c1 == Some('=') => (Ne, 2),
            '!' => (Bang, 1),
            '<' if c1 == Some('<') && c2 == Some('=') => (ShlEq, 3),
            '<' if c1 == Some('<') => (Shl, 2),
            '<' if c1 == Some('=') => (Le, 2),
            '<' => (Lt, 1),
            '>' if c1 == Some('>') && c2 == Some('=') => (ShrEq, 3),
            '>' if c1 == Some('>') => (Shr, 2),
            '>' if c1 == Some('=') => (Ge, 2),
            '>' => (Gt, 1),
            '+' if c1 == Some('=') => (PlusEq, 2),
            '+' => (Plus, 1),
            '*' if c1 == Some('=') => (StarEq, 2),
            '*' => (Star, 1),
            '/' if c1 == Some('=') => (SlashEq, 2),
            '/' => (Slash, 1),
            '%' if c1 == Some('=') => (PercentEq, 2),
            '%' => (Percent, 1),
            '&' if c1 == Some('&') => (AmpAmp, 2),
            '&' if c1 == Some('=') => (AmpEq, 2),
            '&' => (Amp, 1),
            '|' if c1 == Some('|') => (PipePipe, 2),
            '|' if c1 == Some('=') => (PipeEq, 2),
            '|' => (Pipe, 1),
            '^' if c1 == Some('=') => (CaretEq, 2),
            '^' => (Caret, 1),
            '@' => (At, 1),
            '#' => (Hash, 1),
            _ => return None,
        };
        for _ in 0..width {
            self.bump();
        }
        Some(kind)
    }
}

thread_local! {
    static LEX_COUNTER: () = const { () };
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn keyword(text: &str) -> Option<TokenKind> {
    use TokenKind::*;
    Some(match text {
        "module" => Module,
        "import" => Import,
        "as" => As,
        "export" => Export,
        "pub" => Pub,
        "let" => Let,
        "mut" => Mut,
        "const" => Const,
        "struct" => Struct,
        "enum" => Enum,
        "trait" => Trait,
        "impl" => Impl,
        "fn" => Fn,
        "if" => If,
        "else" => Else,
        "while" => While,
        "for" => For,
        "in" => In,
        "loop" => Loop,
        "match" => Match,
        "return" => Return,
        "break" => Break,
        "continue" => Continue,
        "true" => True,
        "false" => False,
        "async" => Async,
        "await" => Await,
        "effect" => Effect,
        "contract" => Contract,
        "requires" => Requires,
        "ensures" => Ensures,
        "old" => Old,
        "result" => Result,
        "invariant" => Invariant,
        "unsafe" => Unsafe,
        "extern" => Extern,
        "type" => Type,
        "where" => Where,
        "dyn" => Dyn,
        "self" => SelfValue,
        "Self" => SelfType,
        "pure" => Pure,
        "move" => Move,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(source: &str) -> Vec<TokenKind> {
        lex(source).tokens.into_iter().map(|t| t.kind).collect()
    }

    #[test]
    fn empty_file_has_eof() {
        assert_eq!(kinds(""), vec![TokenKind::Eof]);
    }

    #[test]
    fn module_and_import() {
        assert_eq!(
            kinds("module math; import std.io;"),
            vec![
                TokenKind::Module,
                TokenKind::Ident("math".into()),
                TokenKind::Semicolon,
                TokenKind::Import,
                TokenKind::Ident("std".into()),
                TokenKind::Dot,
                TokenKind::Ident("io".into()),
                TokenKind::Semicolon,
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn integer_forms() {
        assert_eq!(
            kinds("0 100 1_000 0xff 0b1010 0o77 42u64"),
            vec![
                TokenKind::Int {
                    value: 0,
                    suffix: None
                },
                TokenKind::Int {
                    value: 100,
                    suffix: None
                },
                TokenKind::Int {
                    value: 1000,
                    suffix: None
                },
                TokenKind::Int {
                    value: 255,
                    suffix: None
                },
                TokenKind::Int {
                    value: 10,
                    suffix: None
                },
                TokenKind::Int {
                    value: 63,
                    suffix: None
                },
                TokenKind::Int {
                    value: 42,
                    suffix: Some("u64".into())
                },
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn floats() {
        assert_eq!(
            kinds("3.14 1e9 2.5e-3 1.0f64"),
            vec![
                TokenKind::Float {
                    value: 3.14,
                    suffix: None
                },
                TokenKind::Float {
                    value: 1e9,
                    suffix: None
                },
                TokenKind::Float {
                    value: 0.0025,
                    suffix: None
                },
                TokenKind::Float {
                    value: 1.0,
                    suffix: Some("f64".into())
                },
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn range_is_not_float() {
        assert_eq!(
            kinds("0..10"),
            vec![
                TokenKind::Int {
                    value: 0,
                    suffix: None
                },
                TokenKind::DotDot,
                TokenKind::Int {
                    value: 10,
                    suffix: None
                },
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn string_escapes() {
        assert_eq!(
            kinds(r#""a\nb\t\u{1F600}""#),
            vec![TokenKind::Str("a\nb\t😀".into()), TokenKind::Eof]
        );
    }

    #[test]
    fn char_and_lifetime() {
        assert_eq!(
            kinds("'a' '\\n' 'x"),
            vec![
                TokenKind::Char('a'),
                TokenKind::Char('\n'),
                TokenKind::Lifetime("x".into()),
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn comments_are_skipped_and_docs_kept() {
        assert_eq!(
            kinds("// hi\n/* block /* nested */ */ /// doc\nlet x = 1;"),
            vec![
                TokenKind::DocComment(" doc".into()),
                TokenKind::Let,
                TokenKind::Ident("x".into()),
                TokenKind::Eq,
                TokenKind::Int {
                    value: 1,
                    suffix: None
                },
                TokenKind::Semicolon,
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn operators() {
        assert_eq!(
            kinds("+= -= *= /= %= &= |= ^= << >> <<= >>= -> => :: .. ..="),
            vec![
                TokenKind::PlusEq,
                TokenKind::MinusEq,
                TokenKind::StarEq,
                TokenKind::SlashEq,
                TokenKind::PercentEq,
                TokenKind::AmpEq,
                TokenKind::PipeEq,
                TokenKind::CaretEq,
                TokenKind::Shl,
                TokenKind::Shr,
                TokenKind::ShlEq,
                TokenKind::ShrEq,
                TokenKind::Arrow,
                TokenKind::FatArrow,
                TokenKind::ColonColon,
                TokenKind::DotDot,
                TokenKind::DotDotEq,
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn spans_are_byte_accurate() {
        let output = lex("let x = 1;");
        assert_eq!(output.tokens[0].span, Span::new(0, 3));
        assert_eq!(output.tokens[1].span, Span::new(4, 5));
    }

    #[test]
    fn malformed_input_reports_errors_without_panic() {
        let output = lex("\"unterminated");
        assert!(!output.errors.is_empty());
        assert_eq!(output.tokens.last().map(|t| &t.kind), Some(&TokenKind::Eof));
    }

    #[test]
    fn unknown_character_is_reported() {
        let output = lex("let x = `;");
        assert!(output
            .errors
            .iter()
            .any(|e| e.message.contains("unexpected character")));
    }
}
