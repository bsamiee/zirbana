//! Per language: builders of a declaring package, accessor.

use zirbana_catalog as _;
use zirbana_providers as _;
use zirbana_types as _;

mod csharp;
mod description;
mod python;
mod rust;
pub mod typescript;

pub use description::{CodegenError, Fault};
