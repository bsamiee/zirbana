use core::assert_matches;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::{env, io};

use rstest::rstest;
use serde::Deserialize;
use serde_json::Value;
use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana_document::network::vpc::VirtualNetwork;

use super::Process;

// --- [FIXTURES] ------------------------------------------------------------------------

const PRODUCTION: &str = r#"export default {
  schema: "<version>",
  backend: "tools",
  forms: ["doppler.project"],
  apps: [{
    id: "app:api", source: { node: { folder: "./apps/api" } },
    needs: { db: { postgres: {} } },
    processes: { web: { entry: ["node", "server.ts"], cpus: 2, memory: "512MiB" } }
  }],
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
    instances: [{ id: "instance:main", part: "postgres", serves: ["app:api"] }],
    daemons: [{ id: "daemon:sync", command: ["/bin/sleep", "600"] }],
    place: [
      { thing: { app: "app:api", process: "web" }, on: "machine:web", replicas: 2 },
      { thing: "instance:main", on: "machine:web" },
      { thing: "daemon:sync", on: "machine:web" }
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

struct Project {
    root: TempDir,
    home: TempDir,
    definition: String,
}

impl Project {
    fn new(definition: &str) -> io::Result<Self> {
        let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
        let home = TempDir::new_in("/tmp")?;
        let definition = definition.replace("<version>", env!("CARGO_PKG_VERSION"));
        fs_err::write(root.path().join("backend.ts"), &definition)?;
        Ok(Self { root, home, definition })
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        command
            .env_clear()
            .envs(["PATH", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"].into_iter().filter_map(|name| env::var_os(name).map(|value| (name, value))))
            .env("HOME", self.home.path())
            .env("DOCKER_HOST", format!("unix://{}", self.home.path().join("docker.sock").display()))
            .current_dir(&self.root)
            .args(arguments)
            .stdin(Stdio::null());
        command
    }

    #[track_caller]
    fn assert_project_unchanged(&self) -> io::Result<()> {
        assert_eq!(entries(self.root.path())?, [OsStr::new("backend.ts")], "the files in the project directory");
        assert_eq!(fs_err::read_to_string(self.root.path().join("backend.ts"))?, self.definition, "the original backend declaration");
        Ok(())
    }

    #[track_caller]
    fn assert_unchanged(&self) -> io::Result<()> {
        assert_eq!(entries(self.home.path())?, Vec::<OsString>::new(), "the files in the isolated home");
        self.assert_project_unchanged()
    }
}

fn entries(directory: &Path) -> io::Result<Vec<OsString>> { fs_err::read_dir(directory)?.map(|entry| entry.map(|entry| entry.file_name())).collect() }

// --- [REFUSALS] ------------------------------------------------------------------------

#[rstest]
#[case::plan(&["plan"])]
#[case::apply(&["apply", "local", "--parallel", "2"])]
fn unsupported_container_start_names_the_declaration_site(#[case] command: &[&str]) -> io::Result<()> {
    let project = Project::new(
        r#"import { backend, container } from "zirbana";
const web = container("web", { image: "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6", keep: { start: "login" } });
export default backend("tools", { local: { containers: [web] } });"#,
    )?;
    let output = Process::captured(&mut project.command(command))?;
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).as_ref(), output.stdout.as_slice()),
        (
            Ok(ExitCode::DataErr),
            "error: the definition printed a document this engine refuses, written at backend.ts:2: `container:web` holds a `keep.start`, which Docker cannot honor\n",
            b"".as_slice(),
        ),
        "{command:?} on a container with login startup",
    );
    project.assert_unchanged()
}

#[rstest]
#[case::plan(&["plan", "staging"])]
#[case::apply(&["apply", "staging"])]
fn an_unknown_environment_names_the_available_choices(#[case] command: &[&str]) -> io::Result<()> {
    let project = Project::new(r#"export default { schema: "<version>", backend: "tools", environments: [{ id: "environment:production" }] };"#)?;
    let output = Process::captured(&mut project.command(command))?;
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).as_ref(), output.stdout.as_slice()),
        (Ok(ExitCode::Usage), "error: the definition holds no environment `staging`, where it holds `local`, `production`\n", b"".as_slice()),
        "{command:?} with a name the project lacks",
    );
    project.assert_unchanged()
}

#[rstest]
#[case::zero_parallelism(
    &["apply", "--parallel", "0"], &[],
    "error: invalid value '0' for '--parallel <PARALLEL>': number would be zero for non-zero type"
)]
#[case::unknown_log_level(
    &["plan"], &[("ZIRBANA_LOG", "zirbana=loud")],
    "error: `ZIRBANA_LOG` holds no filter of events: error parsing level filter:"
)]
fn usage_errors_precede_loading_the_definition(#[case] arguments: &[&str], #[case] variables: &[(&str, &str)], #[case] diagnostic: &str) -> io::Result<()> {
    let project = Project::new("throw new Error('unexpected declaration evaluation');")?;
    let output = Process::captured(project.command(arguments).envs(variables.iter().copied()))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Usage), b"".as_slice()), "{arguments:?} with {variables:?}: {stderr}");
    assert!(stderr.starts_with(diagnostic), "{arguments:?} with {variables:?}: {stderr}");
    assert!(!stderr.contains("unexpected declaration evaluation"), "argument handling must precede the declaration host: {stderr}");
    project.assert_unchanged()
}

// --- [NAMED REPORT] --------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartialPlan {
    backend: String,
    environment: String,
    scope: String,
    machines: BTreeMap<String, Machine>,
    missing: Vec<String>,
    failures: Vec<String>,
    unscheduled: String,
    applications: BTreeMap<String, Application>,
    instances: Vec<Assignment>,
    daemons: Vec<Assignment>,
    declared_networks: Vec<VirtualNetwork>,
    private_paths: BTreeMap<String, Value>,
    images: Vec<Value>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Machine {
    observed: Value,
    requested: Demand,
}

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Demand {
    replicas: u64,
    containers: u64,
    services: u64,
    daemons: u64,
    cpus: u64,
    memory_bytes: u64,
    gpus: u64,
    unspecified_cpu: u64,
    unspecified_memory: u64,
}

#[derive(Debug, Deserialize)]
struct Application {
    needs: BTreeMap<String, Need>,
    processes: BTreeMap<String, ProcessPlan>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Need {
    instance: String,
    owner: String,
    unresolved: Value,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct ProcessPlan {
    entry: Vec<String>,
    cpus: u16,
    memory: u64,
    on: BTreeMap<String, usize>,
    unavailable: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Assignment {
    name: String,
    on: Value,
}

#[rstest]
#[case::plan("plan")]
#[case::apply("apply")]
fn missing_account_evidence_preserves_intent_without_assigning_work(#[case] verb: &str) -> io::Result<()> {
    let project = Project::new(PRODUCTION)?;
    let output = Process::captured(&mut project.command(&[verb, "production", "--json"]))?;
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).as_ref()),
        (Ok(ExitCode::Unavailable), "error: the plan contains unresolved observations or unsatisfied placement constraints\n"),
        "{verb} must present an unavailable plan",
    );
    let plan: PartialPlan = zirbana_document::wire::read(&output.stdout).map_err(io::Error::other)?;
    assert_eq!(
        (plan.backend.as_str(), plan.environment.as_str(), plan.scope.as_str(), &plan.private_paths, plan.images.as_slice()),
        ("tools", "production", "named", &BTreeMap::new(), &[][..]),
        "{verb} identifies the report without inventing observed routes or images",
    );
    assert_eq!(
        plan.machines,
        ["aws", "azure", "edge", "google", "vps", "web"].into_iter().map(|name| (name.to_owned(), Machine { observed: Value::Null, requested: Demand::default() })).collect::<BTreeMap<_, _>>(),
        "{verb} machine observations and scheduled demand",
    );

    let mut missing = plan.missing.iter().map(String::as_str).collect::<Vec<_>>();
    missing.sort_unstable();
    assert_eq!(
        missing,
        [
            "DOPPLER_TOKEN for Doppler project tools, config production",
            "credential `AWS_ACCESS_KEY_ID` with `AWS_SECRET_ACCESS_KEY` required by `machine:aws` could not be read",
            "credential `AZURE_ACCESS_TOKEN`, or `AZURE_TENANT_ID` with `AZURE_CLIENT_ID` with `AZURE_CLIENT_SECRET` required by `machine:azure` could not be read",
            "credential `DIGITALOCEAN_TOKEN`, or `DIGITALOCEAN_ACCESS_TOKEN` required by `machine:edge` could not be read",
            "credential `GOOGLE_SERVICE_ACCOUNT_JSON`, or `GOOGLE_EXTERNAL_ACCOUNT_JSON` required by `machine:google` could not be read",
            "credential `HOSTINGER_API_TOKEN` required by `machine:vps` could not be read",
            "secret `ZIRBANA_MACHINE_WEB_KEY` required by `machine:web` could not be read",
        ],
        "{verb} retains the missing secret store and each affected machine's input",
    );
    let unreached = plan.failures.iter().filter(|failure| failure.starts_with("web: ")).collect::<Vec<_>>();
    assert_matches!(unreached.as_slice(), [failure] if failure.ends_with(": ZIRBANA_MACHINE_WEB_KEY is unavailable"), "{verb} reports the direct SSH failure once: {:?}", plan.failures);

    let reasons = [
        "process `web` of `app:api` cannot use web: the machine is unavailable",
        "process `web` of `app:api` requires 2 copies, assigned 0",
        "daemon:sync cannot use web: the machine is unavailable",
        "daemon:sync requires 1 copies, assigned 0",
        "instance:main cannot use web: the machine is unavailable",
        "instance:main requires 1 copies, assigned 0",
    ];
    assert_eq!(plan.unscheduled.lines().collect::<Vec<_>>(), reasons, "{verb} placement refusal");
    let app = plan.applications.get("api").ok_or_else(|| io::Error::other("the report omitted app api"))?;
    assert_eq!(
        app.needs,
        BTreeMap::from([("db".to_owned(), Need { instance: "main".to_owned(), owner: "api.db".to_owned(), unresolved: Value::Null })]),
        "{verb} preserves the explicit service binding despite unavailable placement",
    );
    assert_eq!(
        app.processes,
        BTreeMap::from([(
            "web".to_owned(),
            ProcessPlan { entry: vec!["node".to_owned(), "server.ts".to_owned()], cpus: 2, memory: 512 * 1024 * 1024, on: BTreeMap::new(), unavailable: reasons.join("\n") }
        )]),
        "{verb} preserves process intent and the refusal while omitting all assignments",
    );
    assert_eq!(plan.instances, [Assignment { name: "main".to_owned(), on: Value::Null }], "{verb} service placement");
    assert_eq!(plan.daemons, [Assignment { name: "sync".to_owned(), on: Value::Null }], "{verb} daemon placement");
    let network = zirbana_document::wire::read::<VirtualNetwork>(
        br#"{
            "name": "office",
            "blocks": ["10.1.0.0/16", "fd00::/48"],
            "subnets": [
                {"cidr": "10.1.1.0/24", "machines": ["machine:web"], "routes": [{"to": "0.0.0.0/0", "via": "machine:web"}]},
                {"cidr": "fd00::/64", "machines": ["machine:web"]}
            ]
        }"#,
    ).map_err(io::Error::other)?;
    assert_eq!(plan.declared_networks, [network], "{verb} preserves the network and its nexthop");
    project.assert_unchanged()
}

#[test]
fn unreadable_remote_state_remains_unobserved_while_backup_intent_is_reported() -> io::Result<()> {
    let project = Project::new(
        r#"export default {
        schema: "<version>", backend: "tools", forms: ["doppler.project"],
        state: { "cloudflare.r2": { bucket: "deployment-journal", credential: "STATE" } },
        environments: [{id: "environment:production", backup: { "cloudflare.r2": { bucket: "recovery-copies", credential: "RECOVERY" } }}]
    };"#,
    )?;
    let output = Process::captured(&mut project.command(&["plan", "production", "--json"]))?;
    assert_eq!(
        (ExitCode::try_from(output.status), output.stderr.as_slice()),
        (Ok(ExitCode::Unavailable), b"error: the plan contains unresolved observations or unsatisfied placement constraints\n".as_slice()),
        "an unreadable state bucket makes the named plan unavailable",
    );
    let report: Value = zirbana_document::wire::read(&output.stdout).map_err(io::Error::other)?;
    assert_eq!(
        (report.pointer("/basis"), report.pointer("/sourceTree"), report.pointer("/backup/cloudflare.r2/bucket")),
        (Some(&Value::Null), None, Some(&Value::from("recovery-copies"))),
        "unreadable state supplies neither a revision nor a source tree, and the report retains the separate backup destination",
    );
    let diagnostics = |key: &str| serde_path_to_error::deserialize::<_, Vec<String>>(report.get(key).ok_or_else(|| io::Error::other(format!("the plan omitted {key}")))?).map_err(io::Error::other);
    let mut missing = diagnostics("missing")?;
    missing.sort_unstable();
    assert_eq!(
        missing,
        [
            "DOPPLER_TOKEN for Doppler project tools, config production",
            "credential `RECOVERY_R2_ACCESS_KEY_ID` with `RECOVERY_R2_SECRET_ACCESS_KEY` with `RECOVERY_R2_ENDPOINT` required by `environment:production` could not be read",
            "credential `STATE_R2_ACCESS_KEY_ID` with `STATE_R2_SECRET_ACCESS_KEY` with `STATE_R2_ENDPOINT` required by the backend could not be read",
            "secret `ZIRBANA_ROOT_KEY` required by the backend could not be read",
        ],
        "deployment state and recovery storage retain separate owners and input names",
    );
    let failures = diagnostics("failures")?;
    let state = failures.iter().filter(|failure| failure.starts_with("environment state: ")).collect::<Vec<_>>();
    assert_matches!(state.as_slice(), [failure] if failure.ends_with("ZIRBANA_ROOT_KEY must contain an age identity to open the state bucket"), "state refusal: {failures:?}");
    project.assert_unchanged()
}

// --- [LOCAL DAEMON] --------------------------------------------------------------------

#[rstest]
#[case::plan("plan", false)]
#[case::apply("apply", false)]
#[case::plan_with_present_program("plan", true)]
fn local_daemon_planning_requires_an_executable_on_the_search_path(#[case] verb: &str, #[case] executable: bool) -> io::Result<()> {
    let project = Project::new(
        r#"export default {
            schema: "<version>", backend: "zirbana-trial-program",
            local: { daemons: [{ id: "daemon:sync", command: ["zirbana-trial-sync", "two words"] }] }
        };"#,
    )?;
    let bin = TempDir::new()?;
    let program = bin.path().join("zirbana-trial-sync");
    fs_err::write(&program, "#!/bin/sh\nprintf '%s\\n' \"$1\" > \"$ZIRBANA_TRIAL_DAEMON\"\n")?;
    fs_err::set_permissions(
        &program,
        std::fs::Permissions::from_mode(if executable { 0o700 } else { 0o600 }),
    )?;
    let original = env::var_os("PATH").unwrap_or_default();
    let path = env::join_paths(core::iter::once(bin.path().to_owned()).chain(env::split_paths(&original))).map_err(io::Error::other)?;
    let output = Process::captured(project.command(&[verb, "--json"]).env("PATH", path).env("ZIRBANA_TRIAL_DAEMON", project.home.path().join("daemon-ran")))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if executable {
        assert_eq!((ExitCode::try_from(output.status), stderr.as_ref()), (Ok(ExitCode::Ok), ""), "planning an executable daemon");
        let report: Value = zirbana_document::wire::read(&output.stdout).map_err(io::Error::other)?;
        let actions = report.pointer("/apply/daemons");
        let effect = |change| serde_json::json!([{"kind":"daemon","name":"zirbana.zirbana-trial-program.local.sync","change":change}]);
        assert!(
            actions == Some(&effect("load")) || cfg!(target_os = "linux") && actions == Some(&effect("write")),
            "the only daemon action loads its job or writes the unit for an offline systemd manager: {actions:?}"
        );
    } else { assert_eq!(
        (ExitCode::try_from(output.status), stderr.as_ref(), output.stdout.as_slice()),
        (Ok(ExitCode::DataErr), "error: the definition printed a document this engine refuses: `daemon:sync` names program `zirbana-trial-sync`, which `local` does not hold\n", b"".as_slice()),
        "{verb} with a file that exists but lacks execute permission",
    ) }
    project.assert_unchanged()
}

// --- [COMPOSITION] ---------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod macos;
