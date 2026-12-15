use std::collections::HashMap;
use std::str::FromStr;

use lsp_server::{Connection, Message, Notification, Request, Response};
use lsp_types::Uri;
use serde_json::{json, Value};

mod document;
mod features;
mod semantic;
#[cfg(test)]
mod tests;
mod text;

use document::Document;
use features::Client;
use text::Source;

fn main() {
    if let Err(error) = run() {
        eprintln!("opt-cells-lsp: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // Some clients (e.g. Winc) share one language ID across several extensions.
    let dsl_only = std::env::args_os().any(|arg| arg == "--dsl-only");
    let (connection, io_threads) = Connection::stdio();
    let (initialize_id, initialize_params) = connection.initialize_start()?;
    let client = client_capabilities(&initialize_params);
    connection.initialize_finish(initialize_id, initialize_result())?;

    let mut documents: HashMap<String, Document> = HashMap::new();
    for message in &connection.receiver {
        match message {
            Message::Request(request) => {
                if connection.handle_shutdown(&request)? {
                    break;
                }
                if let Some(response) = request_response(&request, &documents, &client) {
                    connection.sender.send(response.into())?;
                }
            }
            Message::Notification(notification) => {
                if notification.method == "exit" {
                    break;
                }
                handle_notification(&connection, notification, &mut documents, dsl_only)?;
            }
            Message::Response(_) => {}
        }
    }
    // The writer waits for the last sender to close before it can exit.
    drop(connection);
    io_threads.join()?;
    Ok(())
}

fn initialize_result() -> Value {
    json!({
        "capabilities": {
            "textDocumentSync": {"openClose": true, "change": 2},
            "completionProvider": {"triggerCharacters": ["'", "[", " "]},
            "hoverProvider": true,
            "definitionProvider": true,
            "referencesProvider": true,
            "documentHighlightProvider": true,
            "semanticTokensProvider": {
                "legend": semantic::legend(),
                "full": true,
                "range": true
            },
            "documentSymbolProvider": true,
            "renameProvider": {"prepareProvider": true}
        },
        "serverInfo": {"name": "opt-cells-lsp", "version": env!("CARGO_PKG_VERSION")}
    })
}

fn client_capabilities(params: &Value) -> Client {
    Client {
        snippets: params["capabilities"]["textDocument"]["completion"]["completionItem"]
            ["snippetSupport"]
            .as_bool()
            .unwrap_or(false),
        hierarchical_symbols: params["capabilities"]["textDocument"]["documentSymbol"]
            ["hierarchicalDocumentSymbolSupport"]
            .as_bool()
            .unwrap_or(false),
    }
}

fn request_response(
    request: &Request,
    documents: &HashMap<String, Document>,
    client: &Client,
) -> Option<Response> {
    let supported = [
        "textDocument/completion",
        "textDocument/hover",
        "textDocument/definition",
        "textDocument/references",
        "textDocument/documentHighlight",
        "textDocument/semanticTokens/full",
        "textDocument/semanticTokens/range",
        "textDocument/documentSymbol",
        "textDocument/prepareRename",
        "textDocument/rename",
    ];
    if !supported.contains(&request.method.as_str()) {
        return Some(Response::new_err(
            request.id.clone(),
            -32601,
            format!("method '{}' is not supported", request.method),
        ));
    }
    let params = &request.params;
    let uri = params["textDocument"]["uri"]
        .as_str()
        .and_then(|s| Uri::from_str(s).ok());
    let Some(uri) = uri else {
        return Some(Response::new_err(
            request.id.clone(),
            -32602,
            "missing or invalid textDocument.uri".into(),
        ));
    };
    let key = uri.as_str().to_owned();
    let Some(document) = documents.get(&key) else {
        return Some(Response::new_ok(request.id.clone(), Value::Null));
    };
    let result = if request.method == "textDocument/documentSymbol" {
        Ok(document.outline(&uri, client))
    } else if request.method == "textDocument/semanticTokens/full" {
        Ok(json!(document.semantic_tokens(None)))
    } else if request.method == "textDocument/semanticTokens/range" {
        serde_json::from_value(params["range"].clone())
            .map(|range| json!(document.semantic_tokens(Some(range))))
            .map_err(|_| "missing or invalid range".to_owned())
    } else {
        let position = serde_json::from_value(params["position"].clone()).ok();
        let Some(position) = position else {
            return Some(Response::new_err(
                request.id.clone(),
                -32602,
                "missing position".into(),
            ));
        };
        let offset = document
            .source
            .offset(position)
            .unwrap_or(document.source.text.len());
        document.query(&request.method, &uri, offset, params, client)
    };
    Some(match result {
        Ok(result) => Response::new_ok(request.id.clone(), result),
        Err(message) => Response::new_err(request.id.clone(), -32602, message),
    })
}

fn handle_notification(
    connection: &Connection,
    notification: Notification,
    documents: &mut HashMap<String, Document>,
    dsl_only: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match notification.method.as_str() {
        "textDocument/didOpen" => {
            let uri = notification.params["textDocument"]["uri"]
                .as_str()
                .ok_or("missing uri")?;
            if dsl_only && !is_dsl_uri(uri) {
                return Ok(());
            }
            let text = notification.params["textDocument"]["text"]
                .as_str()
                .ok_or("missing text")?;
            let version = notification.params["textDocument"]["version"]
                .as_i64()
                .unwrap_or(0) as i32;
            publish(
                connection,
                uri,
                Document::analyze(Source::new(text.into()), version),
                documents,
            )?;
        }
        "textDocument/didChange" => {
            let uri = notification.params["textDocument"]["uri"]
                .as_str()
                .ok_or("missing uri")?;
            let Some(previous) = documents.get(uri) else {
                return Ok(());
            };
            let changes = notification.params["contentChanges"]
                .as_array()
                .ok_or("missing contentChanges")?;
            let current = Source::new(previous.source.text.clone());
            let mut parsed = Vec::new();
            for change in changes {
                let text = change["text"]
                    .as_str()
                    .ok_or("missing change text")?
                    .to_owned();
                let range = if change.get("range").is_some() {
                    Some(serde_json::from_value(change["range"].clone())?)
                } else {
                    None
                };
                parsed.push(lsp_types::TextDocumentContentChangeEvent {
                    range,
                    range_length: None,
                    text,
                });
            }
            let Some(source) = current.changed(parsed) else {
                return Ok(());
            };
            let version = notification.params["textDocument"]["version"]
                .as_i64()
                .unwrap_or(previous.version as i64) as i32;
            publish(
                connection,
                uri,
                Document::analyze(source, version),
                documents,
            )?;
        }
        "textDocument/didClose" => {
            if let Some(uri) = notification.params["textDocument"]["uri"].as_str() {
                if documents.remove(uri).is_none() {
                    return Ok(());
                }
                connection.sender.send(
                    Notification {
                        method: "textDocument/publishDiagnostics".into(),
                        params: json!({"uri": uri, "diagnostics": []}),
                    }
                    .into(),
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn is_dsl_uri(uri: &str) -> bool {
    uri.parse::<Uri>().is_ok_and(|uri| {
        uri.path()
            .as_str()
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("dsl"))
    })
}

fn publish(
    connection: &Connection,
    uri: &str,
    analyzed: (Document, Vec<lsp_types::Diagnostic>),
    documents: &mut HashMap<String, Document>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (document, diagnostics) = analyzed;
    let version = document.version;
    documents.insert(uri.to_owned(), document);
    connection.sender.send(
        Notification {
            method: "textDocument/publishDiagnostics".into(),
            params: json!({"uri": uri, "version": version, "diagnostics": diagnostics}),
        }
        .into(),
    )?;
    Ok(())
}
