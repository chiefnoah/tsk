//! User property mutations: validate, run the pre-hook, reload, save, then run the post-hook.

use super::{TaskIdentifier, Workspace};
use crate::errors::{Error, Result};
use crate::hooks::{self, HookPhase, PropContext, PropOp};
use crate::properties;
use std::collections::BTreeMap;

impl Workspace {
    fn ensure_user_property_mutable(key: &str) -> Result<()> {
        if properties::is_protected(key) {
            return Err(Error::Parse(format!(
                "Property '{key}' is managed by tsk and cannot be edited with `tsk prop`"
            )));
        }
        Ok(())
    }

    fn run_prop_hook(&self, ctx: PropContext) -> Result<()> {
        let spec = hooks::build_prop_spec(&self.git_dir, &ctx);
        self.run_hook(spec)
    }

    // Apply the same mutation to the proposal and the task after pre-hook edits.
    fn mutate_property(
        &self,
        identifier: TaskIdentifier,
        key: &str,
        op: PropOp,
        apply: impl Fn(&mut BTreeMap<String, Vec<String>>),
    ) -> Result<()> {
        Self::ensure_user_property_mutable(key)?;
        let initial = self.task(identifier)?;
        let id = initial.id;
        let stable = initial.stable;
        let old_values = initial.attributes.get(key).cloned().unwrap_or_default();
        let new_values = proposed_values(initial.attributes, key, &apply);
        let context = |phase, new_values| -> Result<PropContext> {
            Ok(PropContext {
                phase,
                op,
                key: key.to_string(),
                queue: self.queue()?,
                namespace: self.namespace()?,
                task_id: id.to_string(),
                stable_id: stable.clone(),
                old_values: old_values.clone(),
                new_values,
            })
        };
        self.with_pre_rollback(|| self.run_prop_hook(context(HookPhase::Pre, new_values)?))?;

        // Reload so child `tsk` edits persist, even when the mutation is a no-op.
        let mut task = self.task(TaskIdentifier::Id(id))?;
        apply(&mut task.attributes);
        let final_values = task.attributes.get(key).cloned().unwrap_or_default();
        self.save_task(&task)?;
        self.run_prop_hook(context(HookPhase::Post, final_values)?)
    }

    /// Append the value only if absent. Hooks still run for an existing value.
    pub fn add_property_value(
        &self,
        identifier: TaskIdentifier,
        key: &str,
        value: &str,
    ) -> Result<()> {
        self.mutate_property(identifier, key, PropOp::Add, |attributes| {
            let entry = attributes.entry(key.to_string()).or_default();
            if !entry.iter().any(|v| v == value) {
                entry.push(value.to_string());
            }
        })
    }

    /// Replace the value list in the supplied order, including duplicates.
    pub fn set_property(
        &self,
        identifier: TaskIdentifier,
        key: &str,
        values: Vec<String>,
    ) -> Result<()> {
        self.mutate_property(identifier, key, PropOp::Set, |attributes| {
            if values.is_empty() {
                attributes.remove(key);
                return;
            }
            attributes.insert(key.to_string(), values.clone());
        })
    }

    /// Remove every occurrence of the value, or the whole property if no value is supplied.
    pub fn unset_property(
        &self,
        identifier: TaskIdentifier,
        key: &str,
        value: Option<&str>,
    ) -> Result<()> {
        self.mutate_property(identifier, key, PropOp::Unset, |attributes| {
            let Some(value) = value else {
                attributes.remove(key);
                return;
            };
            let Some(values) = attributes.get_mut(key) else {
                return;
            };
            values.retain(|v| v != value);
            if values.is_empty() {
                attributes.remove(key);
            }
        })
    }
}

fn proposed_values(
    mut attributes: BTreeMap<String, Vec<String>>,
    key: &str,
    apply: impl Fn(&mut BTreeMap<String, Vec<String>>),
) -> Vec<String> {
    apply(&mut attributes);
    attributes.remove(key).unwrap_or_default()
}
