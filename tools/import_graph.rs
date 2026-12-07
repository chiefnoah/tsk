//! Generate the repository's syntax-level graph, not a compiler call graph.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::{env, fs};

use syn::visit::{self, Visit};
use syn::{Attribute, Item, Meta, UseTree};

const LIB: &str = "tsk_cli";
const SNAPSHOT: &str = "docs/imports.txt";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Modules = BTreeMap<String, Paths>;
type Edges = BTreeMap<String, BTreeSet<String>>;

fn test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("cfg")
            && matches!(a.parse_args::<Meta>(), Ok(Meta::Path(p)) if p.is_ident("test"))
    })
}

#[derive(Default)]
struct Paths(BTreeSet<String>);

impl Paths {
    // Flatten grouped imports and record the original target of a rename.
    fn import(&mut self, prefix: &str, tree: &UseTree) {
        let name = match tree {
            UseTree::Path(p) => return self.import(&format!("{prefix}{}::", p.ident), &p.tree),
            UseTree::Group(g) => {
                for item in &g.items {
                    self.import(prefix, item);
                }
                return;
            }
            UseTree::Name(n) => n.ident.to_string(),
            UseTree::Rename(r) => r.ident.to_string(),
            UseTree::Glob(_) => "self".into(),
        };
        let target = if name == "self" {
            prefix.trim_end_matches("::").to_owned()
        } else {
            format!("{prefix}{name}")
        };
        self.0.insert(target);
    }
}

impl<'ast> Visit<'ast> for Paths {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if !test_only(&item.attrs) {
            self.import("", &item.tree);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if !test_only(&item.attrs) {
            visit::visit_item_fn(self, item);
        }
    }

    fn visit_item_mod(&mut self, _: &'ast syn::ItemMod) {
        // Each module gets its own node. A declaration alone is not an import.
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path.segments.len() > 1 {
            self.0.insert(
                path.segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect::<Vec<_>>()
                    .join("::"),
            );
        }
        visit::visit_path(self, path);
    }
}

fn parse_file(file: &Path) -> Result<Vec<Item>> {
    let ast = syn::parse_file(&fs::read_to_string(file)?)
        .map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(if test_only(&ast.attrs) {
        Vec::new()
    } else {
        ast.items
    })
}

fn collect(name: &str, dir: &Path, items: Vec<Item>, modules: &mut Modules) -> Result<()> {
    let mut paths = Paths::default();
    for item in items {
        let Item::Mod(child) = item else {
            paths.visit_item(&item);
            continue;
        };
        if test_only(&child.attrs) {
            continue;
        }
        if child.attrs.iter().any(|a| a.path().is_ident("path")) {
            return Err(format!("nonstandard module path for {name}::{}", child.ident).into());
        }
        let base = dir.join(child.ident.to_string());
        let contents = match child.content {
            Some((_, inline)) => inline,
            None if base.with_extension("rs").is_file() => parse_file(&base.with_extension("rs"))?,
            None => parse_file(&base.join("mod.rs"))?,
        };
        collect(
            &format!("{name}::{}", child.ident),
            &base,
            contents,
            modules,
        )?;
    }
    modules.insert(name.to_owned(), paths);
    Ok(())
}

// Attribute an item path to its deepest declared module. Skip external names.
fn owner(from: &str, path: &str, modules: &Modules) -> Option<String> {
    let mut parts = path.split("::").peekable();
    let first = parts.next()?;
    let root = if from.starts_with("bin:") {
        from.split("::").next()?
    } else {
        LIB
    };
    let mut base = match first {
        "crate" => root.to_owned(),
        "self" => from.to_owned(),
        "super" => {
            let mut parent = from.rsplit_once("::")?.0;
            while parts.next_if_eq(&"super").is_some() {
                parent = parent.rsplit_once("::")?.0;
            }
            parent.to_owned()
        }
        LIB => LIB.to_owned(),
        _ => {
            let local = format!("{from}::{first}");
            modules.contains_key(&local).then_some(local)?
        }
    };
    for part in parts {
        let next = format!("{base}::{part}");
        if !modules.contains_key(&next) {
            break;
        }
        base = next;
    }
    (base != from).then_some(base)
}

fn local_edges(src: &Path) -> Result<Edges> {
    let mut modules = Modules::new();
    collect(LIB, src, parse_file(&src.join("lib.rs"))?, &mut modules)?;
    if src.join("main.rs").is_file() {
        collect(
            concat!("bin:", env!("CARGO_PKG_NAME")),
            src,
            parse_file(&src.join("main.rs"))?,
            &mut modules,
        )?;
    }
    for entry in fs::read_dir(src.join("bin"))? {
        let path = entry?.path();
        let file = if path.is_dir() {
            path.join("main.rs")
        } else {
            path.clone()
        };
        if file.extension().is_none_or(|ext| ext != "rs") || !file.is_file() {
            continue;
        }
        let stem = path
            .file_stem()
            .ok_or("missing binary name")?
            .to_string_lossy();
        collect(
            &format!("bin:{stem}"),
            file.parent().unwrap(),
            parse_file(&file)?,
            &mut modules,
        )?;
    }
    let mut edges = Edges::new();
    for (name, paths) in &modules {
        let deps = paths
            .0
            .iter()
            .filter_map(|p| owner(name, p, &modules))
            .collect();
        edges.insert(name.clone(), deps);
    }
    Ok(edges)
}

fn graph(src: &Path) -> Result<String> {
    let mut out = String::from(
        "# Generated by cargo run --locked --example import_graph. A -> B means A names B in source.\n",
    );
    for (name, deps) in local_edges(src)? {
        write!(out, "{name} ->")?;
        for dep in deps {
            write!(out, " {dep}")?;
        }
        out.push('\n');
    }
    Ok(out)
}

fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = graph(&root.join("src"))?;
    match env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => print!("{output}"),
        [flag] if flag == "--check" => {
            if fs::read_to_string(root.join(SNAPSHOT))? != output {
                return Err(format!("stale {SNAPSHOT}; regenerate with cargo run --locked --quiet --example import_graph > {SNAPSHOT}").into());
            }
        }
        _ => return Err("usage: import_graph [--check]".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_no_path(edges: &Edges, source: &str, forbidden: &[&str]) {
        let mut pending = vec![source];
        let mut visited = BTreeSet::new();
        while let Some(module) = pending.pop() {
            if visited.insert(module) {
                for dependency in &edges[module] {
                    assert!(
                        !forbidden.contains(&dependency.as_str()),
                        "{source} reaches {dependency} through {module}"
                    );
                    pending.push(dependency);
                }
            }
        }
    }

    #[test]
    fn local_imports_are_acyclic() -> Result<()> {
        let edges = local_edges(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"))?;
        for module in edges.keys() {
            assert_no_path(&edges, module, &[module]);
        }
        Ok(())
    }

    #[test]
    fn workspace_does_not_import_inbox() -> Result<()> {
        let edges = local_edges(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"))?;
        assert_no_path(&edges, "tsk_cli::workspace", &["tsk_cli::workspace::inbox"]);
        Ok(())
    }

    #[test]
    fn repair_does_not_import_workspace() -> Result<()> {
        let edges = local_edges(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"))?;
        assert_no_path(
            &edges,
            "tsk_cli::workspace::repair",
            &["tsk_cli::workspace"],
        );
        Ok(())
    }

    #[test]
    fn cli_imports_are_one_way() -> Result<()> {
        const SCHEMA: &str = "tsk_cli::cli";
        const DISPATCH: &str = "tsk_cli::cli::dispatch";
        const HANDLERS: &str = "tsk_cli::commands";
        const MCP: &str = "tsk_cli::cli::mcp";
        let edges = local_edges(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"))?;
        for adapter in [DISPATCH, HANDLERS, MCP] {
            assert!(
                edges[adapter].contains(SCHEMA),
                "{adapter} must import the schema"
            );
        }

        assert_no_path(&edges, SCHEMA, &[DISPATCH, HANDLERS, MCP]);
        Ok(())
    }

    #[test]
    fn follows_source_not_module_ownership() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path();
        fs::create_dir(src.join("bin"))?;
        fs::write(src.join("bin/client.rs"), "fn main() { tsk_cli::run() }")?;
        fs::write(
            src.join("lib.rs"),
            "
            mod data;
            #[cfg(feature = \"mcp\")] mod adapter;
            #[cfg(test)] mod fixtures;
            pub fn run() { adapter::run() }
        ",
        )?;
        fs::write(src.join("data.rs"), "pub struct Id;")?;
        fs::write(
            src.join("adapter.rs"),
            "
            use crate::{data::{self as db, Id as Key}};
            pub fn run() {}
            mod child { pub use super::run; }
            #[cfg(test)] fn test_only() { crate::run() }
        ",
        )?;
        let output = graph(src)?;
        for row in [
            "bin:client -> tsk_cli",
            "tsk_cli -> tsk_cli::adapter",
            "tsk_cli::adapter -> tsk_cli::data",
            "tsk_cli::adapter::child -> tsk_cli::adapter",
            "tsk_cli::data ->",
        ] {
            assert!(output.lines().any(|line| line == row), "{output}");
        }
        Ok(())
    }
}
