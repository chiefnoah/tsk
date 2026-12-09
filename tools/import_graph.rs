//! Generate the repository's syntax-level graph, not a compiler call graph.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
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
    fn insert_target(&mut self, prefix: &str, name: &str) {
        let target = if name == "self" {
            prefix.trim_end_matches("::").to_owned()
        } else {
            format!("{prefix}{name}")
        };
        self.0.insert(target);
    }

    fn import_group(
        &mut self,
        prefix: &str,
        items: &syn::punctuated::Punctuated<UseTree, syn::Token![,]>,
    ) {
        for item in items {
            self.import(prefix, item);
        }
    }

    // Flatten grouped imports and record the original target of a rename.
    fn import(&mut self, prefix: &str, tree: &UseTree) {
        match tree {
            UseTree::Path(p) => self.import(&format!("{prefix}{}::", p.ident), &p.tree),
            UseTree::Group(g) => self.import_group(prefix, &g.items),
            UseTree::Name(n) => self.insert_target(prefix, &n.ident.to_string()),
            UseTree::Rename(r) => self.insert_target(prefix, &r.ident.to_string()),
            UseTree::Glob(_) => self.insert_target(prefix, "self"),
        }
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

fn collect_paths(items: &[Item]) -> Paths {
    let mut paths = Paths::default();
    for item in items {
        if !matches!(item, Item::Mod(_)) {
            paths.visit_item(item);
        }
    }
    paths
}

fn load_mod_items(
    base: &Path,
    content: Option<(syn::token::Brace, Vec<Item>)>,
) -> Result<Vec<Item>> {
    if let Some((_, inline)) = content {
        return Ok(inline);
    }
    let file = base.with_extension("rs");
    if file.is_file() {
        return parse_file(&file);
    }
    parse_file(&base.join("mod.rs"))
}

fn collect_child(
    parent: &str,
    dir: &Path,
    child: syn::ItemMod,
    modules: &mut Modules,
) -> Result<()> {
    if test_only(&child.attrs) {
        return Ok(());
    }
    if child.attrs.iter().any(|a| a.path().is_ident("path")) {
        return Err(format!("nonstandard module path for {parent}::{}", child.ident).into());
    }
    let base = dir.join(child.ident.to_string());
    let contents = load_mod_items(&base, child.content)?;
    collect(
        &format!("{parent}::{}", child.ident),
        &base,
        contents,
        modules,
    )
}

fn collect(name: &str, dir: &Path, items: Vec<Item>, modules: &mut Modules) -> Result<()> {
    let paths = collect_paths(&items);
    for item in items {
        if let Item::Mod(child) = item {
            collect_child(name, dir, child, modules)?;
        }
    }
    modules.insert(name.to_owned(), paths);
    Ok(())
}

fn root_name(from: &str) -> &str {
    if from.starts_with("bin:") {
        from.split("::").next().unwrap_or(LIB)
    } else {
        LIB
    }
}

fn ascend(from: &str, steps: usize) -> Option<String> {
    let mut parent = from;
    for _ in 0..steps {
        parent = parent.rsplit_once("::")?.0;
    }
    Some(parent.to_owned())
}

fn owner_base<'a>(
    from: &str,
    first: &str,
    parts: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>,
    modules: &Modules,
) -> Option<String> {
    match first {
        "crate" => Some(root_name(from).to_owned()),
        "self" => Some(from.to_owned()),
        "super" => {
            let steps = 1 + std::iter::from_fn(|| parts.next_if_eq(&"super")).count();
            ascend(from, steps)
        }
        LIB => Some(LIB.to_owned()),
        _ => {
            let local = format!("{from}::{first}");
            modules.contains_key(&local).then_some(local)
        }
    }
}

fn deepest_module<'a>(
    mut base: String,
    parts: impl Iterator<Item = &'a str>,
    modules: &Modules,
) -> String {
    for part in parts {
        let next = format!("{base}::{part}");
        if !modules.contains_key(&next) {
            break;
        }
        base = next;
    }
    base
}

// Attribute an item path to its deepest declared module. Skip external names.
fn owner(from: &str, path: &str, modules: &Modules) -> Option<String> {
    let mut parts = path.split("::").peekable();
    let first = parts.next()?;
    let base = owner_base(from, first, &mut parts, modules)?;
    let deepest = deepest_module(base, parts, modules);
    (deepest != from).then_some(deepest)
}

fn bin_entry_file(path: &Path) -> PathBuf {
    if path.is_dir() {
        path.join("main.rs")
    } else {
        path.to_path_buf()
    }
}

fn collect_bin_entry(path: &Path, modules: &mut Modules) -> Result<()> {
    let file = bin_entry_file(path);
    if file.extension().is_none_or(|ext| ext != "rs") || !file.is_file() {
        return Ok(());
    }
    let stem = path
        .file_stem()
        .ok_or("missing binary name")?
        .to_string_lossy();
    collect(
        &format!("bin:{stem}"),
        file.parent().unwrap(),
        parse_file(&file)?,
        modules,
    )
}

fn collect_bins(src: &Path, modules: &mut Modules) -> Result<()> {
    for entry in fs::read_dir(src.join("bin"))? {
        collect_bin_entry(&entry?.path(), modules)?;
    }
    Ok(())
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
    collect_bins(src, &mut modules)?;
    Ok(modules
        .iter()
        .map(|(name, paths)| {
            let deps = paths
                .0
                .iter()
                .filter_map(|p| owner(name, p, &modules))
                .collect();
            (name.clone(), deps)
        })
        .collect())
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

fn check_snapshot(path: &Path, output: &str) -> Result<()> {
    if fs::read_to_string(path)? != output {
        return Err(format!(
            "stale {SNAPSHOT}; regenerate with cargo run --locked --quiet --example import_graph > {SNAPSHOT}"
        )
        .into());
    }
    Ok(())
}

fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = graph(&root.join("src"))?;
    match env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => print!("{output}"),
        [flag] if flag == "--check" => check_snapshot(&root.join(SNAPSHOT), &output)?,
        _ => return Err("usage: import_graph [--check]".into()),
    }
    Ok(())
}
