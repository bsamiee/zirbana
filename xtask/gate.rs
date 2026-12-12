use core::fmt::{self, Display};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitStatus};
use std::sync::mpsc;
use std::thread;

use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::Serialize;

use crate::{Command, XtaskError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Host {
    Linux,
    Darwin,
}

impl Host {
    #[must_use]
    pub const fn current() -> Self { if cfg!(target_os = "macos") { Self::Darwin } else { Self::Linux } }
}

impl Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Linux => f.write_str("linux"),
            Self::Darwin => f.write_str("darwin"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvMode {
    Default,
    PackageUnification,
    StableCheck,
    StableClippy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Passed,
    Failed,
}

enum Action {
    Commands(&'static [Step]),
    XtaskCheck,
    Actionlint,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const OXLINT_ARGS: &[&str] = &[
    "exec",
    "oxlint",
    "--type-aware",
    "--import-plugin",
    "--node-plugin",
    "--promise-plugin",
    "-D",
    "correctness",
    "-D",
    "suspicious",
    "-D",
    "pedantic",
    "-D",
    "perf",
    "-A",
    "max-lines",
    "-A",
    "typescript/prefer-readonly-parameter-types",
    "-A",
    "typescript/ban-types",
    "-A",
    "typescript/no-wrapper-object-types",
    "-A",
    "typescript/no-unsafe-type-assertion",
    "-A",
    "typescript/no-unnecessary-type-parameters",
    "-A",
    "typescript/unbound-method",
    "-A",
    "eslint/no-shadow",
    "-A",
    "eslint/no-underscore-dangle",
    "--deny-warnings",
    "--report-unused-disable-directives",
];

const TASKS: &[TaskSpec] = &[
    TaskSpec { id: "fetch", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { cwd: None, program: "cargo", args: &["fetch", "--locked"] }]) },
    TaskSpec { id: "fmt", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { cwd: None, program: "cargo", args: &["fmt", "--all", "--check"] }]) },
    TaskSpec { id: "clippy", deps: &["fetch"], env: EnvMode::Default, action: Action::Commands(&[Step { cwd: None, program: "cargo", args: &["clippy", "--workspace", "--all-targets"] }]) },
    TaskSpec {
        id: "clippy-worker",
        deps: &["fetch"],
        env: EnvMode::PackageUnification,
        action: Action::Commands(&[Step { cwd: None, program: "cargo", args: &["clippy", "-p", "zirbana-worker", "--all-targets"] }]),
    },
    TaskSpec {
        id: "clippy-stable",
        deps: &["fetch"],
        env: EnvMode::StableClippy,
        action: Action::Commands(&[
            Step { cwd: None, program: "cargo", args: &["check", "-p", "zirbana-worker", "--all-targets"] },
            Step { cwd: None, program: "cargo", args: &["check", "-p", "zirbana-worker", "--all-targets", "--features", "postgres"] },
        ]),
    },
    TaskSpec {
        id: "dylint",
        deps: &["fetch"],
        env: EnvMode::Default,
        action: Action::Commands(&[Step { cwd: None, program: "cargo", args: &["dylint", "--all", "--workspace", "--fail-on-no-libraries", "--", "--lib", "--bins", "--tests"] }]),
    },
    TaskSpec {
        id: "doc",
        deps: &["fetch"],
        env: EnvMode::Default,
        action: Action::Commands(&[Step { cwd: None, program: "cargo", args: &["doc", "--workspace", "--no-deps", "--document-private-items"] }]),
    },
    TaskSpec { id: "deny", deps: &["fetch"], env: EnvMode::Default, action: Action::Commands(&[Step { cwd: None, program: "cargo", args: &["deny", "check", "-D", "warnings"] }]) },
    TaskSpec { id: "shear", deps: &["fetch"], env: EnvMode::Default, action: Action::Commands(&[Step { cwd: None, program: "cargo", args: &["shear", "--deny-warnings"] }]) },
    TaskSpec { id: "xtask", deps: &["fetch", "pnpm"], env: EnvMode::Default, action: Action::XtaskCheck },
    TaskSpec {
        id: "musl",
        deps: &["fetch"],
        env: EnvMode::Default,
        action: Action::Commands(&[Step {
            cwd: None,
            program: "cargo-zigbuild",
            args: &["check", "--workspace", "--all-targets", "--target", "x86_64-unknown-linux-musl", "--target", "aarch64-unknown-linux-musl"],
        }]),
    },
    TaskSpec { id: "tombi", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { cwd: None, program: "tombi", args: &["lint"] }]) },
    TaskSpec { id: "pnpm", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { cwd: None, program: "pnpm", args: &["install", "--frozen-lockfile"] }]) },
    TaskSpec { id: "tsc", deps: &["pnpm"], env: EnvMode::Default, action: Action::Commands(&[Step { cwd: None, program: "pnpm", args: &["exec", "tsc", "--build", "tests/fixtures"] }]) },
    TaskSpec { id: "oxlint", deps: &["tsc"], env: EnvMode::Default, action: Action::Commands(&[Step { cwd: None, program: "pnpm", args: OXLINT_ARGS }]) },
    TaskSpec { id: "actionlint", deps: &[], env: EnvMode::Default, action: Action::Actionlint },
    TaskSpec { id: "uv", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { cwd: None, program: "uv", args: &["sync", "--locked"] }]) },
    TaskSpec {
        id: "ruff",
        deps: &["uv"],
        env: EnvMode::Default,
        action: Action::Commands(&[Step { cwd: Some("packages/python/zirbana"), program: "uv", args: &["run", "--locked", "ruff", "check"] }]),
    },
    TaskSpec { id: "pytest", deps: &["uv"], env: EnvMode::Default, action: Action::Commands(&[Step { cwd: Some("packages/python/zirbana"), program: "uv", args: &["run", "--locked", "pytest"] }]) },
    TaskSpec {
        id: "ty",
        deps: &["uv"],
        env: EnvMode::Default,
        action: Action::Commands(&[Step { cwd: Some("packages/python/zirbana"), program: "uv", args: &["run", "--locked", "ty", "check", "--project", "../../.."] }]),
    },
    TaskSpec {
        id: "nextest-stable",
        deps: &["fetch"],
        env: EnvMode::StableCheck,
        action: Action::Commands(&[
            Step { cwd: None, program: "cargo", args: &["nextest", "run", "-p", "zirbana-worker-tests"] },
            Step { cwd: None, program: "cargo", args: &["nextest", "run", "-p", "zirbana-worker-tests", "--features", "postgres"] },
        ]),
    },
    TaskSpec {
        id: "insta",
        deps: &["fetch", "tsc", "uv"],
        env: EnvMode::Default,
        action: Action::Commands(&[Step {
            cwd: None,
            program: "cargo",
            args: &["insta", "test", "--workspace", "--test-runner", "nextest", "--check", "--unreferenced", "reject", "--disable-nextest-doctest"],
        }]),
    },
];

// --- [MODELS] --------------------------------------------------------------------------

struct Step {
    cwd: Option<&'static str>,
    program: &'static str,
    args: &'static [&'static str],
}

struct TaskSpec {
    id: &'static str,
    deps: &'static [&'static str],
    env: EnvMode,
    action: Action,
}

#[derive(Debug, Clone)]
pub(crate) struct Toolchain {
    pub(crate) rustc: Option<PathBuf>,
    pub(crate) clippy_driver: Option<PathBuf>,
}

struct DagState {
    specs: BTreeMap<&'static str, &'static TaskSpec>,
    remaining_deps: BTreeMap<&'static str, usize>,
    dependents: BTreeMap<&'static str, Vec<&'static str>>,
    ready: Vec<&'static str>,
    failed_tasks: BTreeSet<&'static str>,
    reports: Vec<TaskReport>,
    failures: Vec<Failure>,
    completed: usize,
}

impl DagState {
    fn new(selected: &BTreeSet<&'static str>) -> Self {
        let specs = TASKS.iter().filter(|spec| selected.contains(spec.id)).map(|spec| (spec.id, spec)).collect::<BTreeMap<_, _>>();
        let remaining_deps = specs.iter().map(|(&id, spec)| (id, spec.deps.iter().filter(|dep| selected.contains(*dep)).count())).collect::<BTreeMap<_, _>>();
        let mut dependents = specs.keys().map(|&id| (id, Vec::new())).collect::<BTreeMap<_, Vec<&'static str>>>();
        for (dep, id) in specs.iter().flat_map(|(&id, spec)| spec.deps.iter().map(move |&dep| (dep, id))) {
            if let Some(list) = dependents.get_mut(dep) {
                list.push(id);
            }
        }
        let ready = remaining_deps.iter().filter_map(|(&id, &count)| (count == 0).then_some(id)).collect();
        let capacity = specs.len();
        Self { specs, remaining_deps, dependents, ready, failed_tasks: BTreeSet::new(), reports: Vec::with_capacity(capacity), failures: Vec::new(), completed: 0 }
    }

    fn unlock_dependents(&mut self, id: &'static str) {
        let Some(children) = self.dependents.get(id) else { return };
        for &child in children {
            let Some(count) = self.remaining_deps.get_mut(child) else { continue };
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.ready.push(child);
            }
        }
    }

    fn record_skip<WErr>(&mut self, id: &'static str, stderr: &mut WErr)
    where WErr: Write {
        self.failed_tasks.insert(id);
        self.completed += 1;
        let detail = "skipped due to failed dependency".to_owned();
        drop(writeln!(stderr, "[SKIP] {id}: {detail}"));
        self.reports.push(TaskReport { id, status: Status::Failed, duration_ms: 0, stderr_tail: detail.clone() });
        self.failures.push(Failure::Check { id, detail });
        self.unlock_dependents(id);
    }

    fn next_runnable<WErr>(&mut self, stderr: &mut WErr) -> Option<&'static TaskSpec>
    where WErr: Write {
        while let Some(id) = self.ready.pop() {
            let Some(&spec) = self.specs.get(id) else { continue };
            if !spec.deps.iter().any(|dep| self.failed_tasks.contains(*dep)) {
                return Some(spec);
            }
            self.record_skip(id, stderr);
        }
        None
    }

    fn record_outcome<WOut, WErr>(&mut self, outcome: TaskOutcome, stdout: &mut WOut, stderr: &mut WErr)
    where
        WOut: Write,
        WErr: Write,
    {
        self.completed += 1;
        let status = if let Some(failure) = outcome.failure {
            self.failed_tasks.insert(outcome.id);
            drop(writeln!(stderr, "[FAIL] {} ({} ms)", outcome.id, outcome.duration_ms));
            self.failures.push(failure);
            Status::Failed
        } else {
            drop(writeln!(stdout, "[PASS] {} ({} ms)", outcome.id, outcome.duration_ms));
            Status::Passed
        };
        self.reports.push(TaskReport { id: outcome.id, status, duration_ms: outcome.duration_ms, stderr_tail: outcome.stderr_tail });
        self.unlock_dependents(outcome.id);
    }
}

#[derive(Debug, Serialize)]
struct TaskReport {
    id: &'static str,
    status: Status,
    duration_ms: u128,
    stderr_tail: String,
}

#[derive(Debug, Serialize)]
struct Report {
    host: Host,
    tasks: Vec<TaskReport>,
}

struct TaskOutcome {
    id: &'static str,
    duration_ms: u128,
    stderr_tail: String,
    failure: Option<Failure>,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error("unknown gate task `{name}`")]
    UnknownTask { name: String },
    #[error("gate task `{id}` failed to start `{program}`")]
    Started { id: &'static str, program: &'static str, source: io::Error },
    #[error("gate task `{id}` exited with {status}: {detail}")]
    Exited { id: &'static str, status: String, detail: String },
    #[error("gate task `{id}` failed: {detail}")]
    Check { id: &'static str, detail: String },
    #[error("gate task `{id}` worker panicked")]
    Panicked { id: &'static str },
    #[error("could not write gate report `{path}`", path = path.display())]
    Report { path: PathBuf, source: io::Error },
    #[error("could not encode gate report")]
    Encode(#[from] serde_json::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn tail_lines(text: &str, max_lines: usize) -> String {
    let mut lines = text.lines().rev().take(max_lines).collect::<Vec<_>>();
    lines.reverse();
    lines.join("\n")
}

fn exit_label(status: ExitStatus) -> String { status.code().map_or_else(|| "signal".to_owned(), |code| format!("code {code}")) }

fn rustup_which(id: &'static str, tool: &str, root: &Path) -> Result<PathBuf, Failure> {
    let output = ProcessCommand::new("rustup").args(["which", tool, "--toolchain", "stable"]).current_dir(root).output().map_err(|source| Failure::Started { id, program: "rustup", source })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Failure::Exited { id, status: exit_label(output.status), detail: tail_lines(&stderr, 20) });
    }
    let resolved = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if resolved.is_empty() {
        return Err(Failure::Check { id, detail: format!("`rustup which {tool} --toolchain stable` returned empty output") });
    }
    Ok(PathBuf::from(resolved))
}

fn env_overrides(id: &'static str, mode: EnvMode, toolchain: &Toolchain, root: &Path) -> Result<Vec<(&'static str, OsString)>, Failure> {
    match mode {
        EnvMode::Default => Ok(Vec::new()),
        EnvMode::PackageUnification => Ok(vec![("CARGO_RESOLVER_FEATURE_UNIFICATION", OsString::from("package"))]),
        EnvMode::StableCheck => {
            let rustc = match &toolchain.rustc {
                Some(path) => path.clone(),
                None => rustup_which(id, "rustc", root)?,
            };
            Ok(vec![
                ("RUSTC", rustc.into_os_string()),
                ("RUSTFLAGS", OsString::new()),
                ("CARGO_BUILD_FINGERPRINT", OsString::from("mtime")),
                ("CARGO_RESOLVER_FEATURE_UNIFICATION", OsString::from("package")),
            ])
        }
        EnvMode::StableClippy => {
            let rustc = match &toolchain.rustc {
                Some(path) => path.clone(),
                None => rustup_which(id, "rustc", root)?,
            };
            let driver = match &toolchain.clippy_driver {
                Some(path) => path.clone(),
                None => rustup_which(id, "clippy-driver", root)?,
            };
            Ok(vec![
                ("RUSTC", rustc.into_os_string()),
                ("RUSTC_WORKSPACE_WRAPPER", driver.into_os_string()),
                ("RUSTFLAGS", OsString::new()),
                ("CARGO_BUILD_FINGERPRINT", OsString::from("mtime")),
                ("CARGO_RESOLVER_FEATURE_UNIFICATION", OsString::from("package")),
            ])
        }
    }
}

fn run_step(id: &'static str, step: &Step, root: &Path, env: &[(&'static str, OsString)]) -> Result<String, Failure> {
    let workdir = step.cwd.map_or_else(|| root.to_path_buf(), |sub| root.join(sub));
    let mut command = ProcessCommand::new(step.program);
    command.args(step.args).current_dir(workdir);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().map_err(|source| Failure::Started { id, program: step.program, source })?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let combined = if stderr.trim().is_empty() {
        stdout.into_owned()
    } else if stdout.trim().is_empty() {
        stderr.into_owned()
    } else {
        format!("{stderr}\n{stdout}")
    };
    if output.status.success() {
        return Ok(tail_lines(&combined, 20));
    }
    Err(Failure::Exited { id, status: exit_label(output.status), detail: tail_lines(&combined, 40) })
}

#[derive(serde::Deserialize)]
struct FlakeArchive {
    inputs: ArchiveInputs,
}

#[derive(serde::Deserialize)]
struct ArchiveInputs {
    forge: ArchiveSource,
}

#[derive(serde::Deserialize)]
struct ArchiveSource {
    path: PathBuf,
}

fn verify_forge_jq(root: &Path) -> Result<(), Failure> {
    let output =
        ProcessCommand::new("nix").args(["flake", "archive", "--offline", "--json"]).current_dir(root).output().map_err(|source| Failure::Started { id: "actionlint", program: "nix", source })?;
    if !output.status.success() {
        return Err(Failure::Exited { id: "actionlint", status: exit_label(output.status), detail: tail_lines(&String::from_utf8_lossy(&output.stderr), 20) });
    }
    let mut deserializer = serde_json::Deserializer::from_slice(&output.stdout);
    let archive: FlakeArchive =
        serde_path_to_error::deserialize(&mut deserializer).map_err(|source| Failure::Check { id: "actionlint", detail: format!("could not decode `nix flake archive`: {source}") })?;
    let forge_root = archive.inputs.forge.path;
    for file in ["format.jq", "diagnostics.jq"] {
        let local = fs_err::read(root.join(".github").join(file)).map_err(|source| Failure::Check { id: "actionlint", detail: format!("could not read `.github/{file}`: {source}") })?;
        let upstream =
            fs_err::read(forge_root.join(".github").join(file)).map_err(|source| Failure::Check { id: "actionlint", detail: format!("could not read `inputs.forge/.github/{file}`: {source}") })?;
        if local != upstream {
            return Err(Failure::Check { id: "actionlint", detail: format!("`.github/{file}` differs from `inputs.forge/.github/{file}`") });
        }
    }
    Ok(())
}

fn execute_task(spec: &TaskSpec, root: &Path, toolchain: &Toolchain) -> TaskOutcome {
    let started = Timestamp::now();
    let result = match &spec.action {
        Action::Commands(steps) => env_overrides(spec.id, spec.env, toolchain, root).and_then(|env| {
            let mut last_tail = String::new();
            for step in *steps {
                last_tail = run_step(spec.id, step, root, &env)?;
            }
            Ok(last_tail)
        }),
        Action::XtaskCheck => crate::run(Command::Check, root).map(|()| String::new()).map_err(|error| Failure::Check { id: spec.id, detail: format!("{}", std::error::Report::new(&error)) }),
        Action::Actionlint => {
            let checks = [
                Step { cwd: None, program: "jactionlint", args: &["--profile", "pedantic", "--strict-exit", "--no-online"] },
                Step { cwd: None, program: "zizmor", args: &["--offline", "--min-severity", "medium", ".github"] },
                Step { cwd: None, program: "gh-actions-lock", args: &["--verify-local"] },
            ];
            let mut last_tail = String::new();
            let mut outcome = Ok(());
            for step in &checks {
                match run_step(spec.id, step, root, &[]) {
                    Ok(tail) => last_tail = tail,
                    Err(failure) => {
                        outcome = Err(failure);
                        break;
                    }
                }
            }
            outcome.and_then(|()| verify_forge_jq(root)).map(|()| last_tail)
        }
    };
    let duration_ms = Timestamp::now().duration_since(started).unsigned_abs().as_millis();
    match result {
        Ok(stderr_tail) => TaskOutcome { id: spec.id, duration_ms, stderr_tail, failure: None },
        Err(failure) => {
            let stderr_tail = format!("{}", std::error::Report::new(&failure));
            TaskOutcome { id: spec.id, duration_ms, stderr_tail, failure: Some(failure) }
        }
    }
}

fn selected_tasks(only: &[String]) -> Result<BTreeSet<&'static str>, Failure> {
    let by_id = TASKS.iter().map(|spec| (spec.id, spec)).collect::<BTreeMap<_, _>>();
    if only.is_empty() {
        return Ok(by_id.keys().copied().collect());
    }
    let mut selected = BTreeSet::new();
    let mut stack = Vec::new();
    for raw in only {
        let name = raw.trim();
        let Some(&spec) = by_id.get(name) else {
            return Err(Failure::UnknownTask { name: name.to_owned() });
        };
        if selected.insert(spec.id) {
            stack.push(spec);
        }
    }
    while let Some(spec) = stack.pop() {
        for &dep in spec.deps {
            if selected.insert(dep)
                && let Some(&dep_spec) = by_id.get(dep)
            {
                stack.push(dep_spec);
            }
        }
    }
    Ok(selected)
}

pub(crate) fn run_gate<WOut, WErr>(host: Option<Host>, only: &[String], json_report: Option<&Path>, toolchain: &Toolchain, root: &Path, stdout: &mut WOut, stderr: &mut WErr) -> Result<(), XtaskError>
where
    WOut: Write,
    WErr: Write,
{
    let host = host.unwrap_or_else(Host::current);
    let selected = selected_tasks(only).map_err(|failure| XtaskError::Gate(NEVec::new(failure)))?;
    let mut state = DagState::new(&selected);
    let max_workers = thread::available_parallelism().map_or(4_usize, NonZero::get);
    let total = state.specs.len();

    thread::scope(|scope| {
        let (sender, receiver) = mpsc::channel::<TaskOutcome>();
        let mut in_flight = 0_usize;
        let mut handles = BTreeMap::new();

        while state.completed < total {
            while in_flight < max_workers
                && let Some(spec) = state.next_runnable(stderr)
            {
                let id = spec.id;
                let tx = sender.clone();
                let handle = scope.spawn(move || drop(tx.send(execute_task(spec, root, toolchain))));
                handles.insert(id, handle);
                in_flight += 1;
            }

            if in_flight == 0 {
                continue;
            }

            let Ok(outcome) = receiver.recv() else { break };
            in_flight = in_flight.saturating_sub(1);
            if let Some(handle) = handles.remove(outcome.id)
                && handle.join().is_err()
            {
                state.failures.push(Failure::Panicked { id: outcome.id });
            }
            state.record_outcome(outcome, stdout, stderr);
        }
    });

    if let Some(path) = json_report {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs_err::create_dir_all(parent).map_err(|source| XtaskError::Gate(NEVec::new(Failure::Report { path: path.to_path_buf(), source })))?;
        }
        let mut json = serde_json::to_string_pretty(&Report { host, tasks: state.reports }).map_err(|source| XtaskError::Gate(NEVec::new(Failure::Encode(source))))?;
        json.push('\n');
        fs_err::write(path, json).map_err(|source| XtaskError::Gate(NEVec::new(Failure::Report { path: path.to_path_buf(), source })))?;
    }

    NEVec::try_from_vec(state.failures).map_or(Ok(()), |errors| Err(XtaskError::Gate(errors)))
}

pub(crate) fn run_utility<WOut, WErr>(id: &'static str, steps: &[(&'static str, &[&'static str])], root: &Path, stdout: &mut WOut, stderr: &mut WErr) -> Result<(), XtaskError>
where
    WOut: Write,
    WErr: Write,
{
    for &(program, args) in steps {
        let output = ProcessCommand::new(program).args(args).current_dir(root).output().map_err(|source| XtaskError::Gate(NEVec::new(Failure::Started { id, program, source })))?;
        drop(stdout.write_all(&output.stdout));
        drop(stderr.write_all(&output.stderr));
        if !output.status.success() {
            let detail = tail_lines(&String::from_utf8_lossy(&output.stderr), 20);
            return Err(XtaskError::Gate(NEVec::new(Failure::Exited { id, status: exit_label(output.status), detail })));
        }
    }
    Ok(())
}
