use lsp_types::{Position, TextDocumentContentChangeEvent, Uri};
use serde_json::{json, Value};

use super::{document::Document, features::Client, text::Source};
use opt_cells::error::Span;

#[test]
fn dsl_only_filters_other_files_sharing_the_editors_language_id() {
    let (server, client) = lsp_server::Connection::memory();
    let mut documents = std::collections::HashMap::new();
    for uri in ["file:///tmp/test.d", "file:///tmp/logic.DSL"] {
        let notification = lsp_server::Notification::new(
            "textDocument/didOpen".into(),
            json!({"textDocument": {"uri":uri, "languageId":"d", "version":1, "text":"output y; y = missing;"}}),
        );
        super::handle_notification(&server, notification, &mut documents, true).unwrap();
    }
    assert_eq!(documents.len(), 1);
    assert!(documents.contains_key("file:///tmp/logic.DSL"));
    assert_eq!(client.receiver.try_iter().count(), 1);
}

fn analyze(src: &str) -> (Document, Vec<lsp_types::Diagnostic>) {
    Document::analyze(Source::new(src.into()), 1)
}

fn parse_errors(src: &str) -> Vec<String> {
    analyze(src).1.into_iter().map(|d| d.message).collect()
}

fn query(doc: &Document, method: &str, text: &str, target: &str, params: Value) -> Value {
    let (needle, cursor) = if let Some(marker) = target.find('~') {
        (target.replace('~', ""), marker)
    } else {
        (target.to_string(), 0)
    };
    let start = text.find(&needle).unwrap();
    let offset = start + cursor;
    let uri = "file:///test.dsl".parse::<Uri>().unwrap();
    doc.query(
        method,
        &uri,
        offset,
        &params,
        &Client {
            snippets: true,
            hierarchical_symbols: true,
        },
    )
    .unwrap()
}

#[test]
fn parser_recovers_and_reports_multiple_semantic_errors() {
    let errors = parse_errors("input a; output y, z; y = a & missing; z = absent;");
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors[0].contains("undefined signal 'missing'"));
    assert!(errors[1].contains("undefined signal 'absent'"));
}

#[test]
fn syntax_recovery_keeps_following_declarations_and_assignments() {
    let errors = parse_errors("input a; output y; y = ; input b; y = a;");
    assert!(!errors.is_empty());
    assert!(errors
        .iter()
        .any(|e| e.contains("declarations must precede assignments")));
    assert_eq!(errors.len(), 2, "{errors:?}");
}

#[test]
fn indexed_drivers_detect_unassigned_reads_and_overlapping_writes() {
    let errors = parse_errors("input a; output y[3:0]; bus[0] = a; bus[3] = a; y = bus[3:1];");
    assert!(errors.iter().any(|e| e.contains("bus[1]")), "{errors:?}");
    let errors = parse_errors("input a; output y; t[3:1] = a; t[3] = a; y = t[2];");
    assert!(
        errors.iter().any(|e| e.contains("duplicate assignment")),
        "{errors:?}"
    );

    let errors = parse_errors("input a; output y; t[3:0] = a; t[2] = a; y = t[2];");
    assert!(
        errors.iter().any(|e| e.contains("duplicate assignment")),
        "{errors:?}"
    );
    let errors = parse_errors("input a; output y; t[3:0] = a; y = t[2];");
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn source_converts_utf16_and_multiple_incremental_edits() {
    let src = Source::new("// 😀 中文\r\noutput y;\r\ny = a;".into());
    let byte = src.text.find('y').unwrap();
    assert_eq!(src.offset(Position::new(1, 7)), Some(byte));
    assert_eq!(
        src.range(Span::new(byte, byte + 1)).start,
        Position::new(1, 7)
    );
    let updated = src
        .changed(vec![
            TextDocumentContentChangeEvent {
                range: Some(lsp_types::Range::new(
                    Position::new(1, 7),
                    Position::new(1, 8),
                )),
                range_length: None,
                text: "z".into(),
            },
            TextDocumentContentChangeEvent {
                range: Some(lsp_types::Range::new(
                    Position::new(2, 0),
                    Position::new(2, 1),
                )),
                range_length: None,
                text: "z".into(),
            },
        ])
        .unwrap();
    assert!(updated.text.contains("output z;\r\nz = a;"));
}

#[test]
fn comment_masking_preserves_unicode_span_and_suppresses_completion() {
    let text = "// 😀 中文\ninput a;\noutput y;\ny = a;";
    let (doc, _) = analyze(text);
    let offset = text.find("中文").unwrap() + "中文".len();
    assert!(doc.in_comment(offset));
    assert_eq!(
        doc.source
            .range(Span::new(offset - "中文".len(), offset))
            .start,
        Position::new(0, 6)
    );
    assert!(doc.symbol_at(text.rfind('a').unwrap()).is_some());
}

#[test]
fn unicode_identifier_completion_and_rename() {
    let text = "input 传感器; output 结果; 结果 = 传感器;";
    let (doc, _) = analyze(text);
    let renamed = query(
        &doc,
        "textDocument/rename",
        text,
        "传感器~",
        json!({"newName":"输入位"}),
    );
    assert_eq!(
        renamed["changes"]["file:///test.dsl"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let suggestions = query(&doc, "textDocument/completion", text, "= 传感~", json!({}));
    assert!(suggestions
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["label"] == "传感器"));
}

#[test]
fn identifiers_exclude_keywords_and_sized_literal_radix_suffix() {
    let text = "input a; output y; y = 8'hFF;";
    let (doc, _) = analyze(text);
    assert!(doc.symbol_at(text.find("'h").unwrap() + 1).is_none());
    assert!(doc.symbol_at(text.find("input").unwrap() + 2).is_none());
}

/// Decode the serialized LSP response using the legend sent to the editor.
fn highlights(text: &str, range: Option<lsp_types::Range>) -> Vec<(u32, u32, String, String)> {
    let uri = "file:///test.dsl";
    let docs = std::collections::HashMap::from([(uri.to_owned(), analyze(text).0)]);
    let method = if range.is_some() {
        "textDocument/semanticTokens/range"
    } else {
        "textDocument/semanticTokens/full"
    };
    let request = lsp_server::Request::new(
        1.into(),
        method.into(),
        json!({
            "textDocument": { "uri": uri }, "range": range
        }),
    );
    let response = super::request_response(&request, &docs, &Client::default()).unwrap();
    let tokens: lsp_types::SemanticTokens =
        serde_json::from_value(response.result.unwrap()).unwrap();
    let provider = &super::initialize_result()["capabilities"]["semanticTokensProvider"];
    assert_eq!(
        provider[if range.is_some() { "range" } else { "full" }],
        true
    );
    let legend: lsp_types::SemanticTokensLegend =
        serde_json::from_value(provider["legend"].clone()).unwrap();
    let mut line = 0;
    let mut column = 0;
    let mut result = Vec::new();
    for token in tokens.data {
        line += token.delta_line;
        column = if token.delta_line == 0 {
            column + token.delta_start
        } else {
            token.delta_start
        };
        let offset = |col| docs[uri].source.offset(Position::new(line, col)).unwrap();
        let item = &text[offset(column)..offset(column + token.length)];
        assert!(!item.is_empty() && !item.contains(['\r', '\n']));
        assert_eq!(item.encode_utf16().count(), token.length as usize);
        let mut role = legend.token_types[token.token_type as usize]
            .as_str()
            .to_owned();
        for (i, modifier) in legend.token_modifiers.iter().enumerate() {
            if token.token_modifiers_bitset & (1 << i) != 0 {
                role.push('.');
                role.push_str(modifier.as_str());
            }
        }
        result.push((line, column, item.to_owned(), role));
    }
    result
}

#[test]
fn semantic_tokens_distinguish_signals_and_preserve_compound_tokens() {
    let text = "input 数据[3:0]; output y; tmp=数据==4'hF; y=tmp;";
    let tokens = highlights(text, None);
    assert_eq!(
        tokens
            .iter()
            .map(|(_, _, s, t)| (s.as_str(), t.as_str()))
            .collect::<Vec<_>>(),
        [
            ("input", "keyword"),
            ("数据", "parameter.declaration.readonly"),
            ("3", "number"),
            (":", "operator"),
            ("0", "number"),
            ("output", "keyword"),
            ("y", "property.declaration"),
            ("tmp", "variable.declaration"),
            ("=", "operator"),
            ("数据", "parameter.readonly"),
            ("==", "operator"),
            ("4'hF", "number"),
            ("y", "property.modification"),
            ("=", "operator"),
            ("tmp", "variable"),
        ]
    );
    let doc = analyze(text).0;
    assert_eq!(
        doc.symbol_at(text.rfind("数据").unwrap()).unwrap().0,
        "数据"
    );
    assert_eq!(doc.occurrences("tmp").count(), 2);
}

#[test]
fn semantic_range_uses_document_positions_and_splits_multiline_comments() {
    let text = "// 😀\r\n/* input\r\n\r\n😀 */ input 甲;\r\noutput y;";
    let tokens = highlights(text, None);
    assert_eq!(tokens.len(), 7);
    assert_eq!(tokens[0].2, "// 😀");
    assert_eq!(tokens[1].2, "/* input");
    assert_eq!(tokens[2], (3, 0, "😀 */".into(), "comment".into()));
    assert_eq!(tokens[3], (3, 6, "input".into(), "keyword".into()));
    let range = lsp_types::Range::new(Position::new(3, 2), Position::new(3, 12));
    assert_eq!(highlights(text, Some(range)), tokens[2..4]);
    let range = lsp_types::Range::new(Position::new(3, 6), Position::new(4, 0));
    assert_eq!(highlights(text, Some(range)), tokens[3..5]);
    assert!(highlights(text, Some(lsp_types::Range::default())).is_empty());
}

#[test]
fn unfinished_statements_keep_semantic_tokens_without_highlighting_comment_contents() {
    let tokens = highlights("input a; y = a != 8'b /* hidden\noutput y;", None);
    assert_eq!(tokens.len(), 9);
    assert_eq!(tokens[4].3, "parameter.readonly");
    assert_eq!(tokens[5].2, "!=");
    assert_eq!(tokens[6].2, "8'b");
    assert_eq!(tokens[7].3, "comment");
    assert_eq!(tokens[8].3, "comment");
}

#[test]
fn rename_refuses_collisions_and_keyword_names() {
    let text = "input a, b; output y; y = a & b;";
    let (doc, _) = analyze(text);
    let uri = "file:///test.dsl".parse::<Uri>().unwrap();
    for new in ["b", "input", "bad-name", ""] {
        let result = doc.query(
            "textDocument/rename",
            &uri,
            text.find('a').unwrap(),
            &json!({"newName":new}),
            &Client::default(),
        );
        assert!(result.is_err(), "allowed rename to {new:?}");
    }
}

#[test]
fn completion_context_handles_declarations_and_literal_radices() {
    let text = "input a; output y; y = 8'b";
    let (doc, _) = analyze(text);
    let uri = "file:///test.dsl".parse::<Uri>().unwrap();
    let value = doc
        .query(
            "textDocument/completion",
            &uri,
            text.len(),
            &json!({}),
            &Client::default(),
        )
        .unwrap();
    assert!(value
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["label"] == "b"));
}

#[test]
fn diagnostics_never_convert_large_bounds_into_large_vectors() {
    let errors = parse_errors("input a; output y; t[4294967295] = a; y = t[2147483648];");
    assert!(
        errors.iter().any(|e| e.contains("out of range")),
        "{errors:?}"
    );
}

#[test]
fn dynamic_2d_read_with_extreme_row_bounds_finishes_without_scanning_the_range() {
    let errors = parse_errors(
        "input a, idx; output y; arr[0][0] = a; arr[4294967295][0] = a; y = arr[idx][0];",
    );
    assert!(errors.iter().any(|e| e.contains("arr[1][0]")), "{errors:?}");
}
