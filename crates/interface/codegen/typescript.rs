// --- [COMPOSITION] ---------------------------------------------------------------------

mod builders;
mod resources;
mod tsconfig;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use builders::modules;
pub use resources::written;
pub use tsconfig::{Config, Extends, path};
