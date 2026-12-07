//! Stdio editor adapter. Document requests use the client's unsaved buffer.

mod links;

use crate::errors::{Error, Result};
use crate::workspace::Workspace;
use lsp_server::{Connection, ErrorCode, Message, Notification, Request, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, Exit, Notification as _,
};
use lsp_types::request::{Completion, Request as LspRequest, SemanticTokensFullRequest};
use lsp_types::{
    CompletionList, CompletionParams, CompletionResponse, InitializeParams, SemanticTokenType,
    SemanticTokensResult, TextDocumentSyncKind, Url,
};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;

struct Session {
    documents: HashMap<Url, String>,
    override_dir: Option<PathBuf>,
    root: PathBuf,
}

impl Session {
    fn notify(&mut self, notification: Notification) {
        match notification.method.as_str() {
            DidOpenTextDocument::METHOD => {
                if let Ok(p) = serde_json::from_value::<lsp_types::DidOpenTextDocumentParams>(
                    notification.params,
                ) {
                    self.documents
                        .insert(p.text_document.uri, p.text_document.text);
                }
            }
            DidChangeTextDocument::METHOD => {
                if let Ok(p) = serde_json::from_value::<lsp_types::DidChangeTextDocumentParams>(
                    notification.params,
                ) && let Some(buffer) = self.documents.get_mut(&p.text_document.uri)
                    && let Some(change) = p.content_changes.into_iter().last()
                    && change.range.is_none()
                {
                    *buffer = change.text;
                }
            }
            DidCloseTextDocument::METHOD => {
                if let Ok(p) = serde_json::from_value::<lsp_types::DidCloseTextDocumentParams>(
                    notification.params,
                ) {
                    self.documents.remove(&p.text_document.uri);
                }
            }
            _ => {}
        }
    }

    fn complete(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let cursor = params.text_document_position;
        let uri = &cursor.text_document.uri;
        let Some(context) = self
            .documents
            .get(uri)
            .and_then(|s| links::context(s, cursor.position))
        else {
            return Ok(None);
        };
        // A task editor can use a temporary file outside the repository.
        let workspace = if let Some(dir) = &self.override_dir {
            Workspace::discover(dir.clone())
        } else {
            uri.to_file_path()
                .ok()
                .and_then(|p| Workspace::discover(p.parent()?.to_owned()).ok())
                .map(Ok)
                .unwrap_or_else(|| Workspace::discover(self.root.clone()))
        };
        let ws = match workspace {
            Ok(ws) => ws,
            Err(Error::Uninitialized) => return Ok(None),
            Err(e) => return Err(e),
        };
        let namespace = match context.namespace {
            Some(name) => name.to_owned(),
            None => ws.namespace()?,
        };
        let items = ws
            .list_namespace_tasks(&namespace)?
            .into_iter()
            .filter_map(|row| context.item(row.id, row.title))
            .collect();
        // Requery as the prefix grows: the client can match by title as well as ID.
        Ok(Some(CompletionResponse::List(CompletionList {
            is_incomplete: true,
            items,
        })))
    }

    fn request(&self, req: Request) -> Response {
        match req.method.as_str() {
            Completion::METHOD => respond::<Completion>(req, |p| self.complete(p)),
            SemanticTokensFullRequest::METHOD => respond::<SemanticTokensFullRequest>(req, |p| {
                Ok(self
                    .documents
                    .get(&p.text_document.uri)
                    .map(|s| SemanticTokensResult::Tokens(links::tokens(s))))
            }),
            _ => Response::new_err(req.id, ErrorCode::MethodNotFound as i32, req.method),
        }
    }
}

fn respond<R: LspRequest>(
    req: Request,
    run: impl FnOnce(R::Params) -> Result<R::Result>,
) -> Response {
    match serde_json::from_value(req.params) {
        Ok(params) => match run(params) {
            Ok(value) => Response::new_ok(req.id, value),
            Err(error) => {
                Response::new_err(req.id, ErrorCode::RequestFailed as i32, error.to_string())
            }
        },
        Err(error) => Response::new_err(req.id, ErrorCode::InvalidParams as i32, error.to_string()),
    }
}

pub(crate) fn serve(override_dir: Option<PathBuf>, fallback: PathBuf) -> Result<()> {
    let (connection, threads) = Connection::stdio();
    let params = connection
        .initialize(json!({
            "positionEncoding": "utf-16",
            "textDocumentSync": {"openClose": true, "change": TextDocumentSyncKind::FULL},
            "completionProvider": {"triggerCharacters": ["[", "/"]},
            "semanticTokensProvider": {
                "legend": {"tokenTypes": [SemanticTokenType::VARIABLE], "tokenModifiers": []},
                "full": true
            }
        }))
        .map_err(|e| Error::Parse(e.to_string()))?;
    let params: InitializeParams =
        serde_json::from_value(params).map_err(|e| Error::Parse(e.to_string()))?;
    #[allow(deprecated)] // Older clients send rootUri rather than workspaceFolders.
    let root = params
        .workspace_folders
        .into_iter()
        .flatten()
        .find_map(|f| f.uri.to_file_path().ok())
        .or_else(|| params.root_uri?.to_file_path().ok())
        .unwrap_or(fallback);
    let mut session = Session {
        documents: HashMap::new(),
        override_dir,
        root,
    };
    for message in &connection.receiver {
        match message {
            Message::Request(req) => {
                if connection
                    .handle_shutdown(&req)
                    .map_err(|e| Error::Parse(e.to_string()))?
                {
                    break;
                }
                connection
                    .sender
                    .send(session.request(req).into())
                    .map_err(|e| Error::Parse(e.to_string()))?;
            }
            Message::Notification(n) if n.method == Exit::METHOD => {
                return Err(Error::Parse("LSP exit before shutdown".into()));
            }
            Message::Notification(n) => session.notify(n),
            Message::Response(_) => {}
        }
    }
    drop(connection);
    threads.join()?;
    Ok(())
}
