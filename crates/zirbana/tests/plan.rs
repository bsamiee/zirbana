//! `zirbana plan` and `zirbana apply`, run as the built binary with no Docker, no guest, and no supervisor: a document the resolver refuses ends
//! each command with its refusals on stderr and the status of refused data, before the command reads or writes anything of this computer.
//!
//! Written from stages [02] to [05] of `ARCHITECTURE.md` section 02.1, where the resolver takes the model before the planner reads live state,
//! decision [387] of `DESIGN.md` section 16, which gives a broken relation of a document a `Refusal`, and the exit status of `sysexits` for data
//! the engine refuses. A plan and its apply on real systems are the live case `live-tests/tests/local_runs_unchanged.rs`.

use std::io;
use std::process::Command;

use rstest::rstest;
use sysexits::ExitCode;
use tempfile::TempDir;

/// A definition whose container starts at its user's login, which Docker cannot honor on either system (`DESIGN.md` section 08.2).
const REFUSED: &str = concat!(
    r#"export default { schema: "<version>", backend: "tools", local: { containers: [{ id: "container:web", image: "busybox@sha256:"#,
    r#"80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6", keep: { start: "login" } }] } };"#,
);

#[rstest]
#[case::plan(&["plan"])]
#[case::plan_as_json(&["plan", "--json"])]
#[case::apply(&["apply"])]
fn a_document_the_resolver_refuses_ends_the_command_before_it_reaches_this_computer(#[case] command: &[&str]) -> io::Result<()> {
    let (root, home) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?);
    fs_err::write(root.path().join("backend.ts"), REFUSED.replace("<version>", env!("CARGO_PKG_VERSION")))?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).args(command).current_dir(root.path()).env("HOME", home.path()).output()?;
    let left = fs_err::read_dir(home.path())?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr), String::from_utf8_lossy(&output.stdout), left),
        (Ok(ExitCode::DataErr), "error: the definition printed a document this engine refuses: `container:web` holds a `keep.start`, which Docker cannot honor\n".into(), "".into(), Vec::new()),
        "{command:?}: the status of refused data, the refusal on stderr, nothing printed as a plan, and nothing made under the engine's home"
    );
    Ok(())
}
