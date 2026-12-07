//! Compile markup without workspace or storage. No `crate::task` renderer is available.
//! A reverse dependency fails name resolution here, without source-text checks.
//! Cargo disables the test harness so module-local tests do not run twice.

use tsk_cli::errors;
// Cargo retains test-only imports and helpers but omits their #[test] callers.
#[allow(unused_imports)]
#[path = "../src/id.rs"]
mod id;
#[allow(dead_code, unused_imports)]
#[path = "../src/markup.rs"]
mod markup;
#[allow(dead_code)] // The parser needs the predicate but not the CLI diagnostic.
#[path = "../src/name.rs"]
mod name;
#[path = "../src/task_link.rs"]
mod task_link;
#[allow(dead_code, unused_imports)]
#[path = "../src/task.rs"]
mod terminal;

fn main() {
    let input = "[[tsk-1]]";
    assert!(markup::visit_targets(input, |_| {}, || unreachable!()));
    let _ = terminal::parse(input);
}
