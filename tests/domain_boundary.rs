//! Compile the private domain modules without workspace or storage modules.
//! A reverse dependency fails name resolution here, without source-text checks.
//! Cargo disables the test harness so module-local tests do not run twice.

use tsk_cli::errors;
// Cargo retains test-only imports and helpers but omits their #[test] callers.
#[allow(unused_imports)]
#[path = "../src/id.rs"]
mod id;
#[allow(dead_code, unused_imports)]
#[path = "../src/task.rs"]
mod task;
#[path = "../src/task_link.rs"]
mod task_link;

fn main() {
    if let Some(parsed) = task::parse("") {
        let _ = (parsed.content, parsed.links);
    }
}
