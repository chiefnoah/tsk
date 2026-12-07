use super::{Session, links};
use crate::errors::Result;
use lsp_types::{Diagnostic, DiagnosticSeverity, Url};
use std::collections::BTreeMap;

impl Session {
    pub(super) fn diagnostics(&self, uri: &Url) -> Result<Vec<Diagnostic>> {
        // Skip repository discovery until the buffer contains a complete internal link.
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for link in links::all(&self.documents[uri].text) {
            groups.entry(link.namespace).or_default().push(link);
        }
        if groups.is_empty() {
            return Ok(Vec::new());
        }
        let Some(ws) = self.workspace(uri)? else {
            return Ok(Vec::new());
        };
        let mut warnings = Vec::new();
        for (namespace, links) in groups {
            let active;
            let name = match namespace {
                Some(name) => name,
                None => {
                    active = ws.namespace()?;
                    &active
                }
            };
            let missing = ws.missing_task_ids(name, links.iter().map(|link| link.id).collect())?;
            for link in links.iter().filter(|link| missing.contains(&link.id)) {
                warnings.push(Diagnostic {
                    range: link.range,
                    severity: Some(DiagnosticSeverity::WARNING),
                    source: Some("tsk".into()),
                    message: format!("Task {name}/{} does not exist.", link.id),
                    ..Default::default()
                });
            }
        }
        warnings.sort_by_key(|warning| warning.range.start);
        Ok(warnings)
    }
}
