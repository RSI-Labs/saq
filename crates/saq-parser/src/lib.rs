//! Recursive-descent parser for Saq v0.1.
//!
//! The grammar is intentionally conventional: declarations are semicolon
//! terminated, blocks use braces, and the expression grammar follows the
//! precedence table in the specification. The parser is total: malformed input
//! produces diagnostics, never a panic.

use saq_ast::*;
use saq_common::{Diagnostic, Span};
use saq_lexer::{lex, LexError, Token, TokenKind};
use std::path::PathBuf;

pub use saq_common::Span as ParseSpan;

/// A parser diagnostic. Codes are stable and start with `P`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message} at {span}")]
pub struct ParseError {
    pub code: String,
    pub message: String,
    pub span: Span,
}

impl ParseError {
    pub fn new(code: impl Into<String>, message: impl Into<String>, span: Span) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            span,
        }
    }

    fn to_diagnostic(&self, path: Option<&PathBuf>) -> Diagnostic {
        let mut diagnostic = Diagnostic::error(&self.code, &self.message).at(self.span);
        if let Some(path) = path {
            diagnostic = diagnostic.in_file(path.clone());
        }
        diagnostic
    }
}

#[derive(Clone, Debug, Default)]
pub struct ParseOutput {
    pub module: Option<Module>,
    pub errors: Vec<Diagnostic>,
}

impl ParseOutput {
    pub fn ok(&self) -> bool {
        self.errors.is_empty() && self.module.is_some()
    }
}

/// Parse a source string without a file path.
pub fn parse(source: &str) -> ParseOutput {
    parse_with_path(None, source)
}

/// Parse a source file, attaching diagnostics to `path`.
pub fn parse_file(path: impl Into<PathBuf>, source: &str) -> ParseOutput {
    let path = path.into();
    parse_with_path(Some(path), source)
}

fn parse_with_path(path: Option<PathBuf>, source: &str) -> ParseOutput {
    let lexed = lex(source);
    let mut errors = Vec::new();
    for LexError { message, span } in &lexed.errors {
        let mut diag = Diagnostic::error("P000", message).at(*span);
        if let Some(path) = &path {
            diag = diag.in_file(path.clone());
        }
        errors.push(diag);
    }

    let mut parser = Parser::new(lexed.tokens, path.clone());
    let module = parser.parse_module();
    errors.extend(
        parser
            .errors
            .iter()
            .map(|error| error.to_diagnostic(path.as_ref())),
    );

    ParseOutput { module, errors }
}

type PResult<T> = Result<T, ParseError>;

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    path: Option<PathBuf>,
    errors: Vec<ParseError>,
    no_struct_init: u32,
}

impl Parser {
    pub fn new(tokens: Vec<Token>, path: Option<PathBuf>) -> Self {
        Self {
            tokens,
            pos: 0,
            path,
            errors: Vec::new(),
            no_struct_init: 0,
        }
    }

    fn parse_module(&mut self) -> Option<Module> {
        let start = self.pos;
        self.skip_docs();
        if !self.at(&TokenKind::Module) {
            self.errors.push(ParseError::new(
                "P001",
                "expected a `module` declaration at the start of the file",
                self.peek().span,
            ));
            return None;
        }
        self.bump();
        let name = match self.parse_path() {
            Ok(name) => name,
            Err(error) => {
                self.errors.push(error);
                return None;
            }
        };
        if let Err(error) = self.expect(&TokenKind::Semicolon, "`;` after module name") {
            self.errors.push(error);
            return None;
        }

        let mut items = Vec::new();
        let mut effect_policy = None;
        loop {
            self.skip_docs();
            while self.eat(&TokenKind::Semicolon) {}
            if self.at(&TokenKind::Eof) {
                break;
            }
            let is_effect_policy =
                matches!(&self.peek().kind, TokenKind::Ident(name) if name == "effect_policy");
            if is_effect_policy {
                match self.parse_effect_policy() {
                    Ok(policy) => effect_policy = Some(policy),
                    Err(error) => {
                        self.errors.push(error);
                        self.recover_item();
                    }
                }
                continue;
            }
            match self.parse_item() {
                Ok(item) => items.push(item),
                Err(error) => {
                    self.errors.push(error);
                    let before = self.pos;
                    self.recover_item();
                    if self.pos == before {
                        self.bump();
                    }
                }
            }
        }
        let end = self.peek().span.end.max(name.span.end);
        Some(Module {
            name,
            items,
            span: Span::new(
                self.tokens.get(start).map(|t| t.span.start).unwrap_or(0),
                end,
            ),
            effect_policy,
            path: self.path.clone(),
        })
    }

    fn recover_item(&mut self) {
        let mut depth = 0usize;
        while !self.at(&TokenKind::Eof) {
            match &self.peek().kind {
                TokenKind::LBrace => {
                    depth += 1;
                    self.bump();
                }
                TokenKind::RBrace => {
                    if depth == 0 {
                        self.bump();
                        return;
                    }
                    depth -= 1;
                    self.bump();
                    if depth == 0 {
                        // A recovered item block ended; a trailing semicolon is
                        // harmless and will be skipped by the module loop.
                        return;
                    }
                }
                TokenKind::Semicolon if depth == 0 => {
                    self.bump();
                    return;
                }
                TokenKind::Module if depth == 0 => {
                    self.bump();
                    return;
                }
                TokenKind::Import
                | TokenKind::Export
                | TokenKind::Pub
                | TokenKind::Struct
                | TokenKind::Enum
                | TokenKind::Trait
                | TokenKind::Impl
                | TokenKind::Fn
                | TokenKind::Const
                | TokenKind::Type
                | TokenKind::Extern
                    if depth == 0 =>
                {
                    return;
                }
                _ => {
                    self.bump();
                }
            }
        }
    }

    // ---------------------------------------------------------------------
    // token helpers

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("lexer always emits EOF"))
    }

    fn peek_at(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().expect("lexer always emits EOF"))
    }

    fn bump(&mut self) -> Token {
        let token = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        token
    }

    fn at(&self, kind: &TokenKind) -> bool {
        std::mem::discriminant(&self.peek().kind) == std::mem::discriminant(kind)
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: &TokenKind, what: &str) -> PResult<Token> {
        if self.at(kind) {
            Ok(self.bump())
        } else {
            Err(ParseError::new(
                "P002",
                format!("expected {what}, found {}", self.peek().kind.describe()),
                self.peek().span,
            ))
        }
    }

    fn at_gt(&self) -> bool {
        self.at(&TokenKind::Gt) || self.at(&TokenKind::Shr)
    }

    fn eat_gt(&mut self) -> bool {
        if self.at(&TokenKind::Gt) {
            self.bump();
            true
        } else if self.at(&TokenKind::Shr) {
            let token = self.peek().clone();
            self.tokens[self.pos] = Token::new(
                TokenKind::Gt,
                Span::new(token.span.start + 1, token.span.end),
            );
            true
        } else {
            false
        }
    }

    fn expect_gt(&mut self, what: &str) -> PResult<Token> {
        if self.eat_gt() {
            Ok(self.peek().clone())
        } else {
            Err(ParseError::new(
                "P002",
                format!("expected {what}, found {}", self.peek().kind.describe()),
                self.peek().span,
            ))
        }
    }

    fn error<T>(&self, code: &str, message: impl Into<String>) -> PResult<T> {
        Err(ParseError::new(code, message, self.peek().span))
    }

    fn at_ident(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Ident(_))
    }

    fn ident_text(&self) -> Option<&str> {
        match &self.peek().kind {
            TokenKind::Ident(value) => Some(value),
            _ => None,
        }
    }

    fn parse_ident(&mut self, what: &str) -> PResult<(String, Span)> {
        match self.peek().kind.clone() {
            TokenKind::Ident(value) => {
                let token = self.bump();
                Ok((value, token.span))
            }
            TokenKind::SelfValue => {
                let token = self.bump();
                Ok(("self".to_string(), token.span))
            }
            TokenKind::Result => {
                let token = self.bump();
                Ok(("result".to_string(), token.span))
            }
            _ => Err(ParseError::new(
                "P003",
                format!("expected {what}, found {}", self.peek().kind.describe()),
                self.peek().span,
            )),
        }
    }

    fn span_since(&self, start: usize) -> Span {
        let start_span = self
            .tokens
            .get(start)
            .map(|t| t.span)
            .unwrap_or_else(|| self.peek().span);
        let end_span = if self.pos > start {
            self.tokens
                .get(self.pos - 1)
                .map(|t| t.span)
                .unwrap_or(start_span)
        } else {
            start_span
        };
        start_span.merge(end_span)
    }

    fn skip_docs(&mut self) {
        while matches!(self.peek().kind, TokenKind::DocComment(_)) {
            self.bump();
        }
    }

    // ---------------------------------------------------------------------
    // items

    fn parse_effect_policy(&mut self) -> PResult<EffectPolicy> {
        let start = self.pos;
        self.bump(); // effect_policy
        self.expect(&TokenKind::LBrace, "`{` after effect_policy")?;
        let mut policy = EffectPolicy::default();
        while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
            let (kind, _) = self.parse_ident("`allow` or `deny`")?;
            let target = match kind.as_str() {
                "allow" => &mut policy.allow,
                "deny" => &mut policy.deny,
                other => {
                    return self.error(
                        "P026",
                        format!("expected `allow` or `deny`, found `{other}`"),
                    )
                }
            };
            self.expect(&TokenKind::LBracket, "`[` after effect policy keyword")?;
            while !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::Eof) {
                target.push(self.bump().kind.spelling());
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RBracket, "`]` after effect list")?;
            if !self.eat(&TokenKind::Semicolon) && !self.at(&TokenKind::RBrace) {
                return self.error("P027", "expected `;` after effect policy entry");
            }
        }
        self.expect(&TokenKind::RBrace, "`}` after effect_policy")?;
        policy.span = self.span_since(start);
        Ok(policy)
    }

    fn parse_item(&mut self) -> PResult<Item> {
        let attrs = self.parse_attributes()?;
        let vis = self.parse_visibility();
        let start = self.pos;

        if self.at(&TokenKind::Async) {
            self.bump();
            let is_async = true;
            let is_unsafe = self.eat(&TokenKind::Unsafe);
            self.expect(&TokenKind::Fn, "`fn` after `async`")?;
            return self
                .parse_fn(vis, is_async, is_unsafe, None, attrs, start)
                .map(Item::Fn);
        }
        if self.at(&TokenKind::Unsafe) {
            self.bump();
            if self.at(&TokenKind::Fn) {
                self.bump();
                return self
                    .parse_fn(vis, false, true, None, attrs, start)
                    .map(Item::Fn);
            }
            return self.error(
                "P004",
                "`unsafe` is only allowed before a function or block",
            );
        }
        if self.at(&TokenKind::Extern) {
            return self.parse_extern_block(start);
        }

        match self.peek().kind.clone() {
            TokenKind::Fn => {
                self.bump();
                self.parse_fn(vis, false, false, None, attrs, start)
                    .map(Item::Fn)
            }
            TokenKind::Struct => {
                self.bump();
                self.parse_struct(vis, attrs, start).map(Item::Struct)
            }
            TokenKind::Enum => {
                self.bump();
                self.parse_enum(vis, attrs, start).map(Item::Enum)
            }
            TokenKind::Trait => {
                self.bump();
                self.parse_trait(vis, attrs, start).map(Item::Trait)
            }
            TokenKind::Impl => {
                self.bump();
                self.parse_impl(attrs, start).map(Item::Impl)
            }
            TokenKind::Const => {
                self.bump();
                self.parse_const(vis, attrs, start).map(Item::Const)
            }
            TokenKind::Type => {
                self.bump();
                self.parse_type_alias(vis, attrs, start).map(Item::TypeAlias)
            }
            TokenKind::Import => {
                self.bump();
                self.parse_import(start).map(Item::Import)
            }
            _ => self.error(
                "P005",
                format!(
                    "expected an item (fn, struct, enum, trait, impl, const, type, import), found {}",
                    self.peek().kind.describe()
                ),
            ),
        }
    }

    fn parse_visibility(&mut self) -> Visibility {
        if self.eat(&TokenKind::Export) || self.eat(&TokenKind::Pub) {
            Visibility::Public
        } else {
            Visibility::Private
        }
    }

    fn parse_attributes(&mut self) -> PResult<Vec<Attribute>> {
        let mut attrs = Vec::new();
        while self.at(&TokenKind::At) {
            let start = self.pos;
            self.bump();
            let (name, _) = self.parse_ident("attribute name")?;
            let mut args = Vec::new();
            if self.eat(&TokenKind::LParen) {
                while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                    match self.peek().kind.clone() {
                        TokenKind::Str(value) => {
                            self.bump();
                            args.push(value);
                        }
                        TokenKind::Ident(value) => {
                            self.bump();
                            args.push(value);
                        }
                        TokenKind::Int { value, suffix } => {
                            self.bump();
                            args.push(format!("{value}{}", suffix.unwrap_or_default()));
                        }
                        TokenKind::True => {
                            self.bump();
                            args.push("true".into());
                        }
                        TokenKind::False => {
                            self.bump();
                            args.push("false".into());
                        }
                        _ => {
                            args.push(self.bump().kind.spelling());
                        }
                    }
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RParen, "`)` after attribute arguments")?;
            }
            attrs.push(Attribute {
                name,
                args,
                span: self.span_since(start),
            });
            self.skip_docs();
        }
        Ok(attrs)
    }

    fn parse_import(&mut self, start: usize) -> PResult<ImportDecl> {
        let path = self.parse_path()?;
        let alias = if self.eat(&TokenKind::As) {
            Some(self.parse_ident("import alias")?.0)
        } else {
            None
        };
        self.expect(&TokenKind::Semicolon, "`;` after import")?;
        Ok(ImportDecl {
            path,
            alias,
            span: self.span_since(start),
        })
    }

    fn parse_const(
        &mut self,
        vis: Visibility,
        attrs: Vec<Attribute>,
        start: usize,
    ) -> PResult<ConstDecl> {
        let (name, _) = self.parse_ident("constant name")?;
        self.expect(&TokenKind::Colon, "`:` and a type for a constant")?;
        let ty = self.parse_type()?;
        self.expect(&TokenKind::Eq, "`=` in constant declaration")?;
        let value = self.parse_expr()?;
        self.expect(&TokenKind::Semicolon, "`;` after constant")?;
        Ok(ConstDecl {
            name,
            vis,
            ty,
            value,
            attrs,
            span: self.span_since(start),
        })
    }

    fn parse_struct(
        &mut self,
        vis: Visibility,
        attrs: Vec<Attribute>,
        start: usize,
    ) -> PResult<StructDecl> {
        let (name, _) = self.parse_ident("struct name")?;
        let generics = self.parse_generic_params()?;
        self.expect(&TokenKind::LBrace, "`{` after struct name")?;
        let mut fields = Vec::new();
        while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
            self.skip_docs();
            while self.eat(&TokenKind::Semicolon) || self.eat(&TokenKind::Comma) {}
            if self.at(&TokenKind::RBrace) {
                break;
            }
            let field_start = self.pos;
            let field_vis = self.parse_visibility();
            let (field_name, _) = self.parse_ident("field name")?;
            self.expect(&TokenKind::Colon, "`:` after struct field name")?;
            let ty = self.parse_type()?;
            if !self.eat(&TokenKind::Semicolon)
                && !self.eat(&TokenKind::Comma)
                && !self.at(&TokenKind::RBrace)
            {
                return self.error("P006", "expected `;` after struct field");
            }
            fields.push(Field {
                name: field_name,
                ty,
                vis: field_vis,
                span: self.span_since(field_start),
            });
        }
        self.expect(&TokenKind::RBrace, "`}` after struct fields")?;

        let mut invariants = Vec::new();
        if self.eat(&TokenKind::Invariant) {
            self.expect(&TokenKind::LBrace, "`{` after invariant")?;
            while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
                if self.eat(&TokenKind::Semicolon) {
                    continue;
                }
                let inv_start = self.pos;
                let expr = self.parse_contract_expr()?;
                invariants.push(Invariant {
                    expr,
                    span: self.span_since(inv_start),
                });
                if !self.eat(&TokenKind::Semicolon) {
                    if !self.at(&TokenKind::RBrace) {
                        return self.error("P007", "expected `;` after invariant expression");
                    }
                }
            }
            self.expect(&TokenKind::RBrace, "`}` after invariants")?;
        }

        Ok(StructDecl {
            name,
            vis,
            generics,
            fields,
            invariants,
            attrs,
            span: self.span_since(start),
        })
    }

    fn parse_enum(
        &mut self,
        vis: Visibility,
        attrs: Vec<Attribute>,
        start: usize,
    ) -> PResult<EnumDecl> {
        let (name, _) = self.parse_ident("enum name")?;
        let generics = self.parse_generic_params()?;
        self.expect(&TokenKind::LBrace, "`{` after enum name")?;
        let mut variants = Vec::new();
        while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
            self.skip_docs();
            while self.eat(&TokenKind::Comma) || self.eat(&TokenKind::Semicolon) {}
            if self.at(&TokenKind::RBrace) {
                break;
            }
            let variant_start = self.pos;
            let (variant_name, _) = self.parse_ident("variant name")?;
            let payload = if self.eat(&TokenKind::LParen) {
                let mut types = Vec::new();
                while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                    types.push(self.parse_type()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RParen, "`)` after variant payload")?;
                VariantPayload::Tuple(types)
            } else if self.eat(&TokenKind::LBrace) {
                let mut fields = Vec::new();
                while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
                    let field_start = self.pos;
                    let field_vis = self.parse_visibility();
                    let (field_name, _) = self.parse_ident("variant field name")?;
                    self.expect(&TokenKind::Colon, "`:` after variant field name")?;
                    let ty = self.parse_type()?;
                    if !self.eat(&TokenKind::Semicolon)
                        && !self.eat(&TokenKind::Comma)
                        && !self.at(&TokenKind::RBrace)
                    {
                        return self.error("P008", "expected `;` after variant field");
                    }
                    fields.push(Field {
                        name: field_name,
                        ty,
                        vis: field_vis,
                        span: self.span_since(field_start),
                    });
                }
                self.expect(&TokenKind::RBrace, "`}` after variant fields")?;
                VariantPayload::Struct(fields)
            } else {
                VariantPayload::Unit
            };
            variants.push(Variant {
                name: variant_name,
                payload,
                span: self.span_since(variant_start),
            });
            if !self.eat(&TokenKind::Comma) {
                self.eat(&TokenKind::Semicolon);
            }
        }
        self.expect(&TokenKind::RBrace, "`}` after enum variants")?;
        Ok(EnumDecl {
            name,
            vis,
            generics,
            variants,
            attrs,
            span: self.span_since(start),
        })
    }

    fn parse_trait(
        &mut self,
        vis: Visibility,
        attrs: Vec<Attribute>,
        start: usize,
    ) -> PResult<TraitDecl> {
        let (name, _) = self.parse_ident("trait name")?;
        let generics = self.parse_generic_params()?;
        let mut supertraits = Vec::new();
        if self.eat(&TokenKind::Colon) {
            loop {
                supertraits.push(self.parse_trait_path()?);
                if !self.eat(&TokenKind::Plus) {
                    break;
                }
            }
        }
        self.expect(&TokenKind::LBrace, "`{` after trait name")?;
        let mut associated_types = Vec::new();
        let mut methods = Vec::new();
        while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
            self.skip_docs();
            let method_attrs = self.parse_attributes()?;
            let _method_vis = self.parse_visibility();
            let method_start = self.pos;
            if self.eat(&TokenKind::Type) {
                associated_types.push(self.parse_associated_type(method_start, true)?);
                continue;
            }
            let is_async = self.eat(&TokenKind::Async);
            let is_unsafe = self.eat(&TokenKind::Unsafe);
            if !self.eat(&TokenKind::Fn) {
                return self.error("P009", "expected a function signature in trait");
            }
            methods.push(self.parse_fn(
                Visibility::Public,
                is_async,
                is_unsafe,
                None,
                method_attrs,
                method_start,
            )?);
        }
        self.expect(&TokenKind::RBrace, "`}` after trait methods")?;
        Ok(TraitDecl {
            name,
            vis,
            generics,
            supertraits,
            associated_types,
            methods,
            attrs,
            span: self.span_since(start),
        })
    }

    fn parse_impl(&mut self, attrs: Vec<Attribute>, start: usize) -> PResult<ImplDecl> {
        let generics = self.parse_generic_params()?;
        let first_ty = self.parse_type()?;
        let (trait_path, self_ty) = if self.eat(&TokenKind::For) {
            let path = match &first_ty.kind {
                TypeKind::Named {
                    path: trait_path,
                    lifetimes,
                    args,
                } => {
                    let mut path = trait_path.clone();
                    path.lifetimes = lifetimes.clone();
                    path.args = args.clone();
                    path
                }
                _ => {
                    return self.error("P010", "expected a trait path before `for` in impl");
                }
            };
            let self_ty = self.parse_type()?;
            (Some(path), self_ty)
        } else {
            (None, first_ty)
        };

        self.expect(&TokenKind::LBrace, "`{` after impl header")?;
        let mut associated_types = Vec::new();
        let mut methods = Vec::new();
        while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
            self.skip_docs();
            let method_attrs = self.parse_attributes()?;
            let method_vis = self.parse_visibility();
            let method_start = self.pos;
            if self.eat(&TokenKind::Type) {
                associated_types.push(self.parse_associated_type(method_start, false)?);
                continue;
            }
            let is_async = self.eat(&TokenKind::Async);
            let is_unsafe = self.eat(&TokenKind::Unsafe);
            if !self.eat(&TokenKind::Fn) {
                return self.error("P011", "expected a function in impl block");
            }
            methods.push(self.parse_fn(
                method_vis,
                is_async,
                is_unsafe,
                None,
                method_attrs,
                method_start,
            )?);
        }
        self.expect(&TokenKind::RBrace, "`}` after impl methods")?;
        Ok(ImplDecl {
            trait_path,
            self_ty,
            generics,
            associated_types,
            methods,
            attrs,
            span: self.span_since(start),
        })
    }

    fn parse_associated_type(
        &mut self,
        start: usize,
        allow_default: bool,
    ) -> PResult<AssociatedTypeDecl> {
        let (name, _) = self.parse_ident("associated type name")?;
        let generics = self.parse_generic_params()?;
        let mut bounds = Vec::new();
        if self.eat(&TokenKind::Colon) {
            loop {
                bounds.push(self.parse_path()?);
                if !self.eat(&TokenKind::Plus) {
                    break;
                }
            }
        }
        let value = if self.eat(&TokenKind::Eq) {
            Some(self.parse_type()?)
        } else if allow_default {
            None
        } else {
            return self.error("P020", "impl associated type needs `= Type`");
        };
        self.expect(&TokenKind::Semicolon, "`;` after associated type")?;
        Ok(AssociatedTypeDecl {
            name,
            generics,
            bounds,
            value,
            span: self.span_since(start),
        })
    }

    fn parse_type_alias(
        &mut self,
        vis: Visibility,
        attrs: Vec<Attribute>,
        start: usize,
    ) -> PResult<TypeAliasDecl> {
        let (name, _) = self.parse_ident("type alias name")?;
        let generics = self.parse_generic_params()?;
        self.expect(&TokenKind::Eq, "`=` in type alias")?;
        let ty = self.parse_type()?;
        self.expect(&TokenKind::Semicolon, "`;` after type alias")?;
        Ok(TypeAliasDecl {
            name,
            vis,
            generics,
            ty,
            attrs,
            span: self.span_since(start),
        })
    }

    fn parse_extern_block(&mut self, start: usize) -> PResult<Item> {
        self.expect(&TokenKind::Extern, "`extern`")?;
        let abi = match self.peek().kind.clone() {
            TokenKind::Str(value) => {
                self.bump();
                value
            }
            _ => "C".to_string(),
        };
        self.expect(&TokenKind::LBrace, "`{` after extern ABI")?;
        let mut functions = Vec::new();
        while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
            self.skip_docs();
            let attrs = self.parse_attributes()?;
            let vis = self.parse_visibility();
            let fn_start = self.pos;
            let is_async = self.eat(&TokenKind::Async);
            let is_unsafe = self.eat(&TokenKind::Unsafe);
            self.expect(&TokenKind::Fn, "`fn` in extern block")?;
            functions.push(self.parse_fn(
                vis,
                is_async,
                is_unsafe,
                Some(abi.clone()),
                attrs,
                fn_start,
            )?);
        }
        self.expect(&TokenKind::RBrace, "`}` after extern block")?;
        Ok(Item::Extern(ExternBlock {
            abi,
            functions,
            span: self.span_since(start),
        }))
    }

    fn parse_fn(
        &mut self,
        vis: Visibility,
        is_async: bool,
        is_unsafe: bool,
        abi: Option<String>,
        attrs: Vec<Attribute>,
        start: usize,
    ) -> PResult<FnDecl> {
        let (name, _) = self.parse_ident("function name")?;
        let mut generics = self.parse_generic_params()?;
        let params = self.parse_params()?;
        let mut where_clause = self.parse_where_clause()?;
        let ret = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        if where_clause.is_none() {
            where_clause = self.parse_where_clause()?;
        }
        if let Some(where_clause) = &where_clause {
            merge_where_bounds(&mut generics, where_clause);
        }

        let mut effects = self.parse_effects()?;
        if effects.is_none() && abi.is_some() {
            effects = Some(EffectSpec {
                explicit: true,
                pure: false,
                effects: vec![Path::single("ffi", self.peek().span)],
                span: self.peek().span,
            });
        }
        let effects = effects.unwrap_or_else(|| EffectSpec::inferred(self.peek().span));

        let contract = self.parse_contract()?;

        let body = if self.at(&TokenKind::LBrace) {
            Some(self.parse_block()?)
        } else {
            self.expect(&TokenKind::Semicolon, "`;` or function body")?;
            None
        };

        if abi.is_some() && body.is_none() && !is_async {
            // valid extern declaration
        }

        Ok(FnDecl {
            name,
            vis,
            is_async,
            is_unsafe,
            abi,
            generics,
            params,
            ret,
            effects,
            contract,
            body,
            attrs,
            value_constraints: where_clause
                .as_ref()
                .map(|clause| clause.value_constraints.clone())
                .unwrap_or_default(),
            span: self.span_since(start),
        })
    }

    fn parse_params(&mut self) -> PResult<Vec<Param>> {
        self.expect(&TokenKind::LParen, "`(` before parameters")?;
        let mut params = Vec::new();
        while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
            let param_start = self.pos;
            if self.at(&TokenKind::Amp) {
                self.bump();
                let mutable = self.eat(&TokenKind::Mut);
                self.expect(&TokenKind::SelfValue, "`self` after `&`")?;
                let self_ty = Type::new(
                    TypeKind::Named {
                        path: Path::single("Self", self.span_since(param_start)),
                        lifetimes: Vec::new(),
                        args: Vec::new(),
                    },
                    self.span_since(param_start),
                );
                let ty = Type::new(
                    TypeKind::Ref {
                        mutable,
                        lifetime: None,
                        inner: Box::new(self_ty),
                    },
                    self.span_since(param_start),
                );
                params.push(Param {
                    name: "self".into(),
                    ty,
                    is_self: true,
                    span: self.span_since(param_start),
                });
            } else if self.at(&TokenKind::SelfValue) {
                self.bump();
                let ty = if self.eat(&TokenKind::Colon) {
                    self.parse_type()?
                } else {
                    Type::new(
                        TypeKind::Named {
                            path: Path::single("Self", self.span_since(param_start)),
                            lifetimes: Vec::new(),
                            args: Vec::new(),
                        },
                        self.span_since(param_start),
                    )
                };
                params.push(Param {
                    name: "self".into(),
                    ty,
                    is_self: true,
                    span: self.span_since(param_start),
                });
            } else {
                let _ = self.eat(&TokenKind::Mut);
                let (name, _) = self.parse_ident("parameter name")?;
                self.expect(&TokenKind::Colon, "`:` after parameter name")?;
                let ty = self.parse_type()?;
                params.push(Param {
                    name,
                    ty,
                    is_self: false,
                    span: self.span_since(param_start),
                });
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "`)` after parameters")?;
        Ok(params)
    }

    fn parse_lifetime_name(&mut self, context: &str) -> PResult<String> {
        if let TokenKind::Lifetime(name) = self.peek().kind.clone() {
            self.bump();
            Ok(name)
        } else {
            self.error("P024", format!("expected {context}"))
        }
    }

    fn parse_generic_params(&mut self) -> PResult<Vec<GenericParam>> {
        let mut params = Vec::new();
        if !self.eat(&TokenKind::Lt) {
            return Ok(params);
        }
        while !self.at_gt() && !self.at(&TokenKind::Eof) {
            let start = self.pos;
            if let TokenKind::Lifetime(name) = self.peek().kind.clone() {
                self.bump();
                let mut lifetime_bounds = Vec::new();
                if self.eat(&TokenKind::Colon) {
                    loop {
                        lifetime_bounds.push(self.parse_lifetime_name("lifetime bound")?);
                        if !self.eat(&TokenKind::Plus) {
                            break;
                        }
                    }
                }
                params.push(GenericParam {
                    name,
                    kind: GenericParamKind::Lifetime,
                    bounds: Vec::new(),
                    higher_ranked_bounds: Vec::new(),
                    lifetime_bounds,
                    span: self.span_since(start),
                });
            } else if self.eat(&TokenKind::Const) {
                let (name, _) = self.parse_ident("const generic name")?;
                self.expect(&TokenKind::Colon, "`:` after const generic name")?;
                let ty = self.parse_type()?;
                params.push(GenericParam {
                    name,
                    kind: GenericParamKind::Const(ty),
                    bounds: Vec::new(),
                    higher_ranked_bounds: Vec::new(),
                    lifetime_bounds: Vec::new(),
                    span: self.span_since(start),
                });
            } else {
                let (name, _) = self.parse_ident("generic parameter name")?;
                if self.eat(&TokenKind::Lt) {
                    let mut arity = 0usize;
                    while !self.at_gt() && !self.at(&TokenKind::Eof) {
                        let (parameter, span) =
                            self.parse_ident("`_` in type-constructor parameter")?;
                        if parameter != "_" {
                            return Err(ParseError::new(
                                "P026",
                                "type-constructor parameters use `<_>`",
                                span,
                            ));
                        }
                        arity += 1;
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    self.expect_gt("`>` after type-constructor parameter")?;
                    params.push(GenericParam {
                        name,
                        kind: GenericParamKind::TypeConstructor(arity),
                        bounds: Vec::new(),
                        higher_ranked_bounds: Vec::new(),
                        lifetime_bounds: Vec::new(),
                        span: self.span_since(start),
                    });
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                    continue;
                }
                let mut bounds = Vec::new();
                let mut higher_ranked_bounds = Vec::new();
                let mut lifetime_bounds = Vec::new();
                if self.eat(&TokenKind::Colon) {
                    loop {
                        if self.at(&TokenKind::For) {
                            let bound_start = self.pos;
                            self.bump();
                            let binders = self.parse_for_binders()?;
                            let path = self.parse_trait_path()?;
                            higher_ranked_bounds.push(HigherRankedBound {
                                binders,
                                path,
                                span: self.span_since(bound_start),
                            });
                        } else if matches!(self.peek().kind, TokenKind::Lifetime(_)) {
                            lifetime_bounds.push(self.parse_lifetime_name("lifetime bound")?);
                        } else {
                            bounds.push(self.parse_trait_path()?);
                        }
                        if !self.eat(&TokenKind::Plus) {
                            break;
                        }
                    }
                }
                params.push(GenericParam {
                    name,
                    kind: GenericParamKind::Type,
                    bounds,
                    higher_ranked_bounds,
                    lifetime_bounds,
                    span: self.span_since(start),
                });
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_gt("`>` after generic parameters")?;
        Ok(params)
    }

    fn parse_where_clause(&mut self) -> PResult<Option<WhereClause>> {
        if !self.at(&TokenKind::Where) {
            return Ok(None);
        }
        let start = self.pos;
        self.bump();
        let mut bounds = Vec::new();
        let mut lifetime_bounds = Vec::new();
        let mut value_constraints = Vec::new();
        loop {
            if matches!(self.peek().kind, TokenKind::Lifetime(_))
                && matches!(self.peek_at(1).kind, TokenKind::Colon)
            {
                let name = self.parse_lifetime_name("where-clause lifetime parameter")?;
                self.bump(); // colon
                loop {
                    lifetime_bounds
                        .push((name.clone(), self.parse_lifetime_name("lifetime bound")?));
                    if !self.eat(&TokenKind::Plus) {
                        break;
                    }
                }
            } else if self.at_ident() && matches!(self.peek_at(1).kind, TokenKind::Colon) {
                let (name, _) = self.parse_ident("where-clause type parameter")?;
                self.bump(); // colon
                let mut names = Vec::new();
                loop {
                    names.push(self.parse_trait_path()?);
                    if !self.eat(&TokenKind::Plus) {
                        break;
                    }
                }
                bounds.push((name, names));
            } else {
                let expr = self.parse_expr_no_struct()?;
                value_constraints.push(expr);
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        Ok(Some(WhereClause {
            bounds,
            lifetime_bounds,
            value_constraints,
            span: self.span_since(start),
        }))
    }

    fn parse_effects(&mut self) -> PResult<Option<EffectSpec>> {
        if !self.at(&TokenKind::Effect) {
            return Ok(None);
        }
        let start = self.pos;
        self.bump();
        let mut effects = Vec::new();
        let mut pure = false;
        if self.eat(&TokenKind::Pure) {
            pure = true;
        } else if self.eat(&TokenKind::LBracket) {
            while !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::Eof) {
                effects.push(self.parse_effect_name()?);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RBracket, "`]` after effect list")?;
        } else {
            // Permit `effect io` for a single effect.
            effects.push(self.parse_path()?);
        }
        Ok(Some(EffectSpec {
            explicit: true,
            pure,
            effects,
            span: self.span_since(start),
        }))
    }

    fn parse_effect_name(&mut self) -> PResult<Path> {
        let start = self.pos;
        let name = match &self.peek().kind {
            TokenKind::Unsafe => {
                self.bump();
                "unsafe".to_string()
            }
            TokenKind::Pure => {
                self.bump();
                "pure".to_string()
            }
            _ => return self.parse_path(),
        };
        Ok(Path::new(vec![name], self.span_since(start)))
    }

    fn parse_contract(&mut self) -> PResult<Contract> {
        let mut contract = Contract::default();
        if self.eat(&TokenKind::Contract) {
            let start = self.pos;
            self.expect(&TokenKind::LBrace, "`{` after contract")?;
            while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
                if self.eat(&TokenKind::Semicolon) || self.eat(&TokenKind::Comma) {
                    continue;
                }
                if self.eat(&TokenKind::Requires) {
                    contract.requires.push(self.parse_contract_expr()?);
                } else if self.eat(&TokenKind::Ensures) {
                    contract.ensures.push(self.parse_contract_expr()?);
                } else {
                    return self.error("P012", "expected `requires` or `ensures` in contract");
                }
                if !self.eat(&TokenKind::Semicolon) && !self.at(&TokenKind::RBrace) {
                    // A comma is accepted as a separator for consistency with
                    // declarations elsewhere.
                    if !self.eat(&TokenKind::Comma) {
                        return self.error("P013", "expected `;` after contract clause");
                    }
                }
            }
            self.expect(&TokenKind::RBrace, "`}` after contract")?;
            contract.span = Some(self.span_since(start));
        } else {
            let start = self.pos;
            while self.at(&TokenKind::Requires) || self.at(&TokenKind::Ensures) {
                if self.eat(&TokenKind::Requires) {
                    contract.requires.push(self.parse_contract_expr()?);
                } else {
                    self.eat(&TokenKind::Ensures);
                    contract.ensures.push(self.parse_contract_expr()?);
                }
                self.expect(&TokenKind::Semicolon, "`;` after contract clause")?;
            }
            if contract.requires.is_empty() && contract.ensures.is_empty() {
                contract.span = None;
            } else {
                contract.span = Some(self.span_since(start));
            }
        }
        Ok(contract)
    }

    fn parse_contract_expr(&mut self) -> PResult<Expr> {
        let start = self.pos;
        let quantifier = match self.ident_text() {
            Some("forall") => Some(false),
            Some("exists") => Some(true),
            _ => None,
        };
        if let Some(exists) = quantifier {
            self.bump();
            let (variable, _) = self.parse_ident("quantifier variable")?;
            self.expect(&TokenKind::In, "`in` after quantifier variable")?;
            let lower = self.parse_unary()?;
            let inclusive = if self.eat(&TokenKind::DotDotEq) {
                true
            } else {
                self.expect(&TokenKind::DotDot, "`..` in quantifier range")?;
                false
            };
            let upper = self.parse_unary()?;
            self.expect(&TokenKind::Colon, "`:` before quantifier body")?;
            let body = self.parse_contract_expr()?;
            let upper = if inclusive {
                Expr::new(
                    ExprKind::Binary {
                        op: BinaryOp::Add,
                        lhs: Box::new(upper),
                        rhs: Box::new(Expr::new(
                            ExprKind::Int {
                                value: 1,
                                suffix: None,
                            },
                            self.previous_span(),
                        )),
                    },
                    self.previous_span(),
                )
            } else {
                upper
            };
            let kind = if exists {
                ExprKind::Exists {
                    variable,
                    start: Box::new(lower),
                    end: Box::new(upper),
                    body: Box::new(body),
                }
            } else {
                ExprKind::Forall {
                    variable,
                    start: Box::new(lower),
                    end: Box::new(upper),
                    body: Box::new(body),
                }
            };
            return Ok(Expr::new(kind, self.span_since(start)));
        }
        self.no_struct_init += 1;
        let result = self.parse_expr();
        self.no_struct_init -= 1;
        result
    }

    fn parse_block(&mut self) -> PResult<Block> {
        let start = self.pos;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut statements = Vec::new();
        let mut tail = None;
        loop {
            while self.eat(&TokenKind::Semicolon) {}
            if self.at(&TokenKind::RBrace) || self.at(&TokenKind::Eof) {
                break;
            }
            if self.at(&TokenKind::Let) {
                let stmt_start = self.pos;
                self.bump();
                let mutable = self.eat(&TokenKind::Mut);
                let (name, _) = self.parse_ident("variable name")?;
                let ty = if self.eat(&TokenKind::Colon) {
                    Some(self.parse_type()?)
                } else {
                    None
                };
                let init = if self.eat(&TokenKind::Eq) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                self.expect(&TokenKind::Semicolon, "`;` after let binding")?;
                statements.push(Stmt {
                    kind: StmtKind::Let {
                        name,
                        mutable,
                        ty,
                        init,
                    },
                    span: self.span_since(stmt_start),
                });
                continue;
            }
            if self.at(&TokenKind::Const) {
                let stmt_start = self.pos;
                self.bump();
                let (name, _) = self.parse_ident("constant name")?;
                let ty = if self.eat(&TokenKind::Colon) {
                    Some(self.parse_type()?)
                } else {
                    None
                };
                self.expect(&TokenKind::Eq, "`=` in local constant")?;
                let value = self.parse_expr()?;
                self.expect(&TokenKind::Semicolon, "`;` after local constant")?;
                statements.push(Stmt {
                    kind: StmtKind::Const { name, ty, value },
                    span: self.span_since(stmt_start),
                });
                continue;
            }
            if self.at(&TokenKind::Return) {
                let stmt_start = self.pos;
                self.bump();
                let value = if self.at(&TokenKind::Semicolon) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                self.expect(&TokenKind::Semicolon, "`;` after return")?;
                statements.push(Stmt {
                    kind: StmtKind::Return(value),
                    span: self.span_since(stmt_start),
                });
                continue;
            }
            if self.at(&TokenKind::Break) {
                let stmt_start = self.pos;
                self.bump();
                self.expect(&TokenKind::Semicolon, "`;` after break")?;
                statements.push(Stmt {
                    kind: StmtKind::Break,
                    span: self.span_since(stmt_start),
                });
                continue;
            }
            if self.at(&TokenKind::Continue) {
                let stmt_start = self.pos;
                self.bump();
                self.expect(&TokenKind::Semicolon, "`;` after continue")?;
                statements.push(Stmt {
                    kind: StmtKind::Continue,
                    span: self.span_since(stmt_start),
                });
                continue;
            }
            if self.at(&TokenKind::While) {
                let stmt_start = self.pos;
                self.bump();
                self.no_struct_init += 1;
                let condition = self.parse_expr();
                self.no_struct_init -= 1;
                let condition = condition?;
                let body = self.parse_block()?;
                self.eat(&TokenKind::Semicolon);
                statements.push(Stmt {
                    kind: StmtKind::While { condition, body },
                    span: self.span_since(stmt_start),
                });
                continue;
            }
            if self.at(&TokenKind::For) {
                let stmt_start = self.pos;
                self.bump();
                let mutable = self.eat(&TokenKind::Mut);
                let (name, _) = self.parse_ident("loop variable name")?;
                let ty = if self.eat(&TokenKind::Colon) {
                    Some(self.parse_type()?)
                } else {
                    None
                };
                self.expect(&TokenKind::In, "`in` in for loop")?;
                self.no_struct_init += 1;
                let iter = self.parse_expr();
                self.no_struct_init -= 1;
                let iter = iter?;
                let body = self.parse_block()?;
                self.eat(&TokenKind::Semicolon);
                statements.push(Stmt {
                    kind: StmtKind::For {
                        name,
                        mutable,
                        ty,
                        iter,
                        body,
                    },
                    span: self.span_since(stmt_start),
                });
                continue;
            }
            if self.at(&TokenKind::Loop) {
                let stmt_start = self.pos;
                self.bump();
                let body = self.parse_block()?;
                self.eat(&TokenKind::Semicolon);
                statements.push(Stmt {
                    kind: StmtKind::Loop { body },
                    span: self.span_since(stmt_start),
                });
                continue;
            }

            let stmt_start = self.pos;
            let expr = self.parse_expr()?;
            if self.eat(&TokenKind::Semicolon) {
                statements.push(Stmt {
                    kind: StmtKind::Expr(expr),
                    span: self.span_since(stmt_start),
                });
            } else if self.at(&TokenKind::RBrace) {
                tail = Some(Box::new(expr));
                break;
            } else if is_block_like(&expr) {
                statements.push(Stmt {
                    kind: StmtKind::Expr(expr),
                    span: self.span_since(stmt_start),
                });
            } else {
                return self.error("P014", "expected `;` after expression");
            }
        }
        self.expect(&TokenKind::RBrace, "`}`")?;
        Ok(Block {
            statements,
            tail,
            span: self.span_since(start),
        })
    }

    // ---------------------------------------------------------------------
    // types

    fn parse_for_binders(&mut self) -> PResult<Vec<String>> {
        self.expect(&TokenKind::Lt, "`<` after `for`")?;
        let mut binders = Vec::new();
        while !self.at_gt() && !self.at(&TokenKind::Eof) {
            binders.push(self.parse_lifetime_name("higher-ranked lifetime")?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_gt("`>` after higher-ranked lifetimes")?;
        Ok(binders)
    }

    fn parse_fn_type(&mut self, binders: Vec<String>, start: usize) -> PResult<Type> {
        self.bump();
        self.expect(&TokenKind::LParen, "`(` in function type")?;
        let mut params = Vec::new();
        while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
            params.push(self.parse_type()?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "`)` in function type")?;
        let ret = if self.eat(&TokenKind::Arrow) {
            self.parse_type()?
        } else {
            Type::primitive(PrimitiveType::Void, self.span_since(start))
        };
        Ok(Type::new(
            TypeKind::Fn {
                binders,
                params,
                ret: Box::new(ret),
            },
            self.span_since(start),
        ))
    }

    fn parse_type(&mut self) -> PResult<Type> {
        let start = self.pos;
        if self.at(&TokenKind::For) {
            self.bump();
            let binders = self.parse_for_binders()?;
            if !self.at(&TokenKind::Fn) {
                return self.error(
                    "P025",
                    "higher-ranked `for<'a>` is only supported on function types",
                );
            }
            return self.parse_fn_type(binders, start);
        }
        if self.eat(&TokenKind::Amp) {
            let lifetime = if let TokenKind::Lifetime(name) = self.peek().kind.clone() {
                self.bump();
                Some(name)
            } else {
                None
            };
            let mutable = self.eat(&TokenKind::Mut);
            let inner = self.parse_type()?;
            return Ok(Type::new(
                TypeKind::Ref {
                    mutable,
                    lifetime,
                    inner: Box::new(inner),
                },
                self.span_since(start),
            ));
        }
        if self.eat(&TokenKind::Star) {
            let inner = self.parse_type()?;
            return Ok(Type::new(
                TypeKind::Ptr(Box::new(inner)),
                self.span_since(start),
            ));
        }
        if self.at(&TokenKind::LBracket) {
            self.bump();
            if self.eat(&TokenKind::RBracket) {
                // `[]T` slice spelling from the draft.
                let element = self.parse_type()?;
                return Ok(Type::new(
                    TypeKind::Slice(Box::new(element)),
                    self.span_since(start),
                ));
            }
            let element = self.parse_type()?;
            if self.eat(&TokenKind::Semicolon) {
                let length = self.parse_array_length()?;
                self.expect(&TokenKind::RBracket, "`]` after array type")?;
                return Ok(Type::new(
                    TypeKind::Array {
                        element: Box::new(element),
                        length,
                    },
                    self.span_since(start),
                ));
            }
            self.expect(&TokenKind::RBracket, "`]` after slice type")?;
            return Ok(Type::new(
                TypeKind::Slice(Box::new(element)),
                self.span_since(start),
            ));
        }
        if self.at(&TokenKind::Fn) {
            return self.parse_fn_type(Vec::new(), start);
        }
        if self.at(&TokenKind::Dyn) {
            self.bump();
            let mut traits = Vec::new();
            loop {
                traits.push(self.parse_trait_path()?);
                if !self.eat(&TokenKind::Plus) {
                    break;
                }
            }
            return Ok(Type::new(TypeKind::Dyn(traits), self.span_since(start)));
        }
        if self.at(&TokenKind::LParen) {
            self.bump();
            self.expect(&TokenKind::RParen, "`)` for unit type")?;
            return Ok(Type::primitive(PrimitiveType::Void, self.span_since(start)));
        }
        if self.at(&TokenKind::SelfType) {
            self.bump();
            let mut segments = vec!["Self".to_string()];
            while matches!(self.peek().kind, TokenKind::Dot | TokenKind::ColonColon)
                && matches!(self.peek_at(1).kind, TokenKind::Ident(_))
            {
                self.bump();
                segments.push(self.parse_ident("associated type name")?.0);
            }
            let (lifetimes, args) = self.parse_type_args()?;
            return Ok(Type::new(
                TypeKind::Named {
                    path: Path::new(segments, self.span_since(start)),
                    lifetimes,
                    args,
                },
                self.span_since(start),
            ));
        }
        if let Some(name) = self.ident_text().map(str::to_string) {
            if name == "_" {
                self.bump();
                return Ok(Type::infer(self.span_since(start)));
            }
            if let Some(primitive) = PrimitiveType::parse(&name) {
                self.bump();
                return Ok(Type::primitive(primitive, self.span_since(start)));
            }
            let path = self.parse_path()?;
            let (lifetimes, args) = self.parse_type_args()?;
            return Ok(Type::new(
                TypeKind::Named {
                    path,
                    lifetimes,
                    args,
                },
                self.span_since(start),
            ));
        }
        self.error(
            "P015",
            format!("expected a type, found {}", self.peek().kind.describe()),
        )
    }

    fn parse_array_length(&mut self) -> PResult<ArrayLength> {
        match &self.peek().kind {
            TokenKind::Int { value, suffix } => {
                if suffix.is_some() {
                    return self.error("P016", "array length must not have an integer suffix");
                }
                if *value > u64::MAX as u128 {
                    return self.error("P017", "array length is too large");
                }
                let value = *value as u64;
                self.bump();
                Ok(ArrayLength::Const(value))
            }
            TokenKind::Ident(name) => {
                let name = name.clone();
                self.bump();
                Ok(ArrayLength::Param(name))
            }
            _ => self.error("P018", "expected an array length"),
        }
    }

    fn parse_type_args(&mut self) -> PResult<(Vec<String>, Vec<Type>)> {
        if !self.at(&TokenKind::Lt) {
            return Ok((Vec::new(), Vec::new()));
        }
        self.bump();
        let mut lifetimes = Vec::new();
        let mut args = Vec::new();
        while !self.at_gt() && !self.at(&TokenKind::Eof) {
            if let TokenKind::Lifetime(name) = self.peek().kind.clone() {
                self.bump();
                lifetimes.push(name);
            } else if let TokenKind::Int { value, suffix } = self.peek().kind.clone() {
                if suffix.is_some() {
                    return self.error("P016", "const type argument must not have a suffix");
                }
                if value > u64::MAX as u128 {
                    return self.error("P017", "const type argument is too large");
                }
                let start = self.pos;
                self.bump();
                args.push(Type::new(
                    TypeKind::ConstArg(value as u64),
                    self.span_since(start),
                ));
            } else {
                args.push(self.parse_type()?);
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_gt("`>` after type arguments")?;
        Ok((lifetimes, args))
    }

    // ---------------------------------------------------------------------
    // expressions

    fn parse_expr(&mut self) -> PResult<Expr> {
        self.parse_assignment()
    }

    fn parse_expr_no_struct(&mut self) -> PResult<Expr> {
        self.no_struct_init += 1;
        let result = self.parse_expr();
        self.no_struct_init -= 1;
        result
    }

    fn parse_assignment(&mut self) -> PResult<Expr> {
        let left = self.parse_range()?;
        let op = match self.peek().kind {
            TokenKind::Eq => Some(AssignOp::Assign),
            TokenKind::PlusEq => Some(AssignOp::Add),
            TokenKind::MinusEq => Some(AssignOp::Sub),
            TokenKind::StarEq => Some(AssignOp::Mul),
            TokenKind::SlashEq => Some(AssignOp::Div),
            TokenKind::PercentEq => Some(AssignOp::Rem),
            TokenKind::AmpEq => Some(AssignOp::BitAnd),
            TokenKind::PipeEq => Some(AssignOp::BitOr),
            TokenKind::CaretEq => Some(AssignOp::BitXor),
            TokenKind::ShlEq => Some(AssignOp::Shl),
            TokenKind::ShrEq => Some(AssignOp::Shr),
            _ => None,
        };
        if let Some(op) = op {
            self.bump();
            let value = self.parse_assignment()?;
            let span = left.span.merge(value.span);
            return Ok(Expr::new(
                ExprKind::Assign {
                    op,
                    target: Box::new(left),
                    value: Box::new(value),
                },
                span,
            ));
        }
        Ok(left)
    }

    fn parse_range(&mut self) -> PResult<Expr> {
        let start_expr = self.parse_or()?;
        if self.at(&TokenKind::DotDot) || self.at(&TokenKind::DotDotEq) {
            let inclusive = self.at(&TokenKind::DotDotEq);
            let op_span = self.bump().span;
            let end = if self.can_start_expr() {
                Some(Box::new(self.parse_or()?))
            } else {
                None
            };
            let span = start_expr
                .span
                .merge(end.as_ref().map(|e| e.span).unwrap_or(op_span));
            return Ok(Expr::new(
                ExprKind::Range {
                    start: Some(Box::new(start_expr)),
                    end,
                    inclusive,
                },
                span,
            ));
        }
        Ok(start_expr)
    }

    fn can_start_expr(&self) -> bool {
        matches!(
            self.peek().kind,
            TokenKind::Ident(_)
                | TokenKind::Int { .. }
                | TokenKind::Float { .. }
                | TokenKind::Str(_)
                | TokenKind::Char(_)
                | TokenKind::True
                | TokenKind::False
                | TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::LBrace
                | TokenKind::If
                | TokenKind::Match
                | TokenKind::Unsafe
                | TokenKind::Fn
                | TokenKind::Amp
                | TokenKind::Star
                | TokenKind::Minus
                | TokenKind::Bang
                | TokenKind::Await
                | TokenKind::Old
                | TokenKind::SelfValue
                | TokenKind::SelfType
                | TokenKind::Result
        )
    }

    fn parse_or(&mut self) -> PResult<Expr> {
        let mut left = self.parse_and()?;
        while self.at(&TokenKind::PipePipe) {
            self.bump();
            let right = self.parse_and()?;
            let span = left.span.merge(right.span);
            left = Expr::new(
                ExprKind::Binary {
                    op: BinaryOp::Or,
                    lhs: Box::new(left),
                    rhs: Box::new(right),
                },
                span,
            );
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> PResult<Expr> {
        let mut left = self.parse_comparison()?;
        while self.at(&TokenKind::AmpAmp) {
            self.bump();
            let right = self.parse_comparison()?;
            let span = left.span.merge(right.span);
            left = Expr::new(
                ExprKind::Binary {
                    op: BinaryOp::And,
                    lhs: Box::new(left),
                    rhs: Box::new(right),
                },
                span,
            );
        }
        Ok(left)
    }

    fn parse_comparison(&mut self) -> PResult<Expr> {
        let mut left = self.parse_bitor()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::EqEq => BinaryOp::Eq,
                TokenKind::Ne => BinaryOp::Ne,
                TokenKind::Lt => BinaryOp::Lt,
                TokenKind::Le => BinaryOp::Le,
                TokenKind::Gt => BinaryOp::Gt,
                TokenKind::Ge => BinaryOp::Ge,
                _ => break,
            };
            self.bump();
            let right = self.parse_bitor()?;
            let span = left.span.merge(right.span);
            left = Expr::new(
                ExprKind::Binary {
                    op,
                    lhs: Box::new(left),
                    rhs: Box::new(right),
                },
                span,
            );
        }
        Ok(left)
    }

    fn parse_bitor(&mut self) -> PResult<Expr> {
        let mut left = self.parse_bitxor()?;
        while self.at(&TokenKind::Pipe) {
            self.bump();
            let right = self.parse_bitxor()?;
            let span = left.span.merge(right.span);
            left = Expr::new(
                ExprKind::Binary {
                    op: BinaryOp::BitOr,
                    lhs: Box::new(left),
                    rhs: Box::new(right),
                },
                span,
            );
        }
        Ok(left)
    }

    fn parse_bitxor(&mut self) -> PResult<Expr> {
        let mut left = self.parse_bitand()?;
        while self.at(&TokenKind::Caret) {
            self.bump();
            let right = self.parse_bitand()?;
            let span = left.span.merge(right.span);
            left = Expr::new(
                ExprKind::Binary {
                    op: BinaryOp::BitXor,
                    lhs: Box::new(left),
                    rhs: Box::new(right),
                },
                span,
            );
        }
        Ok(left)
    }

    fn parse_bitand(&mut self) -> PResult<Expr> {
        let mut left = self.parse_shift()?;
        while self.at(&TokenKind::Amp) {
            self.bump();
            let right = self.parse_shift()?;
            let span = left.span.merge(right.span);
            left = Expr::new(
                ExprKind::Binary {
                    op: BinaryOp::BitAnd,
                    lhs: Box::new(left),
                    rhs: Box::new(right),
                },
                span,
            );
        }
        Ok(left)
    }

    fn parse_shift(&mut self) -> PResult<Expr> {
        let mut left = self.parse_additive()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Shl => BinaryOp::Shl,
                TokenKind::Shr => BinaryOp::Shr,
                _ => break,
            };
            self.bump();
            let right = self.parse_additive()?;
            let span = left.span.merge(right.span);
            left = Expr::new(
                ExprKind::Binary {
                    op,
                    lhs: Box::new(left),
                    rhs: Box::new(right),
                },
                span,
            );
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> PResult<Expr> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.bump();
            let right = self.parse_multiplicative()?;
            let span = left.span.merge(right.span);
            left = Expr::new(
                ExprKind::Binary {
                    op,
                    lhs: Box::new(left),
                    rhs: Box::new(right),
                },
                span,
            );
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> PResult<Expr> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Rem,
                _ => break,
            };
            self.bump();
            let right = self.parse_unary()?;
            let span = left.span.merge(right.span);
            left = Expr::new(
                ExprKind::Binary {
                    op,
                    lhs: Box::new(left),
                    rhs: Box::new(right),
                },
                span,
            );
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> PResult<Expr> {
        let start = self.pos;
        if self.eat(&TokenKind::Minus) {
            let expr = self.parse_unary()?;
            return Ok(Expr::new(
                ExprKind::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(expr),
                },
                self.span_since(start),
            ));
        }
        if self.eat(&TokenKind::Bang) {
            let expr = self.parse_unary()?;
            return Ok(Expr::new(
                ExprKind::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(expr),
                },
                self.span_since(start),
            ));
        }
        if self.eat(&TokenKind::Tilde) {
            let expr = self.parse_unary()?;
            return Ok(Expr::new(
                ExprKind::Unary {
                    op: UnaryOp::BitNot,
                    expr: Box::new(expr),
                },
                self.span_since(start),
            ));
        }
        if self.eat(&TokenKind::Star) {
            let expr = self.parse_unary()?;
            return Ok(Expr::new(
                ExprKind::Unary {
                    op: UnaryOp::Deref,
                    expr: Box::new(expr),
                },
                self.span_since(start),
            ));
        }
        if self.eat(&TokenKind::Amp) {
            let mutable = self.eat(&TokenKind::Mut);
            let expr = self.parse_unary()?;
            return Ok(Expr::new(
                ExprKind::Unary {
                    op: if mutable {
                        UnaryOp::RefMut
                    } else {
                        UnaryOp::Ref
                    },
                    expr: Box::new(expr),
                },
                self.span_since(start),
            ));
        }
        if self.eat(&TokenKind::Await) {
            let expr = self.parse_unary()?;
            return Ok(Expr::new(
                ExprKind::Await(Box::new(expr)),
                self.span_since(start),
            ));
        }
        if self.eat(&TokenKind::Old) {
            self.expect(&TokenKind::LParen, "`(` after old")?;
            let expr = self.parse_expr()?;
            self.expect(&TokenKind::RParen, "`)` after old expression")?;
            return Ok(Expr::new(
                ExprKind::Old(Box::new(expr)),
                self.span_since(start),
            ));
        }
        if self.eat(&TokenKind::Result) {
            return Ok(Expr::new(ExprKind::ResultRef, self.span_since(start)));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> PResult<Expr> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.at(&TokenKind::LParen) {
                let start = expr.span;
                let args = self.parse_call_args()?;
                let span = start.merge(self.previous_span());
                expr = Expr::new(
                    ExprKind::Call {
                        callee: Box::new(expr),
                        args,
                        type_args: Vec::new(),
                        const_args: Vec::new(),
                    },
                    span,
                );
            } else if self.at(&TokenKind::LBracket) {
                self.bump();
                let index = self.parse_expr()?;
                let end = self.expect(&TokenKind::RBracket, "`]` after index")?;
                let span = expr.span.merge(end.span);
                expr = Expr::new(
                    ExprKind::Index {
                        base: Box::new(expr),
                        index: Box::new(index),
                    },
                    span,
                );
            } else if self.at(&TokenKind::Dot) {
                // Field access after a call/index. A plain dotted path was
                // already consumed by `parse_primary`.
                self.bump();
                let (name, name_span) = self.parse_ident("field name after `.`")?;
                let span = expr.span.merge(name_span);
                expr = Expr::new(
                    ExprKind::Field {
                        base: Box::new(expr),
                        name,
                    },
                    span,
                );
            } else if self.at(&TokenKind::Question) {
                return self.error(
                    "P019",
                    "the `?` error-propagation operator is not part of Saq v0.1; use `match`",
                );
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn previous_span(&self) -> Span {
        self.pos
            .checked_sub(1)
            .and_then(|i| self.tokens.get(i))
            .map(|t| t.span)
            .unwrap_or_else(|| self.peek().span)
    }

    fn parse_call_args(&mut self) -> PResult<Vec<Expr>> {
        self.expect(&TokenKind::LParen, "`(` before arguments")?;
        let mut args = Vec::new();
        while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
            let arg = self.parse_expr();
            args.push(arg?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "`)` after arguments")?;
        Ok(args)
    }

    fn parse_primary(&mut self) -> PResult<Expr> {
        let start = self.pos;
        match self.peek().kind.clone() {
            TokenKind::Int { value, suffix } => {
                self.bump();
                Ok(Expr::new(
                    ExprKind::Int { value, suffix },
                    self.span_since(start),
                ))
            }
            TokenKind::Float { value, suffix } => {
                self.bump();
                Ok(Expr::new(
                    ExprKind::Float { value, suffix },
                    self.span_since(start),
                ))
            }
            TokenKind::Str(value) => {
                self.bump();
                Ok(Expr::new(ExprKind::Str(value), self.span_since(start)))
            }
            TokenKind::Char(value) => {
                self.bump();
                Ok(Expr::new(ExprKind::Char(value), self.span_since(start)))
            }
            TokenKind::True => {
                self.bump();
                Ok(Expr::new(ExprKind::Bool(true), self.span_since(start)))
            }
            TokenKind::False => {
                self.bump();
                Ok(Expr::new(ExprKind::Bool(false), self.span_since(start)))
            }
            TokenKind::LParen => {
                self.bump();
                if self.eat(&TokenKind::RParen) {
                    return Ok(Expr::new(ExprKind::Unit, self.span_since(start)));
                }
                let expr = self.parse_expr()?;
                if self.eat(&TokenKind::Comma) {
                    return self.error(
                        "P020",
                        "tuple expressions are not supported in Saq v0.1; use a struct",
                    );
                }
                self.expect(&TokenKind::RParen, "`)` after expression")?;
                Ok(expr)
            }
            TokenKind::LBracket => self.parse_array_literal(),
            TokenKind::LBrace => {
                let block = self.parse_block()?;
                Ok(Expr::new(ExprKind::Block(block), self.span_since(start)))
            }
            TokenKind::If => self.parse_if_expr(),
            TokenKind::Match => self.parse_match_expr(),
            TokenKind::Unsafe => {
                self.bump();
                let block = self.parse_block()?;
                Ok(Expr::new(ExprKind::Unsafe(block), self.span_since(start)))
            }
            TokenKind::Fn => self.parse_fn_literal(),
            TokenKind::Async => {
                self.bump();
                if self.at(&TokenKind::Fn) {
                    self.parse_fn_literal_after_async(start)
                } else {
                    self.error("P021", "expected `fn` after `async`")
                }
            }
            TokenKind::SelfValue | TokenKind::SelfType => {
                let token = self.bump();
                let name = match token.kind {
                    TokenKind::SelfValue => "self",
                    TokenKind::SelfType => "Self",
                    _ => unreachable!(),
                };
                Ok(Expr::new(
                    ExprKind::Name {
                        path: Path::single(name, token.span),
                        type_args: Vec::new(),
                        const_args: Vec::new(),
                    },
                    token.span,
                ))
            }
            TokenKind::Ident(_) => self.parse_name_or_struct_literal(),
            _ => self.error(
                "P022",
                format!(
                    "expected an expression, found {}",
                    self.peek().kind.describe()
                ),
            ),
        }
    }

    fn parse_array_literal(&mut self) -> PResult<Expr> {
        let start = self.pos;
        self.expect(&TokenKind::LBracket, "`[`")?;
        if self.eat(&TokenKind::RBracket) {
            return Ok(Expr::new(
                ExprKind::Array(Vec::new()),
                self.span_since(start),
            ));
        }
        let first = self.parse_expr()?;
        if self.eat(&TokenKind::Semicolon) {
            let count = self.parse_expr()?;
            self.expect(&TokenKind::RBracket, "`]` after array repetition")?;
            return Ok(Expr::new(
                ExprKind::RepeatArray {
                    value: Box::new(first),
                    count: Box::new(count),
                },
                self.span_since(start),
            ));
        }
        let mut values = vec![first];
        while self.eat(&TokenKind::Comma) {
            if self.at(&TokenKind::RBracket) {
                break;
            }
            values.push(self.parse_expr()?);
        }
        self.expect(&TokenKind::RBracket, "`]` after array literal")?;
        Ok(Expr::new(ExprKind::Array(values), self.span_since(start)))
    }

    fn parse_if_expr(&mut self) -> PResult<Expr> {
        let start = self.pos;
        self.expect(&TokenKind::If, "`if`")?;
        self.no_struct_init += 1;
        let condition = self.parse_expr();
        self.no_struct_init -= 1;
        let condition = condition?;
        let then_block = self.parse_block()?;
        let else_branch = if self.eat(&TokenKind::Else) {
            if self.at(&TokenKind::If) {
                Some(Box::new(self.parse_if_expr()?))
            } else {
                let block = self.parse_block()?;
                Some(Box::new(Expr::new(
                    ExprKind::Block(block),
                    self.span_since(start),
                )))
            }
        } else {
            None
        };
        Ok(Expr::new(
            ExprKind::If {
                condition: Box::new(condition),
                then_block,
                else_branch,
            },
            self.span_since(start),
        ))
    }

    fn parse_match_expr(&mut self) -> PResult<Expr> {
        let start = self.pos;
        self.expect(&TokenKind::Match, "`match`")?;
        self.no_struct_init += 1;
        let scrutinee = self.parse_expr();
        self.no_struct_init -= 1;
        let scrutinee = scrutinee?;
        self.expect(&TokenKind::LBrace, "`{` after match scrutinee")?;
        let mut arms = Vec::new();
        while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
            while self.eat(&TokenKind::Comma) || self.eat(&TokenKind::Semicolon) {}
            if self.at(&TokenKind::RBrace) {
                break;
            }
            let arm_start = self.pos;
            let pattern = self.parse_pattern()?;
            let guard = if self.eat(&TokenKind::If) {
                Some(self.parse_expr_no_struct()?)
            } else {
                None
            };
            self.expect(&TokenKind::FatArrow, "`=>` in match arm")?;
            let body = self.parse_expr()?;
            arms.push(MatchArm {
                pattern,
                guard,
                body,
                span: self.span_since(arm_start),
            });
            self.eat(&TokenKind::Comma);
        }
        self.expect(&TokenKind::RBrace, "`}` after match arms")?;
        Ok(Expr::new(
            ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            self.span_since(start),
        ))
    }

    fn parse_pattern(&mut self) -> PResult<Pattern> {
        let start = self.pos;
        let mut patterns = vec![self.parse_single_pattern()?];
        while self.eat(&TokenKind::Pipe) {
            patterns.push(self.parse_single_pattern()?);
        }
        if patterns.len() == 1 {
            Ok(patterns.pop().expect("one pattern"))
        } else {
            Ok(Pattern {
                kind: PatternKind::Or(patterns),
                span: self.span_since(start),
            })
        }
    }

    fn parse_single_pattern(&mut self) -> PResult<Pattern> {
        let start = self.pos;
        if let TokenKind::Int { value, .. } = self.peek().kind.clone() {
            self.bump();
            return Ok(Pattern {
                kind: PatternKind::Literal(LiteralPattern::Int(value)),
                span: self.span_since(start),
            });
        }
        if let TokenKind::Minus = self.peek().kind {
            self.bump();
            if let TokenKind::Int { value, .. } = self.peek().kind.clone() {
                self.bump();
                return Ok(Pattern {
                    kind: PatternKind::Literal(LiteralPattern::NegativeInt(value)),
                    span: self.span_since(start),
                });
            }
            return self.error("P023", "expected an integer after `-` in pattern");
        }
        if let TokenKind::True = self.peek().kind {
            self.bump();
            return Ok(Pattern {
                kind: PatternKind::Literal(LiteralPattern::Bool(true)),
                span: self.span_since(start),
            });
        }
        if let TokenKind::False = self.peek().kind {
            self.bump();
            return Ok(Pattern {
                kind: PatternKind::Literal(LiteralPattern::Bool(false)),
                span: self.span_since(start),
            });
        }
        if let TokenKind::Char(value) = self.peek().kind.clone() {
            self.bump();
            return Ok(Pattern {
                kind: PatternKind::Literal(LiteralPattern::Char(value)),
                span: self.span_since(start),
            });
        }
        if let TokenKind::Str(value) = self.peek().kind.clone() {
            self.bump();
            return Ok(Pattern {
                kind: PatternKind::Literal(LiteralPattern::Str(value)),
                span: self.span_since(start),
            });
        }
        let mutable = self.eat(&TokenKind::Mut);
        if self.at_ident() && self.ident_text() == Some("_") {
            self.bump();
            return Ok(Pattern {
                kind: PatternKind::Wildcard,
                span: self.span_since(start),
            });
        }
        let (first, _) = self.parse_ident("pattern")?;
        if mutable {
            return Ok(Pattern {
                kind: PatternKind::Binding {
                    name: first,
                    mutable: true,
                },
                span: self.span_since(start),
            });
        }

        let mut segments = vec![first.clone()];
        while matches!(self.peek().kind, TokenKind::Dot | TokenKind::ColonColon)
            && matches!(self.peek_at(1).kind, TokenKind::Ident(_))
        {
            self.bump();
            let (segment, _) = self.parse_ident("pattern path segment")?;
            segments.push(segment);
        }

        if segments.len() == 1 && !starts_uppercase(&segments[0]) && !self.at(&TokenKind::LParen) {
            return Ok(Pattern {
                kind: PatternKind::Binding {
                    name: first,
                    mutable: false,
                },
                span: self.span_since(start),
            });
        }

        if self.eat(&TokenKind::LBrace) {
            let mut fields = Vec::new();
            while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
                let (name, _) = self.parse_ident("pattern field name")?;
                let pattern = if self.eat(&TokenKind::Colon) {
                    self.parse_pattern()?
                } else {
                    Pattern {
                        kind: PatternKind::Binding {
                            name: name.clone(),
                            mutable: false,
                        },
                        span: self.peek().span,
                    }
                };
                fields.push((name, pattern));
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RBrace, "`}` after pattern fields")?;
            return Ok(Pattern {
                kind: PatternKind::EnumStruct {
                    path: Path::new(segments, self.span_since(start)),
                    fields,
                },
                span: self.span_since(start),
            });
        }

        let payload = if self.eat(&TokenKind::LParen) {
            let mut payload = Vec::new();
            while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                payload.push(self.parse_pattern()?);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "`)` after pattern payload")?;
            payload
        } else {
            Vec::new()
        };

        Ok(Pattern {
            kind: PatternKind::Enum {
                path: Path::new(segments, self.span_since(start)),
                payload,
            },
            span: self.span_since(start),
        })
    }

    fn parse_fn_literal(&mut self) -> PResult<Expr> {
        let start = self.pos;
        self.expect(&TokenKind::Fn, "`fn`")?;
        self.parse_fn_literal_common(start, false)
    }

    fn parse_fn_literal_after_async(&mut self, start: usize) -> PResult<Expr> {
        self.expect(&TokenKind::Fn, "`fn` after `async`")?;
        self.parse_fn_literal_common(start, true)
    }

    fn parse_fn_literal_common(&mut self, start: usize, is_async: bool) -> PResult<Expr> {
        let mut captures = Vec::new();
        if self.eat(&TokenKind::LBracket) {
            while !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::Eof) {
                let capture_start = self.pos;
                let by_ref = self.eat(&TokenKind::Amp);
                let mutable = self.eat(&TokenKind::Mut);
                let (name, _) = self.parse_ident("capture name")?;
                captures.push(Capture {
                    name,
                    mutable,
                    by_ref,
                    span: self.span_since(capture_start),
                });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RBracket, "`]` after captures")?;
        }
        let params = self.parse_params()?;
        let ret = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let body = self.parse_block()?;
        Ok(Expr::new(
            ExprKind::FnLit {
                params,
                ret,
                captures,
                body,
                is_async,
            },
            self.span_since(start),
        ))
    }

    fn parse_name_or_struct_literal(&mut self) -> PResult<Expr> {
        let start = self.pos;
        let path = self.parse_path()?;
        let (type_args, const_args) = self.try_parse_call_type_args()?;
        if self.at(&TokenKind::LBrace) && self.no_struct_init == 0 {
            self.bump();
            let mut fields = Vec::new();
            while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
                let field_start = self.pos;
                let (name, _) = self.parse_ident("field name")?;
                self.expect(&TokenKind::Colon, "`:` after field name")?;
                let value = self.parse_expr()?;
                fields.push(FieldInit {
                    name,
                    value,
                    span: self.span_since(field_start),
                });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RBrace, "`}` after struct literal")?;
            return Ok(Expr::new(
                ExprKind::StructLit {
                    path,
                    type_args,
                    const_args,
                    fields,
                },
                self.span_since(start),
            ));
        }
        Ok(Expr::new(
            ExprKind::Name {
                path,
                type_args,
                const_args,
            },
            self.span_since(start),
        ))
    }

    fn try_parse_call_type_args(&mut self) -> PResult<(Vec<Type>, Vec<u64>)> {
        if !self.at(&TokenKind::Lt) {
            return Ok((Vec::new(), Vec::new()));
        }
        // A generic call must be written without spaces: `identity<i64>(x)`.
        // This keeps `a < b` unambiguous in expression position.
        let lt = self.peek().span;
        let next = self.peek_at(1).span;
        if lt.end != next.start {
            return Ok((Vec::new(), Vec::new()));
        }
        let save = self.pos;
        self.bump();
        let mut args = Vec::new();
        let mut const_args = Vec::new();
        let parsed = (|| -> PResult<()> {
            while !self.at_gt() && !self.at(&TokenKind::Eof) {
                match &self.peek().kind {
                    TokenKind::Lifetime(_) => {
                        self.bump();
                    }
                    TokenKind::Int { value, .. } => {
                        if *value > u64::MAX as u128 {
                            return self.error("P023", "const generic argument is too large");
                        }
                        const_args.push(*value as u64);
                        self.bump();
                    }
                    _ => args.push(self.parse_type()?),
                }
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect_gt("`>` after generic arguments")?;
            Ok(())
        })();
        if parsed.is_err() {
            self.pos = save;
            return Ok((Vec::new(), Vec::new()));
        }
        if self.at(&TokenKind::LParen)
            || self.at(&TokenKind::LBrace)
            || self.at(&TokenKind::ColonColon)
            || self.at(&TokenKind::Dot)
        {
            Ok((args, const_args))
        } else {
            self.pos = save;
            Ok((Vec::new(), Vec::new()))
        }
    }

    fn parse_trait_path(&mut self) -> PResult<Path> {
        let start = self.pos;
        let mut path = self.parse_path()?;
        if self.eat(&TokenKind::Lt) {
            while !self.at_gt() && !self.at(&TokenKind::Eof) {
                if matches!(self.peek().kind, TokenKind::Lifetime(_)) {
                    path.lifetimes
                        .push(self.parse_lifetime_name("trait lifetime argument")?);
                } else {
                    path.args.push(self.parse_type()?);
                }
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect_gt("`>` after trait arguments")?;
        }
        path.span = self.span_since(start);
        Ok(path)
    }

    fn parse_path(&mut self) -> PResult<Path> {
        let start = self.pos;
        let (first, _) = self.parse_ident("path segment")?;
        let mut segments = vec![first];
        while matches!(self.peek().kind, TokenKind::Dot | TokenKind::ColonColon) {
            // Stop at `..`; the lexer already distinguishes it.
            if !matches!(
                self.peek_at(1).kind,
                TokenKind::Ident(_) | TokenKind::Result
            ) {
                break;
            }
            self.bump();
            let (segment, _) = self.parse_ident("path segment")?;
            segments.push(segment);
        }
        Ok(Path::new(segments, self.span_since(start)))
    }
}

// Helper used in a dead branch above without introducing a public token kind.

fn merge_where_bounds(generics: &mut [GenericParam], where_clause: &WhereClause) {
    for (name, bounds) in &where_clause.bounds {
        if let Some(param) = generics.iter_mut().find(|param| &param.name == name) {
            for bound in bounds {
                if !param
                    .bounds
                    .iter()
                    .any(|existing| existing.display() == bound.display())
                {
                    param.bounds.push(bound.clone());
                }
            }
        }
    }
    for (name, bound) in &where_clause.lifetime_bounds {
        if let Some(param) = generics.iter_mut().find(|param| &param.name == name) {
            if !param.lifetime_bounds.contains(bound) {
                param.lifetime_bounds.push(bound.clone());
            }
        }
    }
}

fn starts_uppercase(name: &str) -> bool {
    name.chars()
        .next()
        .map(|c| c.is_uppercase())
        .unwrap_or(false)
}

fn is_block_like(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Block(_) | ExprKind::Unsafe(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(source: &str) -> Module {
        let output = parse(source);
        assert!(
            output.errors.is_empty(),
            "parse errors: {:#?}",
            output.errors
        );
        output.module.expect("module")
    }

    #[test]
    fn parses_higher_ranked_function_type() {
        let module = parse_ok(
            "module m; fn f(callback: for<'a> fn(&'a i64) -> &'a i64) -> i64 { return 0; }",
        );
        assert_eq!(module.items.len(), 1);
    }

    #[test]
    fn parses_minimal_module() {
        let module = parse_ok("module math;");
        assert_eq!(module.name.display(), "math");
    }

    #[test]
    fn parses_imports_and_alias() {
        let module = parse_ok("module m; import std.io; import std.math as math;");
        assert_eq!(module.items.len(), 2);
        match &module.items[0] {
            Item::Import(import) => assert_eq!(import.path.display(), "std.io"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn parses_function() {
        let module = parse_ok("module m; export fn add(a: i64, b: i64) -> i64 { return a + b; }");
        let Item::Fn(function) = &module.items[0] else {
            panic!("not a function");
        };
        assert_eq!(function.name, "add");
        assert_eq!(function.vis, Visibility::Public);
        assert_eq!(function.params.len(), 2);
        assert!(matches!(
            function.ret.as_ref().map(|ty| &ty.kind),
            Some(TypeKind::Primitive(PrimitiveType::I64))
        ));
        assert!(function.body.is_some());
    }

    #[test]
    fn parses_struct_enum_trait_impl() {
        let source = r#"
module m;
struct Point { x: f64; y: f64; }
enum Status { Idle, Running, Failed, }
trait Drawable { fn draw(value: &Self) -> void; }
impl Drawable for Point { fn draw(value: &Point) -> void { return; } }
"#;
        let module = parse_ok(source);
        assert!(module.items.iter().any(|i| matches!(i, Item::Struct(_))));
        assert!(module.items.iter().any(|i| matches!(i, Item::Enum(_))));
        assert!(module.items.iter().any(|i| matches!(i, Item::Trait(_))));
        assert!(module.items.iter().any(|i| matches!(i, Item::Impl(_))));
    }

    #[test]
    fn parses_generics_constraints_and_contracts() {
        let source = r#"
module m;
fn maximum<T: Comparable>(a: T, b: T) -> T { return a; }
fn divide(a: i64, b: i64) -> i64
    effect pure
    contract { requires b != 0; ensures result == a / b; }
{
    return a / b;
}
"#;
        let module = parse_ok(source);
        let Item::Fn(maximum) = &module.items[0] else {
            panic!()
        };
        assert_eq!(maximum.generics.len(), 1);
        assert_eq!(maximum.generics[0].bounds[0].display(), "Comparable");
        let Item::Fn(divide) = &module.items[1] else {
            panic!()
        };
        assert!(divide.effects.explicit && divide.effects.pure);
        assert_eq!(divide.contract.requires.len(), 1);
        assert_eq!(divide.contract.ensures.len(), 1);
    }

    #[test]
    fn parses_effects_and_async() {
        let source = r#"
module m;
async fn fetch(url: string) -> string effect [network, io] {
    return url;
}
"#;
        let module = parse_ok(source);
        let Item::Fn(fetch) = &module.items[0] else {
            panic!()
        };
        assert!(fetch.is_async);
        assert_eq!(
            fetch.effects.effect_names(),
            vec!["network".to_string(), "io".to_string()]
        );
    }

    #[test]
    fn parses_control_flow_and_match() {
        let source = r#"
module m;
fn f(x: i64) -> i64 {
    let mut total: i64 = 0;
    while total < x { total += 1; }
    for i in 0..10 { total += i; }
    match x {
        0 => { return 1; },
        _ => { return total; },
    }
}
"#;
        let module = parse_ok(source);
        let Item::Fn(f) = &module.items[0] else {
            panic!()
        };
        assert!(f.body.is_some());
    }

    #[test]
    fn parses_struct_literal_and_field_access() {
        let module =
            parse_ok("module m; fn f() -> i64 { let p = Point { x: 1, y: 2, }; return p.x; }");
        let Item::Fn(f) = &module.items[0] else {
            panic!()
        };
        let block = f.body.as_ref().unwrap();
        let StmtKind::Let { init, .. } = &block.statements[0].kind else {
            panic!()
        };
        assert!(matches!(
            init.as_ref().unwrap().kind,
            ExprKind::StructLit { .. }
        ));
    }

    #[test]
    fn parses_generic_call_and_cast() {
        let module = parse_ok(
            "module m; fn f() -> i64 { let x: f64 = cast<f64>(1); let y = identity<i64>(2); return y; }",
        );
        let Item::Fn(f) = &module.items[0] else {
            panic!()
        };
        assert!(matches!(f.body, Some(_)));
    }

    #[test]
    fn parses_closure_with_capture() {
        let module = parse_ok(
            "module m; fn f() -> i64 { let factor = 10; let multiply = fn[factor](x: i64) -> i64 { return x * factor; }; return multiply(2); }",
        );
        let Item::Fn(f) = &module.items[0] else {
            panic!()
        };
        assert!(matches!(f.body, Some(_)));
    }

    #[test]
    fn parses_extern_block() {
        let module = parse_ok("module m; extern \"C\" { fn puts(value: *u8) -> i32; }");
        assert!(matches!(module.items[0], Item::Extern(_)));
    }

    #[test]
    fn parses_invariant() {
        let module =
            parse_ok("module m; struct Account { balance: u64; } invariant { balance >= 0; }");
        let Item::Struct(account) = &module.items[0] else {
            panic!()
        };
        assert_eq!(account.invariants.len(), 1);
    }

    #[test]
    fn rejects_missing_module() {
        let output = parse("fn f() -> void {}");
        assert!(!output.errors.is_empty());
        assert!(output.errors[0].message.contains("module"));
    }

    #[test]
    fn rejects_missing_semicolon() {
        let output = parse("module m; fn f() -> void { let x = 1 }");
        assert!(!output.errors.is_empty());
    }

    #[test]
    fn rejects_tuple_expression() {
        let output = parse("module m; fn f() -> void { let x = (1, 2); }");
        assert!(!output.errors.is_empty());
    }

    #[test]
    fn recovers_after_bad_item() {
        let output = parse("module m; fn ; fn good() -> void {}");
        assert!(!output.errors.is_empty());
        assert!(output.module.is_some());
    }

    #[test]
    fn recovers_from_keyword_after_import() {
        let output = parse("module m; import missing.module; fn f() -> void {}");
        assert!(!output.errors.is_empty());
        assert!(output.module.is_some());
    }

    #[test]
    fn parses_nested_generic_arguments_with_split_closing() {
        let module = parse_ok(
            "module m; struct Pair<T> { first: T; second: T; } fn f(x: Pair<Pair<i64>>) -> void {}",
        );
        let Item::Fn(f) = &module.items[1] else {
            panic!()
        };
        assert_eq!(f.params.len(), 1);
    }

    #[test]
    fn parses_struct_literal_type_arguments() {
        let module = parse_ok(
            "module m; struct Pair<T> { first: T; second: T; } fn f() -> void { let p = Pair<i64> { first: 1, second: 2 }; }",
        );
        let Item::Fn(f) = &module.items[1] else {
            panic!()
        };
        let StmtKind::Let { init, .. } = &f.body.as_ref().unwrap().statements[0].kind else {
            panic!()
        };
        assert!(matches!(
            init.as_ref().unwrap().kind,
            ExprKind::StructLit { .. }
        ));
    }

    #[test]
    fn parses_enum_struct_variant_literal() {
        let module =
            parse_ok("module m; enum E { A { x: i64; } } fn f() -> void { let e = E.A { x: 1 }; }");
        assert_eq!(module.items.len(), 2);
    }

    #[test]
    fn parses_dyn_and_lifetimes() {
        let module = parse_ok(
            "module m; fn first<'a>(a: &'a i64) -> &'a i64 { return a; } fn use_it(value: dyn Drawable + Send) -> void {}",
        );
        assert_eq!(module.items.len(), 2);
    }

    #[test]
    fn parses_explicit_const_generic_call() {
        let module =
            parse_ok("module m; fn f(values: [i64; 4]) -> i64 { return first<4>(values); }");
        let Item::Fn(function) = &module.items[0] else {
            panic!()
        };
        let StmtKind::Return(Some(expr)) = &function.body.as_ref().unwrap().statements[0].kind
        else {
            panic!()
        };
        let ExprKind::Call { callee, .. } = &expr.kind else {
            panic!()
        };
        let ExprKind::Name { const_args, .. } = &callee.kind else {
            panic!()
        };
        assert_eq!(const_args, &[4]);
    }

    #[test]
    fn parses_bitwise_not() {
        let module = parse_ok("module m; fn f() -> i64 { return ~0i64; }");
        let Item::Fn(function) = &module.items[0] else {
            panic!()
        };
        let StmtKind::Return(Some(expr)) = &function.body.as_ref().unwrap().statements[0].kind
        else {
            panic!()
        };
        assert!(matches!(
            expr.kind,
            ExprKind::Unary {
                op: UnaryOp::BitNot,
                ..
            }
        ));
    }

    #[test]
    fn parses_bounded_forall_contract() {
        let module = parse_ok(
            "module m; fn f(value: i64) -> i64 contract { ensures forall i in 0..3: value >= i; } { return value; }",
        );
        let Item::Fn(function) = &module.items[0] else {
            panic!()
        };
        assert!(matches!(
            function.contract.ensures[0].kind,
            ExprKind::Forall { .. }
        ));
    }

    #[test]
    fn parses_bounded_exists_contract() {
        let module = parse_ok(
            "module m; fn f(value: i64) -> i64 contract { ensures exists i in 0..3: value >= i; } { return value; }",
        );
        let Item::Fn(function) = &module.items[0] else {
            panic!()
        };
        assert!(matches!(
            function.contract.ensures[0].kind,
            ExprKind::Exists { .. }
        ));
    }

    #[test]
    fn parses_effect_policy() {
        let module = parse_ok(
            "module m; effect_policy { allow [io, network]; deny [process, unsafe]; } fn main() -> i64 { return 0; }",
        );
        let policy = module.effect_policy.expect("effect policy");
        assert_eq!(policy.allow, vec!["io", "network"]);
        assert_eq!(policy.deny, vec!["process", "unsafe"]);
    }

    #[test]
    fn parses_where_value_constraints() {
        let module = parse_ok(
            "module m; fn make<const N: usize>(x: i64) -> [i64; N] where N > 0 { return [x; N]; }",
        );
        let Item::Fn(function) = &module.items[0] else {
            panic!()
        };
        assert_eq!(function.generics.len(), 1);
    }

    #[test]
    fn parses_attributes() {
        let module = parse_ok(
            r#"module m; @inline @deprecated("old") fn f() -> i64 { return 1; } @abi(frozen) struct S { x: i64; }"#,
        );
        assert_eq!(module.items[0].attrs().len(), 2);
        assert_eq!(module.items[1].attrs().len(), 1);
    }

    #[test]
    fn parses_or_patterns_and_guards() {
        let module = parse_ok(
            "module m; fn f(x: i64) -> i64 { match x { 1 | 2 => { return 3; }, n if n > 0 => { return n; }, _ => { return 0; }, } }",
        );
        let Item::Fn(f) = &module.items[0] else {
            panic!()
        };
        assert!(f.body.is_some());
    }

    #[test]
    fn parses_borrow_and_deref() {
        let module = parse_ok("module m; fn f(x: &mut i64) -> i64 { *x += 1; return *x; }");
        assert_eq!(module.items.len(), 1);
    }

    #[test]
    fn parses_extern_and_unsafe_fn() {
        let module = parse_ok(
            r#"module m; extern "C" { fn puts(value: *u8) -> i32; } unsafe fn raw(p: *i64) -> i64 { return *p; }"#,
        );
        assert_eq!(module.items.len(), 2);
    }

    #[test]
    fn parses_arrays_and_slices() {
        let module =
            parse_ok("module m; fn f(a: [i64; 4], b: []i64, c: &[u8]) -> usize { return 0; }");
        let Item::Fn(function) = &module.items[0] else {
            panic!()
        };
        assert_eq!(function.params.len(), 3);
    }

    #[test]
    fn parse_is_stable_on_garbage() {
        for source in [
            "",
            "module",
            "module m; struct",
            "module m; fn f( {",
            "module m; let x = ;",
            "module m; /* unterminated",
        ] {
            let output = parse(source);
            let _ = output.errors;
        }
    }
}
