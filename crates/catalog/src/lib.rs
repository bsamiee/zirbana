#![feature(default_field_values, normalize_lexically)]

// --- [COMPOSITION] ---------------------------------------------------------------------

mod bases;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use bases::{Build, Closure, ClosureError, Dockerfile, Evaluation, Images, Input, Pinned, REPO, Roll, closure, dockerfile, reading, rebuild};
