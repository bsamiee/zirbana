//! The engine: one program holding every piece of logic, with a command line.

use zirbana_catalog as _;
use zirbana_codegen as _;
use zirbana_drivers as _;
use zirbana_executor as _;
use zirbana_planner as _;
use zirbana_providers as _;
use zirbana_resolver as _;
use zirbana_store as _;
use zirbana_types as _;

mod check;
mod commands;
mod lifetimes;
mod mcp;
mod session;

const fn main() {}
