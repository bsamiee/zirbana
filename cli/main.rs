#![feature(error_reporter, exit_status_error)]

mod access;
mod backup;
mod definition;
mod delivery;
mod deployment;
mod errors;
mod invocation;
mod maintenance;
mod mcp;
mod observe;
mod project;
mod report;
mod state;

fn main() -> std::process::ExitCode { invocation::main() }
