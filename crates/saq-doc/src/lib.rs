//! Markdown documentation generator for Saq modules.

use saq_lexer::{lex, LexError, Token, TokenKind};

/// Render a module's public surface as Markdown.
pub fn render_module(source: &str) -> Result<String, Vec<LexError>> {
    let output = lex(source);
    if !output.errors.is_empty() {
        return Err(output.errors);
    }
    let tokens = output
        .tokens
        .iter()
        .filter(|token| !matches!(token.kind, TokenKind::Eof))
        .collect::<Vec<_>>();
    let module = module_name_tokens(&tokens).unwrap_or_else(|| "<unknown>".to_string());
    let mut sections: Vec<Section> = Vec::new();
    let mut pending_docs: Vec<String> = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        match &token.kind {
            TokenKind::DocComment(text) => {
                pending_docs.push(text.trim().to_string());
                index += 1;
            }
            TokenKind::Fn
            | TokenKind::Struct
            | TokenKind::Enum
            | TokenKind::Trait
            | TokenKind::Type
            | TokenKind::Const => {
                let kind = match token.kind {
                    TokenKind::Fn => Kind::Function,
                    TokenKind::Struct => Kind::Struct,
                    TokenKind::Enum => Kind::Enum,
                    TokenKind::Trait => Kind::Trait,
                    TokenKind::Type => Kind::Type,
                    TokenKind::Const => Kind::Const,
                    _ => unreachable!(),
                };
                let name_index = index + 1;
                let name = match tokens.get(name_index).map(|token| &token.kind) {
                    Some(TokenKind::Ident(name)) => name.clone(),
                    _ => {
                        index += 1;
                        continue;
                    }
                };
                let signature_end = tokens
                    .iter()
                    .skip(name_index + 1)
                    .find(|token| matches!(token.kind, TokenKind::LBrace | TokenKind::Semicolon))
                    .map(|token| token.span.start)
                    .unwrap_or(tokens[name_index].span.end);
                let signature = normalize_signature(&source[token.span.start..signature_end]);
                let exported = index > 0 && matches!(tokens[index - 1].kind, TokenKind::Export);
                let docs = std::mem::take(&mut pending_docs);
                if !sections.iter().any(|section| section.kind == kind) {
                    sections.push(Section {
                        kind,
                        items: Vec::new(),
                    });
                }
                let section = sections
                    .iter_mut()
                    .find(|section| section.kind == kind)
                    .expect("section");
                section.items.push(Item {
                    name,
                    signature,
                    docs,
                    exported,
                });
                index += 1;
            }
            _ => {
                if !matches!(token.kind, TokenKind::Export | TokenKind::Pub) {
                    pending_docs.clear();
                }
                index += 1;
            }
        }
    }

    let mut out = String::new();
    out.push_str(&format!("# `{module}`\n"));
    if sections.is_empty() {
        out.push_str("\n_No documented items._\n");
        return Ok(out);
    }
    for section in sections {
        out.push_str(&format!("\n## {}\n", section.kind.heading()));
        for item in section.items {
            out.push_str(&format!("\n### `{}`\n", item.signature));
            if item.exported {
                out.push_str("\nExported.\n");
            }
            if !item.docs.is_empty() {
                out.push('\n');
                for line in &item.docs {
                    if line.is_empty() {
                        out.push('>');
                    } else {
                        out.push_str(&format!("> {line}"));
                    }
                    out.push('\n');
                }
            }
            let _ = item.name;
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Function,
    Struct,
    Enum,
    Trait,
    Type,
    Const,
}

impl Kind {
    fn heading(self) -> &'static str {
        match self {
            Kind::Function => "Functions",
            Kind::Struct => "Structs",
            Kind::Enum => "Enums",
            Kind::Trait => "Traits",
            Kind::Type => "Type aliases",
            Kind::Const => "Constants",
        }
    }
}

struct Section {
    kind: Kind,
    items: Vec<Item>,
}

struct Item {
    name: String,
    signature: String,
    docs: Vec<String>,
    exported: bool,
}

/// Extract the module path from a Saq source file.
pub fn module_name(source: &str) -> Option<String> {
    let tokens = lex(source).tokens;
    let tokens = tokens.iter().collect::<Vec<_>>();
    module_name_tokens(&tokens)
}

fn module_name_tokens(tokens: &[&Token]) -> Option<String> {
    let start = tokens
        .iter()
        .position(|token| matches!(token.kind, TokenKind::Module))?;
    let mut module = String::new();
    let mut index = start + 1;
    while index < tokens.len() {
        match &tokens[index].kind {
            TokenKind::Ident(segment) => {
                if !module.is_empty() {
                    module.push('.');
                }
                module.push_str(segment);
            }
            TokenKind::Dot => {}
            TokenKind::Semicolon => break,
            _ => break,
        }
        index += 1;
    }
    (!module.is_empty()).then_some(module)
}

fn normalize_signature(signature: &str) -> String {
    let signature = signature.trim().trim_end_matches(';').trim();
    signature.split_whitespace().collect::<Vec<_>>().join(" ")
}
