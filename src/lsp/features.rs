use chumsky::text::Char;
use lsp_types::{
    request::*, CompletionItem, CompletionItemKind, CompletionTextEdit, DocumentHighlightKind,
    InsertTextFormat, Location, TextEdit, Uri,
};
use opt_cells::error::Span;
use opt_cells::frontend::elaborate::SignalShape;
use serde_json::{json, Value};

use crate::document::{Document, Kind};

#[derive(Default)]
pub struct Client {
    pub snippets: bool,
    pub hierarchical_symbols: bool,
}

impl Document {
    pub fn outline(&self, uri: &Uri, client: &Client) -> Value {
        let mut symbols = self.symbols.iter().collect::<Vec<_>>();
        symbols.sort_by_key(|(_, symbol)| symbol.definition.start);
        Value::Array(symbols.into_iter().map(|(name, symbol)| {
            let kind = symbol.symbol_kind();
            let range = self.source.range(symbol.definition);
            if client.hierarchical_symbols {
                json!({"name": name, "kind": kind, "detail": symbol.detail(name),
                       "range": self.source.range(symbol.extent), "selectionRange": range})
            } else {
                json!({"name": name, "kind": kind, "location": Location::new(uri.clone(), range)})
            }
        }).collect())
    }

    pub fn query(
        &self,
        method: &str,
        uri: &Uri,
        offset: usize,
        params: &Value,
        client: &Client,
    ) -> Result<Value, String> {
        if method == Completion::METHOD {
            return Ok(json!(self.complete(offset, client.snippets)));
        }
        let Some((name, symbol, range)) = self.symbol_at(offset) else {
            return Ok(Value::Null);
        };
        let location = |span| Location::new(uri.clone(), self.source.range(span));
        Ok(match method {
            HoverRequest::METHOD => json!({"range": range, "contents": {
                "kind": "plaintext", "value": symbol.detail(name)
            }}),
            GotoDefinition::METHOD => json!(location(symbol.definition)),
            References::METHOD => {
                let include = params["context"]["includeDeclaration"]
                    .as_bool()
                    .unwrap_or(false);
                json!(self
                    .occurrences(name)
                    .filter(|&s| include || s != symbol.definition)
                    .map(location)
                    .collect::<Vec<_>>())
            }
            DocumentHighlightRequest::METHOD => Value::Array(
                self.occurrences(name)
                    .map(|s| {
                        let kind = if self.is_write(s) {
                            DocumentHighlightKind::WRITE
                        } else {
                            DocumentHighlightKind::READ
                        };
                        json!({"range": self.source.range(s), "kind": kind})
                    })
                    .collect(),
            ),
            PrepareRenameRequest::METHOD => json!({"range": range, "placeholder": name}),
            Rename::METHOD => {
                let new = params["newName"].as_str().ok_or("missing newName")?;
                let mut chars = new.chars();
                if !chars.next().is_some_and(|c| c.is_ident_start())
                    || !chars.all(|c| c.is_ident_continue())
                    || matches!(new, "input" | "output")
                {
                    return Err(format!("invalid signal name '{new}'"));
                }
                if name != new && self.occurrences(new).next().is_some() {
                    return Err(format!("signal name '{new}' is already in use"));
                }
                let edits = self
                    .occurrences(name)
                    .map(|s| TextEdit::new(self.source.range(s), new.into()))
                    .collect::<Vec<_>>();
                json!({"changes": { (uri.as_str()): edits }})
            }
            _ => unreachable!("only known position requests are dispatched"),
        })
    }

    fn complete(&self, offset: usize, snippets: bool) -> Vec<CompletionItem> {
        if self.in_comment(offset) {
            return Vec::new();
        }
        let code = &self.masked.code;
        let before = code[..offset].trim_end_matches(|c: char| c.is_ident_continue());
        let prefix = &code[before.len()..offset];
        let end = code.len()
            - code[offset..]
                .trim_start_matches(|c: char| c.is_ident_continue())
                .len();
        let range = self.source.range(Span::new(before.len(), end));
        let statement = before.rsplit(';').next().unwrap_or_default().trim_start();
        let rhs = statement.contains('=');
        let mut items = Vec::new();
        let mut offer = |label: &str, kind, detail: String, snippet: Option<&str>| {
            if !label.starts_with(prefix) {
                return;
            }
            let snippet = snippet.filter(|_| snippets);
            items.push(CompletionItem {
                label: label.into(),
                kind: Some(kind),
                detail: Some(detail),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(
                    range,
                    snippet.unwrap_or(label).into(),
                ))),
                insert_text_format: snippet.map(|_| InsertTextFormat::SNIPPET),
                ..Default::default()
            });
        };
        if rhs && statement.ends_with('\'') {
            for (radix, base) in [("b", "binary"), ("d", "decimal"), ("h", "hexadecimal")] {
                offer(radix, CompletionItemKind::VALUE, base.into(), None);
            }
            return items;
        }
        if (statement.is_empty() || statement == "input" || statement == "output")
            && !self
                .first_statement
                .is_some_and(|start| start < before.len())
        {
            offer(
                "input",
                CompletionItemKind::KEYWORD,
                "input a, bus[3:0];".into(),
                Some("input ${1:name};"),
            );
            offer(
                "output",
                CompletionItemKind::KEYWORD,
                "output y;".into(),
                Some("output ${1:name};"),
            );
        }
        if !rhs && !statement.is_empty() && statement != "input" && statement != "output" {
            return items;
        }
        for (name, symbol) in &self.symbols {
            if symbol.definition.start >= before.len() {
                continue;
            }
            let assigned = symbol
                .first_assignment_end
                .is_some_and(|end| end <= before.len());
            let visible = if rhs {
                symbol.kind == Kind::Input || assigned
            } else {
                symbol.kind != Kind::Input
                    && (!assigned
                        || matches!(
                            symbol.shape,
                            Some(SignalShape::Vector { .. } | SignalShape::Array2D { .. })
                        ))
            };
            if visible {
                offer(
                    name,
                    CompletionItemKind::VARIABLE,
                    symbol.detail(name),
                    None,
                );
            }
        }
        if rhs {
            for literal in ["1'b0", "1'b1"] {
                offer(literal, CompletionItemKind::VALUE, "1 bit".into(), None);
            }
        }
        items
    }
}
