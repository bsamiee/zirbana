//! `zirbana plan` and `zirbana apply`, run as the built binary with no Docker, no guest, and no supervisor: a document the resolver refuses ends
//! each command with its refusals on stderr and the status of refused data, a named environment's plan reads its secret store with
//! `DOPPLER_TOKEN` and is refused naming it where unset, `apply` of one is refused, an environment the document lacks is refused naming those it
//! holds, and each before the command reads or writes anything of this computer.
//!
//! Written from stages [02] to [05] of `ARCHITECTURE.md` section 02.1, where the resolver takes the model before the planner reads live state,
//! decisions [387], [490], and [491] of `DESIGN.md` section 16, `SHAPE.md` section 04, and the exit status of `sysexits`. A plan and its apply on
//! real systems are the live case `live-tests/tests/local_runs_unchanged.rs`.

use std::ffi::OsString;
use std::io;
use std::process::Command;

use rstest::rstest;
use sysexits::ExitCode;
use sysexits::error::TryFromExitStatusError;
use tempfile::TempDir;

/// A definition of one environment `production` beside `local`, whose container lands on its one machine, under an account that holds the
/// secrets and the store a machine needs, and whose `local` the resolver refuses, so a command that reached `local` ends before this computer.
const PLACED: &str = concat!(
    r#"export default { schema: "<version>", backend: "tools", "#,
    r#"local: { containers: [{ id: "container:web", image: "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6", keep: { start: "login" } }] }, "#,
    r#"account: { secrets: { "doppler.project": { name: "tools" } }, store: { "backblaze.b2": { bucket: "tools-state" } } }, "#,
    r#"environments: [{ id: "environment:production", "#,
    r#"machines: [{ id: "machine:web", capacity: { ssh: { host: "203.0.113.7" } } }], containers: [{ id: "container:search", image: "busybox@sha256:"#,
    r#"80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6" }] }] };"#,
);

/// What a command of the engine ended with under a home of its own, its stderr and stdout, and each entry it left in that home.
///
/// The home sits in `/tmp`, since a plan of `local` on a Mac refuses a home past 55 bytes, where Lima's guest sockets sit (decision 205).
fn ran(definition: &str, command: &[&str], variables: &[(&str, &str)]) -> io::Result<(Result<ExitCode, TryFromExitStatusError>, String, String, Vec<OsString>)> {
    let (root, home) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, tempfile::Builder::new().prefix("zirbana-trial-").tempdir_in("/tmp")?);
    fs_err::write(root.path().join("backend.ts"), definition.replace("<version>", env!("CARGO_PKG_VERSION")))?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana"))
        .args(command)
        .current_dir(root.path())
        .env("HOME", home.path())
        .env_remove("ZIRBANA_LOG")
        .env_remove("DOPPLER_TOKEN")
        .envs(variables.iter().copied())
        .output()?;
    let left = fs_err::read_dir(home.path())?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
    Ok((ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).into_owned(), String::from_utf8_lossy(&output.stdout).into_owned(), left))
}

#[rstest]
// `plan` of `local` by default and `apply` of `local` by name with a bound, since `--json` and `--parallel` act only past the resolver.
#[case::plan(&["plan"])]
#[case::apply_of_local_by_name_and_bound(&["apply", "local", "--parallel", "2"])]
// Decision 204: a run again under `sg docker` sends every argument it was given, then its home and `PATH` again, the last of each standing.
#[case::apply_run_again_with_its_home_named_twice(&["apply", "-q", "--home", "/var/empty", "--path", "/usr/bin", "--home", "/var/empty", "--path", "/usr/bin"])]
fn a_document_the_resolver_refuses_ends_the_command_before_it_reaches_this_computer(#[case] command: &[&str]) -> io::Result<()> {
    /// A definition whose container starts at its user's login, which Docker cannot honor on either system (`DESIGN.md` section 08.2), each record
    /// built on a line of its own, so the refusal names the line of the container's builder (decision 451).
    const REFUSED: &str = concat!(
        "import { backend, container } from \"zirbana\";\n",
        "const web = container(\"web\", { image: \"busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6\", keep: { start: \"login\" } });\n",
        "export default backend(\"tools\", { local: { containers: [web] } });\n",
    );
    assert_eq!(
        ran(REFUSED, command, &[])?,
        (
            Ok(ExitCode::DataErr),
            "error: the definition printed a document this engine refuses, written at backend.ts:2: `container:web` holds a `keep.start`, which Docker cannot honor\n".into(),
            String::new(),
            Vec::new()
        ),
        "{command:?}: the status of refused data, the refusal on stderr, nothing printed as a plan, and nothing made under the engine's home"
    );
    Ok(())
}

#[rstest]
// Decision 490 and gap 04.2 02 of `research/phase-07-plan.md`: a named environment placed wants its machine's key, the root key, and B2's
// credential of its account's store, read from Doppler with `DOPPLER_TOKEN` alone, so with none it is refused naming that variable, as text and as
// JSON; `live-tests/tests/plan_reads_the_secret_store.rs` plans one with Doppler's answer.
#[case::plan_of_a_named_environment(
    &["plan", "production"],
    Ok(ExitCode::Config),
    "error: `DOPPLER_TOKEN` is unset, where it reads the config `production` of Doppler's project `tools`\n",
    ""
)]
#[case::plan_of_a_named_environment_as_json(
    &["plan", "production", "--json"],
    Ok(ExitCode::Config),
    "error: `DOPPLER_TOKEN` is unset, where it reads the config `production` of Doppler's project `tools`\n",
    ""
)]
// The machine driver is phase 07's, so an apply of a named environment is refused by name as an unavailable service.
#[case::apply_of_a_named_environment(
    &["apply", "production"],
    Ok(ExitCode::Unavailable),
    "error: `apply` of `production` needs the driver of its machines, which this engine does not hold yet: `plan production` prints where each thing runs\n",
    ""
)]
// An environment the document lacks names each it holds.
#[case::plan_of_an_absent_environment(&["plan", "staging"], Ok(ExitCode::Usage), "error: the definition holds no environment `staging`, where it holds `local`, `production`\n", "")]
#[case::apply_of_an_absent_environment(&["apply", "staging"], Ok(ExitCode::Usage), "error: the definition holds no environment `staging`, where it holds `local`, `production`\n", "")]
fn an_environment_named_is_planned_from_its_secret_store_and_refused_by_apply(
    #[case] command: &[&str],
    #[case] status: Result<ExitCode, TryFromExitStatusError>,
    #[case] stderr: &str,
    #[case] stdout: &str,
) -> io::Result<()> {
    assert_eq!(ran(PLACED, command, &[])?, (status, stderr.to_owned(), stdout.to_owned(), Vec::new()), "{command:?}: nothing made under the engine's home");
    Ok(())
}

/// Decision 419: a daemon's unqualified program that this computer holds nowhere along its supervisor's `PATH` (decision 232) is refused at
/// planning, naming the daemon, the program, and `local`, before any change, by `plan` and by `apply` alike, and a program it holds plans the
/// daemon's load, each leaving the engine's home empty.
#[rstest]
#[case::plan_of_a_program_held_nowhere(&["plan"], "zirbana-trial-absent", Ok(ExitCode::DataErr), true)]
#[case::apply_of_a_program_held_nowhere(&["apply"], "zirbana-trial-absent", Ok(ExitCode::DataErr), true)]
#[case::plan_of_a_program_held(&["plan"], "sleep", Ok(ExitCode::Ok), false)]
fn a_daemon_whose_program_this_computer_lacks_is_refused_at_planning(
    #[case] command: &[&str],
    #[case] program: &str,
    #[case] status: Result<ExitCode, TryFromExitStatusError>,
    #[case] refused: bool,
) -> io::Result<()> {
    let definition = format!(r#"export default {{ schema: "<version>", backend: "zirbana-trial-program", local: {{ daemons: [{{ id: "daemon:sync", command: ["{program}", "600"] }}] }} }};"#);
    let (got, stderr, stdout, left) = ran(&definition, command, &[])?;
    let refusal = format!("error: the definition printed a document this engine refuses: `daemon:sync` names program `{program}`, which `local` does not hold\n");
    let loaded = stdout.lines().any(|line| line == "daemon zirbana.zirbana-trial-program.local.sync: load");
    assert_eq!((got, stderr == refusal, loaded, left), (status, refused, !refused, Vec::new()), "{command:?} of `{program}`: {stderr}{stdout}");
    Ok(())
}

#[rstest]
// Decision 491: `--parallel` is a count above zero, and `ZIRBANA_LOG` holds `tracing`'s filter directives.
#[case::no_change_at_once(&["apply", "--parallel", "0"], &[], "--parallel")]
#[case::an_unread_filter(&["plan"], &[("ZIRBANA_LOG", "zirbana=loud")], "error: `ZIRBANA_LOG` holds no filter of events")]
fn arguments_and_a_filter_the_engine_cannot_read_exit_usage_naming_them(#[case] command: &[&str], #[case] variables: &[(&str, &str)], #[case] named: &str) -> io::Result<()> {
    let (status, stderr, stdout, left) = ran(PLACED, command, variables)?;
    assert_eq!((status, stderr.contains(named), stdout, left), (Ok(ExitCode::Usage), true, String::new(), Vec::new()), "{command:?} {variables:?}: {stderr}");
    Ok(())
}
