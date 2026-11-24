//! Codegen and checks that need the Rust types.

#![feature(error_reporter)]

use std::error::Report;
use std::io::{self, ErrorKind, Write};
use std::path::Path;

use clap::Parser as _;
use sysexits::ExitCode;
use xtask::Command;

/// Runs `command` over the repository that holds the folder `manifest`, writing a refusal to `stderr`, and returns the status it exits with, where
/// help whose reader closed stdout before its write is a write no one needed.
fn execute(command: Result<Command, clap::Error>, manifest: &Path, mut stderr: impl Write) -> ExitCode {
    match command.map(|command| xtask::run(command, manifest.parent().unwrap_or(manifest))) {
        Err(error) if error.use_stderr() => error.print().map(|()| ExitCode::Usage),
        Err(error) => error.print().or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)).map(|()| ExitCode::Ok),
        Ok(Ok(())) => Ok(ExitCode::Ok),
        Ok(Err(error)) => writeln!(stderr, "error: {}", Report::new(&error)).map(|()| error.into()),
    }
    .unwrap_or_else(ExitCode::from)
}

fn main() -> ExitCode { execute(Command::try_parse(), Path::new(env!("CARGO_MANIFEST_DIR")), io::stderr()) }

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use sysexits::ExitCode;
    use xtask::Command;

    use super::execute;

    #[rstest]
    #[case::fresh(&[], ExitCode::Ok)]
    #[case::stale(&["zirbana.schema.json", "packages/javascript/zirbana/src/generated/zirbana.ts"], ExitCode::DataErr)]
    fn check_exits_by_its_verdict_on_the_repository_above_the_manifest_and_names_each_stale_file(#[case] stale: &[&str], #[case] status: ExitCode) -> Result<(), Box<dyn core::error::Error>> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        ["packages/javascript/zirbana/package.json", "packages/javascript/worker/package.json"].into_iter().try_for_each(|manifest| {
            fs_err::create_dir_all(root.join(manifest).with_file_name(""))?;
            fs_err::write(root.join(manifest), format!("{{ \"version\": \"{}\" }}\n", env!("CARGO_PKG_VERSION")))
        })?;
        xtask::run(Command::Write, root)?;
        stale.iter().try_for_each(|file| fs_err::write(root.join(file), "edited\n"))?;
        let mut stderr = Vec::new();
        let exit = execute(Ok(Command::Check), &root.join("xtask"), &mut stderr);
        let stderr = String::from_utf8(stderr)?;
        assert_eq!(exit, status, "status of `check` over the repository holding `xtask`, after editing {stale:?}: {stderr}");
        assert!(stale.iter().all(|file| stderr.contains(file)) && stderr.is_empty() == stale.is_empty(), "stderr names each edited file, and holds nothing for none: {stderr}");
        Ok(())
    }
}
