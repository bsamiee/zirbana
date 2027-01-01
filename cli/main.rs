#![feature(nonpoison_mutex, sync_nonpoison, try_blocks_heterogeneous)]

use std::process::ExitCode;

use clap::CommandFactory;
use clap_complete::CompleteEnv;

// --- [MODULES] -------------------------------------------------------------------------

mod arguments;
mod commands;
mod errors;
mod output;
mod service;

// --- [ENTRY_POINTS] --------------------------------------------------------------------

fn main() -> ExitCode {
    CompleteEnv::with_factory(arguments::Arguments::command).var("ZIRBANA_COMPLETE").complete();
    zirbana_terminal::program::run(commands::execute)
}
