// --- [COMPOSITION] ---------------------------------------------------------------------

mod app_file;
mod builders;
pub(crate) mod types;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use app_file::{CONFIG, Packages, packages, written};
pub use builders::modules;
