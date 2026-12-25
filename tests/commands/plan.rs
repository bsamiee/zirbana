use core::assert_matches;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::{env, io};

use rstest::rstest;
use serde::Deserialize;
use serde_json::Value;
use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana::literal;
use zirbana_deployment::ownership::checkout;

use super::Process;
#[cfg(target_os = "linux")]
use super::accepted;

// --- [FIXTURES] ------------------------------------------------------------------------

const PRODUCTION: &str = r#"export default {
  schema: "<version>",
  backend: "tools",
  hosted: [{ "doppler.project": {} }],
  apps: [{
    id: "app:api", source: { node: { path: "./apps/api" } },
    resources: { db: { postgres: {} } },
    processes: { web: { entry: ["node", "server.ts"], cpus: 2, memory: "512MiB" } }
  }],
  environments: [{
    id: "environment:production",
    machines: [
      { id: "machine:web", capacity: { ssh: { host: "203.0.113.7" } } },
      { id: "machine:aws", capacity: { "aws.ec2": { region: "us-west-2", instanceType: "c8g.large" } } },
      { id: "machine:edge", capacity: { "digitalocean.droplet": { size: "s-2vcpu-4gb", region: "sfo3" } } },
      { id: "machine:azure", capacity: { "azure.virtualMachine": { subscription: "demo", region: "westus", size: "Standard_D2s_v5" } } },
      { id: "machine:google", capacity: { "google.compute": { project: "demo", zone: "us-west1-a", machineType: "e2-small" } } },
      { id: "machine:vps", capacity: { "hostinger.vps": { plan: "KVM 2" } } }
    ],
    instances: [{ id: "instance:main", service: "postgres", serves: ["app:api"] }],
    daemons: [{ id: "daemon:sync", command: ["/bin/sleep", "600"] }],
    place: [
      { workload: "app:api/process:web", on: "machine:web", replicas: 2 },
      { workload: "instance:main", on: "machine:web" },
      { workload: "daemon:sync", on: "machine:web" }
    ],
    networks: [{
      id: "network:office", blocks: ["10.1.0.0/16", "fd00::/48"],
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

#[test]
fn unsupported_container_start_names_the_declaration_site() -> io::Result<()> {
    let project = Project::new(
        r#"import { backend, container, local } from "zirbana";
const web = container("web", { image: "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6", keep: { start: "login" } });
export default backend("tools", local(web));"#,
    )?;
    let output = Process::captured(&mut project.command(&["plan"]))?;
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).as_ref(), output.stdout.as_slice()),
        (Ok(ExitCode::DataErr), "error: the definition printed a document this engine refuses, written at backend.ts:2: `local` containers[0].keep.start: `container:web` starts at `login`, which Docker does not know. State `boot` or `manual`\n", b"".as_slice(),),
    );
    project.assert_unchanged()
}

#[test]
fn an_unknown_environment_names_the_available_choices() -> io::Result<()> {
    let project = Project::new(r#"export default { schema: "<version>", backend: "tools", environments: [{ id: "environment:production" }] };"#)?;
    let output = Process::captured(&mut project.command(&["plan", "staging"]))?;
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).as_ref(), output.stdout.as_slice()),
        (Ok(ExitCode::DataErr), "error: the definition holds no environment `staging`, where it holds `local`, `production`\n", b"".as_slice()),
    );
    project.assert_unchanged()
}

#[test]
fn usage_errors_precede_loading_the_definition() -> io::Result<()> {
    let project = Project::new("throw new Error('unexpected declaration evaluation');")?;
    let output = Process::captured(project.command(&["plan"]).env("ZIRBANA_LOG", "zirbana=loud"))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Usage), b"".as_slice()), "{stderr}");
    assert!(stderr.starts_with("error: `ZIRBANA_LOG` holds no filter of events: error parsing level filter:"), "{stderr}");
    assert!(!stderr.contains("unexpected declaration evaluation"), "argument handling must precede the declaration host: {stderr}");
    project.assert_unchanged()
}

// --- [LOCAL_ENGINE] --------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[rstest]
#[case::tcp("tcp://engine.invalid:2375")]
#[case::ssh("ssh://engine.invalid")]
fn an_engine_on_another_machine_leaves_local_work_on_this_computer(#[case] elsewhere: &str) -> io::Result<()> {
    let project = Project::new(
        r#"export default { schema: "<version>", backend: "tools", local: { containers: [{ id: "container:web", image: "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6" }] } };"#,
    )?;
    let runtime = TempDir::new_in("/tmp")?;
    let listener = UnixListener::bind(runtime.path().join("docker.sock"))?;
    listener.set_nonblocking(true)?;
    let _engine = Process::start(project.command(&["plan"]).env("DOCKER_HOST", elsewhere).env("XDG_RUNTIME_DIR", runtime.path()), None)?;
    accepted(&listener).map(drop)
}

// --- [NAMED_REPORT] --------------------------------------------------------------------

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
    instances: BTreeMap<String, Service>,
    daemons: Vec<Assignment>,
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
    resources: BTreeMap<String, Resource>,
    processes: BTreeMap<String, ProcessPlan>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Resource {
    instance: String,
    owner: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct ProcessPlan {
    entry: Vec<String>,
    cpus: u16,
    memory: String,
    on: BTreeMap<String, usize>,
    unavailable: Value,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Assignment {
    id: String,
    on: Value,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Service {
    declared: String,
    placed: Value,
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
    let plan: PartialPlan = zirbana::decoding::read(&output.stdout).map_err(io::Error::other)?;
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

    let mut machines = plan.missing.iter().filter_map(|reason| reason.strip_prefix('`')?.split_once("`: ")).map(|(owner, _)| owner).filter(|owner| owner.starts_with("machine:")).collect::<Vec<_>>();
    machines.sort_unstable();
    assert_eq!(machines, ["machine:aws", "machine:azure", "machine:edge", "machine:google", "machine:vps", "machine:web"], "{verb} identifies every machine affected by unavailable credentials");
    assert!(plan.missing.iter().any(|reason| reason.contains("DOPPLER_TOKEN") && reason.contains("production")), "{verb} identifies the environment's secret store credential");
    let unreached = plan.failures.iter().filter(|failure| failure.starts_with("`machine:web`: ")).collect::<Vec<_>>();
    assert_matches!(unreached.as_slice(), [failure] if failure.ends_with(": ZIRBANA_MACHINE_WEB_KEY is unavailable"), "{verb} reports the direct SSH failure once: {:?}", plan.failures);

    let reasons = [
        "app:api/process:web cannot use web: the machine is unavailable",
        "0 of 2 copies of app:api/process:web fit on its machines",
        "instance:main cannot use web: the machine is unavailable",
        "0 of 1 copies of instance:main fit on its machines",
        "daemon:sync cannot use web: the machine is unavailable",
        "0 of 1 copies of daemon:sync fit on its machines",
    ];
    assert_eq!(plan.unscheduled.lines().collect::<Vec<_>>(), reasons, "{verb} placement refusal");
    let app = plan.applications.get("api").ok_or_else(|| io::Error::other("the report omitted app api"))?;
    assert_eq!(
        app.resources,
        BTreeMap::from([("db".to_owned(), Resource { instance: "main".to_owned(), owner: "app:api/database:db".to_owned() })]),
        "{verb} preserves the explicit service binding despite unavailable placement",
    );
    assert_eq!(
        app.processes,
        BTreeMap::from([(
            "web".to_owned(),
            ProcessPlan { entry: vec!["node".to_owned(), "server.ts".to_owned()], cpus: 2, memory: "536870912".to_owned(), on: BTreeMap::new(), unavailable: Value::Null }
        )]),
        "{verb} preserves process intent while omitting all assignments",
    );
    let main = Service { declared: "instance:main".to_owned(), placed: serde_json::json!({ "machine": { "engine": "postgres", "on": null }, "major": 19 }) };
    assert_eq!(plan.instances, BTreeMap::from([("main".to_owned(), main)]), "{verb} service placement");
    assert_eq!(plan.daemons, [Assignment { id: "daemon:sync".to_owned(), on: Value::Null }], "{verb} daemon placement");
    project.assert_unchanged()
}

#[test]
fn unreadable_remote_state_remains_unobserved_while_backup_intent_is_reported() -> io::Result<()> {
    let project = Project::new(
        r#"export default {
        schema: "<version>", backend: "tools", hosted: [{ "doppler.project": {} }],
        state: { "cloudflare.r2": { bucket: "deployment-journal", credential: "STATE" } },
        environments: [{id: "environment:production", backup: { store: { "cloudflare.r2": { bucket: "recovery-copies", credential: "RECOVERY" } }, schedule: { every: "1d", keep: 7 } }}]
    };"#,
    )?;
    let output = Process::captured(&mut project.command(&["plan", "production", "--json"]))?;
    assert_eq!(
        (ExitCode::try_from(output.status), output.stderr.as_slice()),
        (Ok(ExitCode::Unavailable), b"error: the plan contains unresolved observations or unsatisfied placement constraints\n".as_slice()),
        "an unreadable state bucket makes the named plan unavailable",
    );
    let report: Value = zirbana::decoding::read(&output.stdout).map_err(io::Error::other)?;
    assert_eq!(
        (report.pointer("/basis"), report.pointer("/backup/store/cloudflare.r2/bucket")),
        (Some(&Value::Null), Some(&Value::from("recovery-copies"))),
        "unreadable state supplies no revision, and the report retains the separate backup destination",
    );
    let diagnostics = |key: &str| serde_path_to_error::deserialize::<_, Vec<String>>(report.get(key).ok_or_else(|| io::Error::other(format!("the plan omitted {key}")))?).map_err(io::Error::other);
    let mut missing = diagnostics("missing")?;
    missing.sort_unstable();
    assert_eq!(
        missing,
        [
            "`environment:production`: credential `RECOVERY_R2_ACCESS_KEY_ID` with `RECOVERY_R2_SECRET_ACCESS_KEY` with `RECOVERY_R2_ENDPOINT` could not be read",
            "the backend: Doppler project tools, config production needs credential `DOPPLER_TOKEN`, which is not set",
            "the backend: credential `STATE_R2_ACCESS_KEY_ID` with `STATE_R2_SECRET_ACCESS_KEY` with `STATE_R2_ENDPOINT` could not be read",
            "the backend: secret `ZIRBANA_ROOT_KEY` could not be read",
        ],
        "deployment state and recovery storage retain separate owners and input names",
    );
    let failures = diagnostics("failures")?;
    let state = failures.iter().filter(|failure| failure.starts_with("`environment:production`: ")).collect::<Vec<_>>();
    assert_matches!(state.as_slice(), [failure] if failure.ends_with("Cloudflare R2 bucket `deployment-journal` needs secret `ZIRBANA_ROOT_KEY`, which is not set"), "state refusal: {failures:?}");
    project.assert_unchanged()
}

// --- [LOCAL_DAEMON] --------------------------------------------------------------------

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
    fs_err::set_permissions(&program, std::fs::Permissions::from_mode(if executable { 0o700 } else { 0o600 }))?;
    let original = env::var_os("PATH").unwrap_or_default();
    let path = env::join_paths(core::iter::once(bin.path().to_owned()).chain(env::split_paths(&original))).map_err(io::Error::other)?;
    let output = Process::captured(project.command(&[verb, "--json"]).env("PATH", path).env("ZIRBANA_TRIAL_DAEMON", project.home.path().join("daemon-ran")))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if executable {
        assert_eq!((ExitCode::try_from(output.status), stderr.as_ref()), (Ok(ExitCode::Ok), ""), "planning an executable daemon");
        let report: Value = zirbana::decoding::read(&output.stdout).map_err(io::Error::other)?;
        let changes = report.get("changes").and_then(Value::as_array).ok_or_else(|| io::Error::other("a local plan without changes"))?;
        let work = |address: &str| changes.iter().find(|change| change.get("address").and_then(Value::as_str) == Some(address)).and_then(|change| change.get("work"));
        let checkout = checkout(&literal!(Name, "zirbana-trial-program"), &fs_err::canonicalize(project.root.path())?);
        let effect = |change: &str| serde_json::json!({ change: [format!("daemon zirbana.{checkout}.sync")] });
        let actions = work("machine:local/daemons");
        assert!(
            actions == Some(&effect("start")) || cfg!(target_os = "linux") && actions == Some(&effect("install")),
            "the only daemon action loads its job or writes the unit for an offline systemd manager: {actions:?}"
        );
        assert_eq!(work("daemon:sync").and_then(|work| work.pointer("/command/1")), Some(&Value::from("two words")), "the declared daemon is a change of its own: {changes:?}");
    } else {
        assert_eq!(
            (ExitCode::try_from(output.status), stderr.as_ref(), output.stdout.as_slice()),
            (
                Ok(ExitCode::DataErr),
                "error: the definition printed a document this engine refuses: `daemon:sync` command[0]: no `zirbana-trial-sync` is on the search path of its host\n",
                b"".as_slice()
            ),
            "{verb} with a file that exists but lacks execute permission",
        )
    }
    project.assert_unchanged()
}

// --- [COMPOSITION] ---------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod macos;
