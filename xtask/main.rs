#![feature(error_reporter, exit_status_error)]

mod command;
mod files;
mod images;
mod packages;

fn main() -> std::process::ExitCode { command::execute() }
