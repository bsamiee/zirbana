#![feature(error_reporter)]

mod artifacts;
mod catalog;
mod error;
mod release;

fn main() -> Result<(), std::error::Report<error::XtaskError>> { release::run().map_err(std::error::Report::new) }
