//! Compile the storage modules as production code without the CLI schema or dispatch.
//! The normal workspace callers are absent, so unused storage operations are expected.
#![allow(dead_code)]

// Cargo also supplies the package library to examples. Keep absolute self paths isolated.
extern crate self as tsk_cli;

#[path = "../../src/errors.rs"]
mod errors;
#[path = "../../src/hooks.rs"]
mod hooks;
#[path = "../../src/name.rs"]
mod name;
#[path = "../../src/namespace.rs"]
mod namespace;
#[path = "../../src/object.rs"]
mod object;
#[path = "../../src/patch.rs"]
mod patch;
#[path = "../../src/properties.rs"]
mod properties;
#[path = "../../src/propvalue.rs"]
mod propvalue;
#[path = "../../src/queue.rs"]
mod queue;
#[path = "../../src/ref_store.rs"]
mod ref_store;

fn main() {}
