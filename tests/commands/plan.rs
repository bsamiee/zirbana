use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io;
use std::process::Command;

use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use sysexits::error::TryFromExitStatusError;
use tempfile::TempDir;
use zirbana_document::{DOCKER_AUTH_CONFIG, VirtualNetwork, aws, azure, cloudflare, digitalocean, doppler, google, hostinger, read};

// --- [CONSTANTS] -----------------------------------------------------------------------

const PLACED: &str = r#"export default {
  schema: "<version>",
  backend: "tools",
  forms: ["doppler.project"],
  apps: [{ id: "app:api", source: { node: { folder: "./apps/api" } } }],
  environments: [{
    id: "environment:production",
    machines: [
      { id: "machine:web", capacity: { ssh: { host: "203.0.113.7" } } },
      { id: "machine:aws", capacity: { "aws.ec2": { region: "us-west-2", instanceType: "c8g.large" } } },
      { id: "machine:edge", capacity: { "digitalocean.server": { size: "s-2vcpu-4gb", region: "sfo3" } } },
      { id: "machine:azure", capacity: { "azure.virtualMachine": { subscription: "demo", region: "westus", size: "Standard_D2s_v5" } } },
      { id: "machine:google", capacity: { "google.compute": { project: "demo", zone: "us-west1-a", machineType: "e2-small" } } },
      { id: "machine:vps", capacity: { "hostinger.vps": { plan: "KVM 2" } } }
    ],
    networks: [{
      name: "office", blocks: ["10.1.0.0/16", "fd00::/48"],
      subnets: [
        { cidr: "10.1.1.0/24", machines: ["machine:web"], routes: [{ to: "0.0.0.0/0", via: "machine:web" }] },
        { cidr: "fd00::/64", machines: ["machine:web"] }
      ]
    }]
  }]
};"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn ran(definition: &str, command: &[&str], variables: &[(&str, &str)]) -> io::Result<(Result<ExitCode, TryFromExitStatusError>, String, String, Vec<OsString>)> {
    let (root, home) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, tempfile::Builder::new().prefix("zirbana-trial-").tempdir_in("/tmp")?);
    fs_err::write(root.path().join("backend.ts"), definition.replace("<version>", env!("CARGO_PKG_VERSION")))?;
    let providers = [aws::CREDENTIAL, azure::CREDENTIAL, digitalocean::CREDENTIAL, doppler::CREDENTIAL, google::CREDENTIAL, hostinger::CREDENTIAL, cloudflare::CREDENTIAL];
    let mut process = Command::new(env!("CARGO_BIN_EXE_zirbana"));
    let removed = providers.iter().flat_map(|provider| provider.iter()).flat_map(|alternative| alternative.iter().copied());
    removed.chain(["ZIRBANA_LOG", "ZIRBANA_MACHINE_WEB_KEY", DOCKER_AUTH_CONFIG, "DOCKER_CONTEXT"]).for_each(|name| {
        process.env_remove(name);
    });
    let output = process
        .args(command)
        .current_dir(&root)
        .env("HOME", home.path())
        .env("DOCKER_HOST", format!("unix://{}", home.path().join("docker.sock").display()))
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

#[test]
fn an_incomplete_account_keeps_the_entire_read_only_plan() -> io::Result<()> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PartialPlan {
        machines: BTreeMap<String, Machine>,
        missing: Vec<String>,
        applications: Value,
        declared_networks: Vec<VirtualNetwork>,
    }

    #[derive(Deserialize)]
    struct Machine {
        observed: Value,
    }

    let (status, stderr, stdout, left) = ran(PLACED, &["plan", "production", "--json"], &[])?;
    assert_eq!((status, left), (Ok(ExitCode::Unavailable), Vec::new()), "{stderr}");
    let plan = read::<PartialPlan>(stdout.as_bytes()).map_err(io::Error::other)?;
    let inventory = plan.machines.iter().map(|(name, machine)| (name.as_str(), &machine.observed)).collect::<Vec<_>>();
    let unobserved = Value::Null;
    assert_eq!(inventory, ["aws", "azure", "edge", "google", "vps", "web"].map(|name| (name, &unobserved)));
    let owners = plan.missing.iter().filter_map(|need| need.rsplit_once(" required by `machine:")?.1.strip_suffix("` could not be read")).collect::<BTreeSet<_>>();
    assert_eq!(owners, BTreeSet::from(["aws", "azure", "edge", "google", "vps", "web"]), "{:?}", plan.missing);
    assert_eq!(plan.applications.pointer("/api/processes/web/on"), Some(&json!({ "aws": 1 })));
    let subnets = plan.declared_networks.iter().flat_map(|network| network.subnets.iter().map(|subnet| subnet.cidr.to_string())).collect::<Vec<_>>();
    assert_eq!(subnets, ["10.1.1.0/24", "fd00::/64"]);

    let (applied, refusal, printed, remaining) = ran(PLACED, &["apply", "production"], &[])?;
    assert_eq!((applied, remaining), (Ok(ExitCode::DataErr), Vec::new()), "{refusal}");
    assert!(refusal.contains("cannot apply provider capacity without an existing server or a provisioning request, network provisioning"), "{refusal}");
    assert!(printed.contains("tools / production") && printed.contains("machine aws:") && printed.contains("fd00::/64"), "{printed}");
    Ok(())
}

#[rstest]
#[case::plan(&["plan", "staging"])]
#[case::apply(&["apply", "staging"])]
fn an_unknown_environment_preserves_the_home(#[case] command: &[&str]) -> io::Result<()> {
    assert_eq!(
        ran(PLACED, command, &[])?,
        (Ok(ExitCode::Usage), "error: the definition holds no environment `staging`, where it holds `local`, `production`\n".to_owned(), String::new(), Vec::new()),
        "{command:?}: nothing printed as a plan and nothing made under the engine's home"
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

// --- [COMPOSITION] ---------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod macos;
