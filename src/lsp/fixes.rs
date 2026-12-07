use super::{Session, links};
use crate::errors::Result;
use lsp_types::{
    CodeAction, CodeActionKind, CodeActionParams, CodeActionResponse, DocumentChanges, OneOf,
    OptionalVersionedTextDocumentIdentifier, Range, TextDocumentEdit, TextDocumentItem, TextEdit,
    WorkspaceEdit,
};

// A selection that crosses multiple links does not identify one occurrence to replace.
fn selected(text: &str, range: Range) -> Option<links::Link<'_>> {
    if range.start == range.end {
        return links::link_at(text, range.start);
    }
    let mut hits = links::all(text)
        .filter(|link| link.range.start < range.end && range.start < link.range.end);
    let link = hits.next()?;
    hits.next().is_none().then_some(link)
}

impl Session {
    pub(super) fn fixes(&self, params: CodeActionParams) -> Result<CodeActionResponse> {
        if params.context.only.is_some_and(|kinds| {
            !kinds.contains(&CodeActionKind::QUICKFIX) && !kinds.contains(&CodeActionKind::EMPTY)
        }) {
            return Ok(Vec::new());
        }
        let uri = &params.text_document.uri;
        let Some(doc) = self.documents.get(uri) else {
            return Ok(Vec::new());
        };
        let Some(link) = selected(&doc.text, params.range) else {
            return Ok(Vec::new());
        };
        let Some(ws) = self.workspace(uri)? else {
            return Ok(Vec::new());
        };
        let namespace = match link.namespace {
            Some(ns) => ns.to_owned(),
            None => ws.namespace()?,
        };
        let mut fixes = Vec::new();
        for (ns, title) in ws.link_candidates(&namespace, link.id)? {
            let target = format!("[[{ns}/{}]]", link.id);
            let label = format!("Use {target}: {title}");
            let edit = self.buffer_edit(doc, TextEdit::new(link.range, target));
            fixes.push(
                CodeAction {
                    title: label,
                    kind: Some(CodeActionKind::QUICKFIX),
                    edit: Some(edit),
                    ..Default::default()
                }
                .into(),
            );
        }
        Ok(fixes)
    }

    fn buffer_edit(&self, doc: &TextDocumentItem, edit: TextEdit) -> WorkspaceEdit {
        if self.versioned_edits {
            return WorkspaceEdit {
                document_changes: Some(DocumentChanges::Edits(vec![TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier::new(
                        doc.uri.clone(),
                        doc.version,
                    ),
                    edits: vec![OneOf::Left(edit)],
                }])),
                ..Default::default()
            };
        }
        WorkspaceEdit {
            changes: Some([(doc.uri.clone(), vec![edit])].into()),
            ..Default::default()
        }
    }
}
