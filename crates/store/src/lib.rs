//! Everything stored, in the file form that serves `local`: one record per backend in the engine's folder, holding each instance's secrets by
//! the catalog's words and its loopback ports, and each share's credential, drawn from a random source its caller passes.
#![feature(try_blocks)]

mod file;
mod record;

pub use file::{StoreError, files, updated};
pub use record::{Instance, Lost, Part, Record, Replaced, Share, decoded, drawn, replaced, structure_hash};
