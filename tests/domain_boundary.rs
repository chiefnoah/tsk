//! Compile the private domain modules without workspace or storage modules.
//! A reverse dependency fails name resolution here, without source-text checks.

use tsk_cli::errors;
#[path = "../src/id.rs"]
mod id;
#[path = "../src/task.rs"]
mod task;
#[path = "../src/task_link.rs"]
mod task_link;
