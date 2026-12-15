use std::collections::{BTreeMap, HashSet};

use lsp_types::{Diagnostic, DiagnosticSeverity, Range, SymbolKind};
use opt_cells::error::Span;
use opt_cells::frontend::{
    ast::Decl,
    elaborate::{check_program, SignalShape},
    parser::{mask_comments, parse_recovering, MaskedSource},
};

use crate::semantic::{tokenize, Token};
use crate::text::Source;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Input,
    Output,
    Intermediate,
}

pub struct Symbol {
    pub kind: Kind,
    pub definition: Span,
    pub extent: Span,
    pub shape: Option<SignalShape>,
    pub first_assignment_end: Option<usize>,
}

impl Symbol {
    pub fn detail(&self, name: &str) -> String {
        let kind = match self.kind {
            Kind::Input => "input",
            Kind::Output => "output",
            Kind::Intermediate => "intermediate",
        };
        let width = match self.shape {
            Some(SignalShape::Bit) => " (1 bit)".to_string(),
            Some(SignalShape::Vector { hi, lo }) => {
                format!("[{hi}:{lo}] ({} bits)", u64::from(hi.abs_diff(lo)) + 1)
            }
            Some(SignalShape::Array2D {
                row_hi,
                row_lo,
                bit_hi,
                bit_lo,
            }) => {
                format!("[{row_hi}:{row_lo}][{bit_hi}:{bit_lo}] (2D array)")
            }
            None => String::new(),
        };
        format!("{kind} {name}{width}")
    }

    pub fn symbol_kind(&self) -> SymbolKind {
        match self.shape {
            Some(SignalShape::Array2D { .. }) => SymbolKind::ARRAY,
            _ => SymbolKind::VARIABLE,
        }
    }
}

pub struct Document {
    pub version: i32,
    pub source: Source,
    pub masked: MaskedSource,
    pub symbols: BTreeMap<String, Symbol>,
    pub first_statement: Option<usize>,
    pub tokens: Vec<Token>,
    writes: HashSet<usize>,
}

impl Document {
    pub fn analyze(source: Source, version: i32) -> (Self, Vec<Diagnostic>) {
        let masked = mask_comments(&source.text);
        let (program, mut errors) = parse_recovering(&masked.code);
        if let Some(span) = masked.unterminated {
            errors.push((span, "unterminated block comment".into()));
        }
        let check = check_program(&program);
        errors.extend(check.errors);
        errors.sort_by_key(|(span, _)| span.start);
        let diagnostics = errors
            .into_iter()
            .map(|(span, message)| {
                // Declaration and expression spans can include trailing padding.
                let end = span.start + masked.code[span.as_range()].trim_end().len();
                Diagnostic {
                    range: source.range(Span::new(span.start, end)),
                    severity: Some(DiagnosticSeverity::ERROR),
                    source: Some("opt-cells".into()),
                    message,
                    ..Default::default()
                }
            })
            .collect();

        let mut symbols = BTreeMap::new();
        let mut writes = HashSet::new();
        for d in &program.decls {
            let (name, span, kind) = match d {
                Decl::Input { name, span, .. } => (name, *span, Kind::Input),
                Decl::Output { name, span, .. } => (name, *span, Kind::Output),
            };
            let definition = Span::new(span.start, span.start + name.len());
            writes.insert(definition.start);
            symbols.entry(name.clone()).or_insert(Symbol {
                kind,
                definition,
                extent: Span::new(
                    span.start,
                    span.start + masked.code[span.as_range()].trim_end().len(),
                ),
                shape: check.shapes.get(name).copied(),
                first_assignment_end: None,
            });
        }
        for stmt in &program.stmts {
            let name = &stmt.lhs.name;
            let start = stmt.lhs.span.start;
            writes.insert(start);
            let symbol = symbols.entry(name.clone()).or_insert_with(|| Symbol {
                kind: Kind::Intermediate,
                definition: Span::new(start, start + name.len()),
                extent: stmt.span,
                shape: check.shapes.get(name).copied(),
                first_assignment_end: None,
            });
            symbol.first_assignment_end.get_or_insert(stmt.span.end);
        }
        let tokens = tokenize(&masked);
        let doc = Self {
            version,
            source,
            masked,
            symbols,
            tokens,
            writes,
            first_statement: program.stmts.first().map(|s| s.span.start),
        };
        (doc, diagnostics)
    }

    pub fn in_comment(&self, offset: usize) -> bool {
        self.masked.comments.iter().any(|span| {
            span.start <= offset
                && (offset < span.end
                    || (offset == span.end && self.source.text[span.as_range()].starts_with("//"))
                    || self
                        .masked
                        .unterminated
                        .is_some_and(|s| s.start == span.start && offset == span.end))
        })
    }

    pub fn symbol_at(&self, offset: usize) -> Option<(&str, &Symbol, Range)> {
        let i = self.tokens.partition_point(|t| t.span.end < offset);
        // At a boundary such as '=a', consider both tokens touching the cursor.
        let span = self.tokens[i..]
            .iter()
            .take_while(|t| t.span.start <= offset)
            .find(|t| t.is_identifier())?
            .span;
        let name = &self.masked.code[span.as_range()];
        Some((name, self.symbols.get(name)?, self.source.range(span)))
    }

    pub fn occurrences<'a>(&'a self, name: &'a str) -> impl Iterator<Item = Span> + 'a {
        self.tokens
            .iter()
            .filter(|t| t.is_identifier())
            .map(|t| t.span)
            .filter(move |s| &self.masked.code[s.as_range()] == name)
    }

    pub fn is_write(&self, span: Span) -> bool {
        self.writes.contains(&span.start)
    }
}
