use super::{Session, links};
use crate::errors::Result;
use lsp_types::{Diagnostic, DiagnosticSeverity, Url};
use std::borrow::Cow;
use std::collections::BTreeMap;

fn group_links(text: &str) -> BTreeMap<Option<&str>, Vec<links::Link<'_>>> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for link in links::all(text) {
        groups.entry(link.namespace).or_default().push(link);
    }
    groups
}

fn missing_diagnostic(name: &str, link: &links::Link<'_>) -> Diagnostic {
    Diagnostic {
        range: link.range,
        severity: Some(DiagnosticSeverity::WARNING),
        source: Some("tsk".into()),
        message: format!("Task {name}/{} does not exist.", link.id),
        ..Default::default()
    }
}

impl Session {
    pub(super) fn diagnostics(&self, uri: &Url) -> Result<Vec<Diagnostic>> {
        // Skip repository discovery until the buffer contains a complete internal link.
        let groups = group_links(&self.documents[uri].text);
        if groups.is_empty() {
            return Ok(Vec::new());
        }
        let Some(ws) = self.workspace(uri)? else {
            return Ok(Vec::new());
        };
        let mut warnings = Vec::new();
        for (namespace, links) in groups {
            let name = match namespace {
                Some(name) => Cow::Borrowed(name),
                None => Cow::Owned(ws.namespace()?),
            };
            let missing = ws.missing_task_ids(&name, links.iter().map(|link| link.id).collect())?;
            let missed = links
                .iter()
                .filter(|link| missing.contains(&link.id))
                .map(|link| missing_diagnostic(&name, link));
            warnings.extend(missed);
        }
        warnings.sort_by_key(|warning| warning.range.start);
        Ok(warnings)
    }
}
