//! Share one tolerant token stream between navigation and semantic highlighting.
use chumsky::text::Char;
use lsp_types::{Position, Range, SemanticToken, SemanticTokens};
use opt_cells::{error::Span, frontend::parser::MaskedSource};
use serde_json::{json, Value};

use crate::document::{Document, Kind};

// Discriminants and bit positions follow the order advertised in the legend.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Category {
    Keyword,
    Comment,
    Number,
    Operator,
    Variable,
    Parameter,
    Property,
}

const DECLARATION: u32 = 1;
const READONLY: u32 = 1 << 1;
const MODIFICATION: u32 = 1 << 2;

pub fn legend() -> Value {
    json!({
        "tokenTypes": ["keyword", "comment", "number", "operator", "variable", "parameter", "property"],
        "tokenModifiers": ["declaration", "readonly", "modification"]
    })
}

pub struct Token {
    pub span: Span,
    category: Category,
}

impl Token {
    pub fn is_identifier(&self) -> bool {
        self.category == Category::Variable
    }
}

/// Keep sized literals intact and recognize keywords only in declaration position.
pub fn tokenize(masked: &MaskedSource) -> Vec<Token> {
    let code = &masked.code;
    let mut tokens = Vec::new();
    let mut comments = masked.comments.iter().peekable();
    let mut chars = code.char_indices().peekable();
    let mut statement_start = true;
    while let Some((start, ch)) = chars.next() {
        // The parser replaced every comment byte with whitespace at the same offset.
        if let Some(&span) = comments.next_if(|s| s.start == start) {
            tokens.push(Token {
                span,
                category: Category::Comment,
            });
        }
        if ch.is_whitespace() {
            continue;
        }
        let category = if ch.is_ident_start() || ch.is_ascii_digit() {
            let number = ch.is_ascii_digit();
            while chars
                .next_if(|(_, c)| c.is_ident_continue() || (number && *c == '\''))
                .is_some()
            {}
            let end = chars.peek().map_or(code.len(), |&(i, _)| i);
            if number {
                Category::Number
            } else if statement_start
                && matches!(&code[start..end], "input" | "output")
                && !code[end..].trim_start().starts_with(['=', '['])
            {
                Category::Keyword
            } else {
                Category::Variable
            }
        } else if "!~&|^=<>?+*:-".contains(ch) {
            if matches!(ch, '!' | '=' | '<' | '>') {
                chars.next_if(|&(_, c)| c == '=');
            }
            Category::Operator
        } else {
            statement_start = ch == ';';
            continue;
        };
        let end = chars.peek().map_or(code.len(), |&(i, _)| i);
        tokens.push(Token {
            span: Span::new(start, end),
            category,
        });
        statement_start = false;
    }
    tokens
}

impl Document {
    fn classify(&self, token: &Token) -> (Category, u32) {
        if !token.is_identifier() {
            return (token.category, 0);
        }
        let name = &self.source.text[token.span.as_range()];
        let Some(symbol) = self.symbols.get(name) else {
            return (Category::Variable, 0);
        };
        let (category, mut modifiers) = match symbol.kind {
            Kind::Input => (Category::Parameter, READONLY),
            Kind::Output => (Category::Property, 0),
            Kind::Intermediate => (Category::Variable, 0),
        };
        if token.span == symbol.definition {
            modifiers |= DECLARATION;
        } else if self.is_write(token.span) {
            modifiers |= MODIFICATION;
        }
        (category, modifiers)
    }

    pub fn semantic_tokens(&self, range: Option<Range>) -> SemanticTokens {
        let mut result = SemanticTokens::default();
        let range = range.unwrap_or(Range::new(Position::default(), Position::new(u32::MAX, 0)));
        let Some(start) = self.source.line_span(range.start.line as usize) else {
            return result;
        };
        if range.start >= range.end {
            return result;
        }
        let text = &self.source.text;
        let mut previous = Position::default();
        let mut first = self.tokens.partition_point(|t| t.span.end <= start.start);
        for line in range.start.line..=range.end.line {
            let Some(bounds) = self.source.line_span(line as usize) else {
                break;
            };
            // Count UTF-16 units once per line. Split block comments at line breaks.
            let mut byte = bounds.start;
            let mut col = 0;
            for token in &self.tokens[first..] {
                if token.span.start >= bounds.end {
                    break;
                }
                if token.span.end <= bounds.end {
                    first += 1;
                }
                let start = token.span.start.max(bounds.start);
                let end = token.span.end.min(bounds.end);
                if start >= end {
                    continue;
                }
                col += text[byte..start].encode_utf16().count() as u32;
                let length = text[start..end].encode_utf16().count() as u32;
                let pos = Position::new(line, col);
                if pos < range.end && Position::new(line, col + length) > range.start {
                    let (category, modifiers) = self.classify(token);
                    result.data.push(SemanticToken {
                        delta_line: line - previous.line,
                        delta_start: if line == previous.line {
                            col - previous.character
                        } else {
                            col
                        },
                        length,
                        token_type: category as u32,
                        token_modifiers_bitset: modifiers,
                    });
                    previous = pos;
                }
                byte = end;
                col += length;
            }
        }
        result
    }
}
