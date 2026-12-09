//! Stdio editor adapter. Document requests use the client's unsaved buffer.

mod diagnostics;
mod fixes;
mod links;
mod search;
mod views;

use crate::errors::{Error, Result};
use crate::workspace::{TextCache, Workspace};
use lsp_server::{Connection, ErrorCode, Message, Notification, Request, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, Exit, Notification as _,
    PublishDiagnostics,
};
use lsp_types::request::{
    CodeActionRequest, Completion, GotoDefinition, HoverRequest, Request as LspRequest,
    SemanticTokensFullRequest,
};
use lsp_types::{
    CodeActionKind, CompletionItem, CompletionList, CompletionParams, CompletionResponse,
    GotoDefinitionParams, GotoDefinitionResponse, Hover, HoverContents, HoverParams,
    InitializeParams, Location, MarkupContent, MarkupKind, PublishDiagnosticsParams, Range,
    SemanticTokenType, SemanticTokensResult, TextDocumentItem, TextDocumentPositionParams,
    TextDocumentSyncKind, Url,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;

struct Session {
    documents: HashMap<Url, TextDocumentItem>,
    versioned_edits: bool,
    override_dir: Option<PathBuf>,
    root: PathBuf,
    views: views::Views,
    text: TextCache,
}

struct CompletionBatch<'a> {
    cache: &'a mut TextCache,
    matches: links::Matches,
}

impl CompletionBatch<'_> {
    fn collect(
        mut self,
        ws: &Workspace,
        namespace: &str,
        context: &links::Context<'_>,
    ) -> Result<Vec<CompletionItem>> {
        ws.visit_namespace_text(namespace, self.cache, |id, title, body| {
            self.matches.push(context, id, title, body);
        })?;
        Ok(self.matches.finish())
    }
}

impl Session {
    fn open_doc(&mut self, params: Value) -> Option<(Url, i32)> {
        let doc = serde_json::from_value::<lsp_types::DidOpenTextDocumentParams>(params)
            .ok()?
            .text_document;
        let updated = (doc.uri.clone(), doc.version);
        self.documents.insert(doc.uri.clone(), doc);
        Some(updated)
    }

    fn change_doc(&mut self, params: Value) -> Option<(Url, i32)> {
        let p = serde_json::from_value::<lsp_types::DidChangeTextDocumentParams>(params).ok()?;
        let doc = p.text_document;
        let change = p.content_changes.into_iter().last()?;
        if change.range.is_some() {
            return None;
        }
        let buffer = self.documents.get_mut(&doc.uri)?;
        buffer.text = change.text;
        buffer.version = doc.version;
        Some((doc.uri, doc.version))
    }

    fn close_doc(&mut self, params: Value) -> Option<PublishDiagnosticsParams> {
        let doc = serde_json::from_value::<lsp_types::DidCloseTextDocumentParams>(params)
            .ok()?
            .text_document;
        self.documents.remove(&doc.uri)?;
        Some(PublishDiagnosticsParams::new(doc.uri, Vec::new(), None))
    }

    fn notify(&mut self, notification: Notification) -> Option<PublishDiagnosticsParams> {
        let (uri, version) = match notification.method.as_str() {
            DidOpenTextDocument::METHOD => self.open_doc(notification.params)?,
            DidChangeTextDocument::METHOD => self.change_doc(notification.params)?,
            DidCloseTextDocument::METHOD => return self.close_doc(notification.params),
            _ => return None,
        };
        let warnings = self.diagnostics(&uri).unwrap_or_else(|error| {
            eprintln!("Cannot check task links: {error}");
            Vec::new()
        });
        Some(PublishDiagnosticsParams::new(uri, warnings, Some(version)))
    }

    fn workspace(&self, uri: &Url) -> Result<Option<Workspace>> {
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
        match workspace {
            Ok(ws) => Ok(Some(ws)),
            Err(Error::Uninitialized) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn target(
        &self,
        cursor: TextDocumentPositionParams,
    ) -> Result<Option<(Workspace, String, links::Link<'_>)>> {
        let uri = &cursor.text_document.uri;
        let Some(link) = self
            .documents
            .get(uri)
            .and_then(|doc| links::link_at(&doc.text, cursor.position))
        else {
            return Ok(None);
        };
        let Some(ws) = self.workspace(uri)? else {
            return Ok(None);
        };
        let namespace = match link.namespace {
            Some(name) => name.to_owned(),
            None => ws.namespace()?,
        };
        Ok(Some((ws, namespace, link)))
    }

    fn definition(
        &mut self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let Some((ws, namespace, link)) = self.target(params.text_document_position_params)? else {
            return Ok(None);
        };
        let Some(text) = ws.task_text(&namespace, link.id)? else {
            return Ok(None);
        };
        let id = link.id;
        let uri = self.views.snapshot(id, text)?;
        Ok(Some(GotoDefinitionResponse::Scalar(Location::new(
            uri,
            Range::default(),
        ))))
    }

    fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        let Some((ws, namespace, link)) = self.target(params.text_document_position_params)? else {
            return Ok(None);
        };
        let Some((title, statuses)) = ws.task_preview(&namespace, link.id)? else {
            return Ok(None);
        };
        let status = if statuses.is_empty() {
            "unset".to_owned()
        } else {
            statuses.join(", ")
        };
        Ok(Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::PlainText,
                value: format!("{title}\nStatus: {status}"),
            }),
            range: Some(link.range),
        }))
    }

    fn complete(&mut self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let cursor = params.text_document_position;
        let uri = &cursor.text_document.uri;
        let Some(context) = self
            .documents
            .get(uri)
            .and_then(|doc| links::context(&doc.text, cursor.position))
        else {
            return Ok(None);
        };
        let Some(ws) = self.workspace(uri)? else {
            return Ok(None);
        };
        let namespace = match context.namespace {
            Some(name) => name.to_owned(),
            None => ws.namespace()?,
        };
        let items = CompletionBatch {
            cache: &mut self.text,
            matches: links::Matches::default(),
        }
        .collect(&ws, &namespace, &context)?;
        Ok(Some(CompletionResponse::List(CompletionList {
            is_incomplete: true,
            items,
        })))
    }

    fn request(&mut self, req: Request) -> Response {
        match req.method.as_str() {
            CodeActionRequest::METHOD => {
                respond::<CodeActionRequest>(req, |p| Ok(Some(self.fixes(p)?)))
            }
            GotoDefinition::METHOD => respond::<GotoDefinition>(req, |p| self.definition(p)),
            HoverRequest::METHOD => respond::<HoverRequest>(req, |p| self.hover(p)),
            Completion::METHOD => respond::<Completion>(req, |p| self.complete(p)),
            SemanticTokensFullRequest::METHOD => respond::<SemanticTokensFullRequest>(req, |p| {
                Ok(self
                    .documents
                    .get(&p.text_document.uri)
                    .map(|doc| SemanticTokensResult::Tokens(links::tokens(&doc.text))))
            }),
            _ => Response::new_err(req.id, ErrorCode::MethodNotFound as i32, req.method),
        }
    }
}

fn respond<R: LspRequest>(
    req: Request,
    run: impl FnOnce(R::Params) -> Result<R::Result>,
) -> Response {
    let params = match serde_json::from_value(req.params) {
        Ok(params) => params,
        Err(error) => {
            return Response::new_err(req.id, ErrorCode::InvalidParams as i32, error.to_string());
        }
    };
    match run(params) {
        Ok(value) => Response::new_ok(req.id, value),
        Err(error) => Response::new_err(req.id, ErrorCode::RequestFailed as i32, error.to_string()),
    }
}

fn capabilities() -> Value {
    json!({
        "positionEncoding": "utf-16",
        "textDocumentSync": {"openClose": true, "change": TextDocumentSyncKind::FULL},
        "completionProvider": {"triggerCharacters": ["[", "/"]},
        "codeActionProvider": {"codeActionKinds": [CodeActionKind::QUICKFIX]},
        "hoverProvider": true,
        "definitionProvider": true,
        "semanticTokensProvider": {
            "legend": {"tokenTypes": [SemanticTokenType::VARIABLE], "tokenModifiers": []},
            "full": true
        }
    })
}

fn init_session(
    connection: &Connection,
    override_dir: Option<PathBuf>,
    fallback: PathBuf,
) -> Result<Session> {
    let params = connection
        .initialize(capabilities())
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
    Ok(Session {
        documents: HashMap::new(),
        versioned_edits: params
            .capabilities
            .workspace
            .and_then(|ws| ws.workspace_edit)
            .and_then(|edit| edit.document_changes)
            .unwrap_or(false),
        override_dir,
        root,
        views: views::Views::default(),
        text: TextCache::default(),
    })
}

enum LoopStep {
    Continue,
    Shutdown,
}

fn handle_request(
    connection: &Connection,
    session: &mut Session,
    req: Request,
) -> Result<LoopStep> {
    if connection
        .handle_shutdown(&req)
        .map_err(|e| Error::Parse(e.to_string()))?
    {
        return Ok(LoopStep::Shutdown);
    }
    connection
        .sender
        .send(session.request(req).into())
        .map_err(|e| Error::Parse(e.to_string()))?;
    Ok(LoopStep::Continue)
}

fn handle_notification(
    connection: &Connection,
    session: &mut Session,
    note: Notification,
) -> Result<()> {
    if note.method == Exit::METHOD {
        return Err(Error::Parse("LSP exit before shutdown".into()));
    }
    let Some(report) = session.notify(note) else {
        return Ok(());
    };
    let message = Notification::new(PublishDiagnostics::METHOD.to_owned(), report);
    connection
        .sender
        .send(message.into())
        .map_err(|e| Error::Parse(e.to_string()))?;
    Ok(())
}

fn handle_message(
    connection: &Connection,
    session: &mut Session,
    message: Message,
) -> Result<LoopStep> {
    match message {
        Message::Request(req) => handle_request(connection, session, req),
        Message::Notification(note) => {
            handle_notification(connection, session, note)?;
            Ok(LoopStep::Continue)
        }
        Message::Response(_) => Ok(LoopStep::Continue),
    }
}

pub(crate) fn serve(override_dir: Option<PathBuf>, fallback: PathBuf) -> Result<()> {
    let (connection, threads) = Connection::stdio();
    let mut session = init_session(&connection, override_dir, fallback)?;
    for message in &connection.receiver {
        if let LoopStep::Shutdown = handle_message(&connection, &mut session, message)? {
            break;
        }
    }
    drop(connection);
    threads.join()?;
    Ok(())
}
