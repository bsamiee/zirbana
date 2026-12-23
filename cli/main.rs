mod arguments;
mod commands;
mod errors;
mod output;

fn main() -> std::process::ExitCode { zirbana_terminal::program::run(commands::execute) }
