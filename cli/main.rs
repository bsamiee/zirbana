mod arguments;
mod commands;
mod errors;
mod output;

use std::process::ExitCode;

use clap::CommandFactory;
use clap_complete::CompleteEnv;

fn main() -> ExitCode {
    CompleteEnv::with_factory(arguments::Arguments::command).var("ZIRBANA_COMPLETE").complete();
    zirbana_terminal::program::run(commands::execute)
}
