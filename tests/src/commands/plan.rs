use core::iter;
use std::ffi::OsString;
use std::io;
use std::process::{Command, Stdio};

use rstest::rstest;
use sysexits::ExitCode;
use sysexits::error::TryFromExitStatusError;
use tempfile::TempDir;
use zirbana_planner::docker::access::{Login, regrouped};

// --- [CONSTANTS] -----------------------------------------------------------------------

const PLACED: &str = concat!(
    r#"export default { schema: "<version>", backend: "tools", "#,
    r#"local: { containers: [{ id: "container:web", image: "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6", keep: { start: "login" } }] }, "#,
    r#"network: "tailscale.tailnet", forms: ["doppler.project", "cloudflare.r2"], "#,
    r#"environments: [{ id: "environment:production", "#,
    r#"machines: [{ id: "machine:web", capacity: { ssh: { host: "203.0.113.7" } } }], containers: [{ id: "container:search", image: "busybox@sha256:"#,
    r#"80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6" }] }] };"#,
);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn ran(definition: &str, command: &[&str], variables: &[(&str, &str)]) -> io::Result<(Result<ExitCode, TryFromExitStatusError>, String, String, Vec<OsString>)> {
    let (root, home) = (TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?, tempfile::Builder::new().prefix("zirbana-trial-").tempdir_in("/tmp")?);
    fs_err::write(root.path().join("backend.ts"), definition.replace("<version>", env!("CARGO_PKG_VERSION")))?;
    let output = Command::new(env!("CARGO_BIN_FILE_ZIRBANA_CLI_zirbana"))
        .args(command)
        .current_dir(root.path())
        .env("HOME", home.path())
        .env_remove("ZIRBANA_LOG")
        .env_remove(zirbana_providers::doppler::TOKEN)
        .env_remove(zirbana_providers::cloudflare::TOKEN)
        .env_remove(zirbana_types::DOCKER_AUTH_CONFIG)
        .envs(variables.iter().copied())
        .output()?;
    let left = fs_err::read_dir(home.path())?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
    Ok((ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).into_owned(), String::from_utf8_lossy(&output.stdout).into_owned(), left))
}

// --- [REFUSALS]

#[rstest]
#[case::plan(&["plan"])]
#[case::apply_of_local_by_name_and_bound(&["apply", "local", "--parallel", "2"])]
fn a_document_the_resolver_refuses_ends_the_command_before_it_reaches_this_computer(#[case] command: &[&str]) -> io::Result<()> {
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
#[case::plan_of_a_named_environment_with_no_token_of_its_state_bucket(
    &["plan", "production"],
    &[],
    Ok(ExitCode::Config),
    "error: `CLOUDFLARE_API_TOKEN` is unset, where it reaches `tools-state`, the bucket of the backend's stored state\n"
)]
#[case::plan_of_a_named_environment_with_no_token_of_its_secret_store(
    &["plan", "production"],
    &[("CLOUDFLARE_API_TOKEN", "zirbana-trial-token")],
    Ok(ExitCode::Config),
    "error: `DOPPLER_TOKEN` is unset, where it reads the config `production` of Doppler's project `tools`\n"
)]
#[case::apply_of_a_named_environment(
    &["apply", "production"],
    &[],
    Ok(ExitCode::Unavailable),
    "error: `apply` of `production` needs the driver of its machines, which this engine does not hold yet: `plan production` prints where each thing runs\n"
)]
#[case::plan_of_an_absent_environment(&["plan", "staging"], &[], Ok(ExitCode::Usage), "error: the definition holds no environment `staging`, where it holds `local`, `production`\n")]
#[case::apply_of_an_absent_environment(&["apply", "staging"], &[], Ok(ExitCode::Usage), "error: the definition holds no environment `staging`, where it holds `local`, `production`\n")]
fn an_environment_other_than_local_is_refused_naming_what_it_lacks_and_changes_nothing(
    #[case] command: &[&str],
    #[case] variables: &[(&str, &str)],
    #[case] status: Result<ExitCode, TryFromExitStatusError>,
    #[case] stderr: &str,
) -> io::Result<()> {
    assert_eq!(
        ran(PLACED, command, variables)?,
        (status, stderr.to_owned(), String::new(), Vec::new()),
        "{command:?} {variables:?}: nothing printed as a plan and nothing made under the engine's home"
    );
    Ok(())
}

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
#[case::no_change_at_once(&["apply", "--parallel", "0"], &[], "--parallel")]
#[case::an_unread_filter(&["plan"], &[("ZIRBANA_LOG", "zirbana=loud")], "error: `ZIRBANA_LOG` holds no filter of events")]
fn arguments_and_a_filter_the_engine_cannot_read_exit_usage_naming_them(#[case] command: &[&str], #[case] variables: &[(&str, &str)], #[case] named: &str) -> io::Result<()> {
    let (status, stderr, stdout, left) = ran(PLACED, command, variables)?;
    assert_eq!((status, stderr.contains(named), stdout, left), (Ok(ExitCode::Usage), true, String::new(), Vec::new()), "{command:?} {variables:?}: {stderr}");
    Ok(())
}

// --- [REGROUP]

#[test]
fn a_run_again_under_the_docker_group_hands_exec_s_command_its_own_words_alone() -> io::Result<()> {
    const APP: &str = r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:web", source: { node: { folder: "./web" } } }] };"#;
    let root = TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?;
    fs_err::write(root.path().join("backend.ts"), APP.replace("<version>", env!("CARGO_PKG_VERSION")))?;
    let login = Login { name: "zirbana-trial".parse().map_err(io::Error::other)?, uid: 1000 };
    let invocation = iter::chain([env!("CARGO_BIN_FILE_ZIRBANA_CLI_zirbana"), "exec", "web", "--", "printf", "%s|"], ["--home", "/var/empty", "it's", "two words", "--path"]);
    let [_, _, _, line] = regrouped("docker:x:989:zirbana-trial\n", &login, &[1000], invocation).map_err(io::Error::other)?;
    let output = Command::new("/bin/sh").arg("-c").arg(&line).current_dir(root.path()).env("HOME", root.path()).stdin(Stdio::null()).output()?;
    assert_eq!(
        (output.status.code(), String::from_utf8_lossy(&output.stdout).into_owned()),
        (Some(0), "--home|/var/empty|it's|two words|--path|".to_owned()),
        "`/bin/sh -c {line:?}`, the line `sg docker -c` hands its shell, with the home in `HOME` alone: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
