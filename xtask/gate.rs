use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::io::{self, Write};
use std::panic::catch_unwind;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitStatus};
use std::sync::mpsc;
use std::thread;

use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::Serialize;
use validated::Validated;

use crate::{Command, XtaskError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvMode {
    Default,
    PackageUnification,
    SyncedPython,
    StableCheck,
    StableClippy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Passed,
    Failed,
    Blocked,
}

enum Action {
    Commands(&'static [Step]),
    XtaskCheck,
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
    TaskSpec { id: "fetch", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { program: "cargo", args: &["fetch", "--locked"] }]) },
    TaskSpec { id: "fmt", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { program: "cargo", args: &["fmt", "--all", "--check"] }]) },
    TaskSpec { id: "clippy", deps: &["fetch"], env: EnvMode::Default, action: Action::Commands(&[Step { program: "cargo", args: &["clippy", "--locked", "--workspace", "--all-targets"] }]) },
    TaskSpec {
        id: "clippy-worker",
        deps: &["fetch"],
        env: EnvMode::PackageUnification,
        action: Action::Commands(&[Step { program: "cargo", args: &["clippy", "--locked", "-p", "zirbana-worker", "--all-targets"] }]),
    },
    TaskSpec {
        id: "clippy-stable",
        deps: &["fetch"],
        env: EnvMode::StableClippy,
        action: Action::Commands(&[
            Step { program: "cargo", args: &["check", "--locked", "-p", "zirbana-worker", "--all-targets"] },
            Step { program: "cargo", args: &["check", "--locked", "-p", "zirbana-worker", "--all-targets", "--features", "postgres"] },
        ]),
    },
    TaskSpec {
        id: "dylint",
        deps: &["fetch"],
        env: EnvMode::Default,
        action: Action::Commands(&[Step { program: "cargo", args: &["dylint", "--all", "--workspace", "--fail-on-no-libraries", "--", "--lib", "--bins", "--tests"] }]),
    },
    TaskSpec {
        id: "doc",
        deps: &["fetch"],
        env: EnvMode::Default,
        action: Action::Commands(&[Step { program: "cargo", args: &["doc", "--locked", "--workspace", "--no-deps", "--document-private-items"] }]),
    },
    TaskSpec { id: "deny", deps: &["fetch"], env: EnvMode::Default, action: Action::Commands(&[Step { program: "cargo", args: &["deny", "check", "-D", "warnings"] }]) },
    TaskSpec { id: "shear", deps: &["fetch"], env: EnvMode::Default, action: Action::Commands(&[Step { program: "cargo", args: &["shear", "--deny-warnings"] }]) },
    TaskSpec { id: "xtask", deps: &[], env: EnvMode::Default, action: Action::XtaskCheck },
    TaskSpec {
        id: "musl",
        deps: &["fetch"],
        env: EnvMode::Default,
        action: Action::Commands(&[Step {
            program: "cargo-zigbuild",
            args: &["check", "--locked", "--workspace", "--all-targets", "--target", "x86_64-unknown-linux-musl", "--target", "aarch64-unknown-linux-musl"],
        }]),
    },
    TaskSpec { id: "tombi", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { program: "tombi", args: &["lint"] }]) },
    TaskSpec { id: "pnpm", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { program: "pnpm", args: &["install", "--frozen-lockfile"] }]) },
    TaskSpec { id: "tsc", deps: &["pnpm"], env: EnvMode::Default, action: Action::Commands(&[Step { program: "pnpm", args: &["exec", "tsc", "--build", "tests/fixtures"] }]) },
    TaskSpec { id: "oxlint", deps: &["tsc"], env: EnvMode::Default, action: Action::Commands(&[Step { program: "pnpm", args: OXLINT_ARGS }]) },
    TaskSpec {
        id: "actionlint",
        deps: &[],
        env: EnvMode::Default,
        action: Action::Commands(&[
            Step { program: "jactionlint", args: &["--strict-exit", "--no-online"] },
            Step { program: "zizmor", args: &["--offline", "--min-severity", "medium", ".github"] },
            Step { program: "gh-actions-lock", args: &["--verify-local"] },
        ]),
    },
    TaskSpec { id: "uv", deps: &["fetch"], env: EnvMode::Default, action: Action::Commands(&[Step { program: "uv", args: &["sync", "--locked", "--package", "zirbana"] }]) },
    TaskSpec {
        id: "ruff",
        deps: &["uv"],
        env: EnvMode::Default,
        action: Action::Commands(&[Step { program: "uv", args: &["run", "--no-sync", "--directory", "packages/python/zirbana", "ruff", "check"] }]),
    },
    TaskSpec {
        id: "pytest",
        deps: &["uv"],
        env: EnvMode::Default,
        action: Action::Commands(&[Step { program: "uv", args: &["run", "--no-sync", "--directory", "packages/python/zirbana", "pytest"] }]),
    },
    TaskSpec {
        id: "ty",
        deps: &["uv"],
        env: EnvMode::Default,
        action: Action::Commands(&[Step { program: "uv", args: &["run", "--no-sync", "--directory", "packages/python/zirbana", "ty", "check", "--project", "../../.."] }]),
    },
    TaskSpec {
        id: "nextest-stable",
        deps: &["fetch"],
        env: EnvMode::StableCheck,
        action: Action::Commands(&[
            Step { program: "cargo", args: &["nextest", "run", "--locked", "-p", "zirbana-worker-tests"] },
            Step { program: "cargo", args: &["nextest", "run", "--locked", "-p", "zirbana-worker-tests", "--features", "postgres"] },
        ]),
    },
    TaskSpec {
        id: "insta",
        deps: &["fetch", "tsc", "uv"],
        env: EnvMode::SyncedPython,
        action: Action::Commands(&[Step { program: "cargo", args: &["insta", "test", "--workspace", "--test-runner", "nextest", "--check", "--unreferenced", "reject", "--disable-nextest-doctest"] }]),
    },
];

// --- [MODELS] --------------------------------------------------------------------------

struct Step {
    program: &'static str,
    args: &'static [&'static str],
}

struct TaskSpec {
    id: &'static str,
    deps: &'static [&'static str],
    env: EnvMode,
    action: Action,
}

#[derive(Debug)]
pub(crate) struct Tools {
    pub(crate) rustc: Option<PathBuf>,
    pub(crate) clippy_driver: Option<PathBuf>,
}

struct DagState {
    specs: BTreeMap<&'static str, &'static TaskSpec>,
    remaining_deps: BTreeMap<&'static str, usize>,
    dependents: BTreeMap<&'static str, Vec<&'static str>>,
    ready: VecDeque<&'static TaskSpec>,
    failed_tasks: BTreeSet<&'static str>,
    reports: Vec<TaskReport>,
    failures: Vec<Failure>,
}

impl DagState {
    fn new(specs: BTreeMap<&'static str, &'static TaskSpec>) -> Self {
        let remaining_deps = specs.iter().map(|(&id, spec)| (id, spec.deps.len())).collect::<BTreeMap<_, _>>();
        let mut dependents = specs.keys().map(|&id| (id, Vec::new())).collect::<BTreeMap<_, Vec<&'static str>>>();
        for (dep, id) in TASKS.iter().filter(|spec| specs.contains_key(spec.id)).flat_map(|spec| spec.deps.iter().map(move |&dep| (dep, spec.id))) {
            if let Some(list) = dependents.get_mut(dep) {
                list.push(id);
            }
        }
        let ready = TASKS.iter().filter(|spec| remaining_deps.get(spec.id) == Some(&0)).collect();
        let capacity = specs.len();
        Self { specs, remaining_deps, dependents, ready, failed_tasks: BTreeSet::new(), reports: Vec::with_capacity(capacity), failures: Vec::new() }
    }

    fn unlock_dependents(&mut self, id: &'static str) {
        let Some(children) = self.dependents.get(id) else { return };
        for &child in children {
            let Some(count) = self.remaining_deps.get_mut(child) else { continue };
            *count -= 1;
            if *count == 0
                && let Some(&spec) = self.specs.get(child)
            {
                self.ready.push_back(spec);
            }
        }
    }

    fn record_skip<WErr>(&mut self, id: &'static str, stderr: &mut WErr)
    where WErr: Write {
        self.failed_tasks.insert(id);
        let detail = "dependency failed";
        drop(writeln!(stderr, "[BLOCKED] {id}: {detail}"));
        self.reports.push(TaskReport { id, status: Status::Blocked, duration_ms: 0, stderr_tail: detail.to_owned() });
        self.unlock_dependents(id);
    }

    fn next_runnable<WErr>(&mut self, stderr: &mut WErr) -> Option<&'static TaskSpec>
    where WErr: Write {
        while let Some(spec) = self.ready.pop_front() {
            if !spec.deps.iter().any(|dep| self.failed_tasks.contains(*dep)) {
                return Some(spec);
            }
            self.record_skip(spec.id, stderr);
        }
        None
    }

    fn record_outcome<WOut, WErr>(&mut self, outcome: TaskOutcome, stdout: &mut WOut, stderr: &mut WErr)
    where
        WOut: Write,
        WErr: Write,
    {
        let TaskOutcome { id, duration_ms, result } = outcome;
        let (status, stderr_tail) = match result {
            Ok(()) => {
                drop(writeln!(stdout, "[PASS] {id} ({duration_ms} ms)"));
                (Status::Passed, String::new())
            }
            Err(failures) => {
                self.failed_tasks.insert(id);
                drop(writeln!(stderr, "[FAIL] {id} ({duration_ms} ms)"));
                let detail = failures.iter().map(|failure| std::error::Report::new(failure).to_string()).collect::<Vec<_>>().join("\n");
                self.failures.extend(failures);
                (Status::Failed, detail)
            }
        };
        self.reports.push(TaskReport { id, status, duration_ms, stderr_tail });
        self.unlock_dependents(id);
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
    host: &'static str,
    tasks: Vec<TaskReport>,
}

struct TaskOutcome {
    id: &'static str,
    duration_ms: u128,
    result: Result<(), NEVec<Failure>>,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error("unknown gate task `{name}`")]
    UnknownTask { name: String },
    #[error("gate task `{id}` failed to start `{program}`")]
    Started { id: &'static str, program: &'static str, source: io::Error },
    #[error("gate task `{id}`: `{program} {arguments}` exited with {status}\n{detail}")]
    Exited { id: &'static str, program: &'static str, arguments: String, status: ExitStatus, detail: String },
    #[error("gate task `{id}` failed: {detail}")]
    Check { id: &'static str, detail: String },
    #[error("gate task `{id}` requires `{variable}`; enter the project dev shell")]
    MissingTool { id: &'static str, variable: &'static str },
    #[error("could not schedule all gate tasks")]
    Schedule,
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

fn env_overrides(id: &'static str, mode: EnvMode, tools: &Tools) -> Result<Vec<(&'static str, OsString)>, Failure> {
    let require = |path: Option<&Path>, variable| path.filter(|path| !path.as_os_str().is_empty()).map_or(Err(Failure::MissingTool { id, variable }), |path| Ok(path.as_os_str().to_owned()));
    let package = || ("CARGO_RESOLVER_FEATURE_UNIFICATION", OsString::from("package"));
    match mode {
        EnvMode::Default => Ok(Vec::new()),
        EnvMode::PackageUnification => Ok(vec![package()]),
        EnvMode::SyncedPython => Ok(vec![("UV_NO_SYNC", OsString::from("1"))]),
        EnvMode::StableCheck | EnvMode::StableClippy => {
            let rustc = require(tools.rustc.as_deref(), "RUSTC_STABLE")?;
            let mut vars = vec![("RUSTC", rustc), ("CARGO_ENCODED_RUSTFLAGS", OsString::new()), ("CARGO_BUILD_FINGERPRINT", OsString::from("mtime")), package()];
            if mode == EnvMode::StableClippy {
                vars.push(("RUSTC_WORKSPACE_WRAPPER", require(tools.clippy_driver.as_deref(), "CLIPPY_DRIVER_STABLE")?));
            } else {
                vars.push(("INSTA_UPDATE", OsString::from("no")));
            }
            Ok(vars)
        }
    }
}

fn run_step(id: &'static str, step: &Step, root: &Path, env: &[(&'static str, OsString)]) -> Result<(), Failure> {
    let output = ProcessCommand::new(step.program).args(step.args).current_dir(root).envs(env.iter().map(|(key, value)| (*key, value))).output().map_err(|source| Failure::Started {
        id,
        program: step.program,
        source,
    })?;
    if output.status.success() {
        return Ok(());
    }
    let detail = [String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)];
    Err(Failure::Exited { id, program: step.program, arguments: step.args.join(" "), status: output.status, detail: tail_lines(&detail.join("\n"), 40) })
}

fn execute_task(spec: &TaskSpec, root: &Path, tools: &Tools) -> TaskOutcome {
    catch_unwind(|| {
        let started = Timestamp::now();
        let result = match &spec.action {
            Action::Commands(steps) =>
                env_overrides(spec.id, spec.env, tools).map_err(NEVec::new).and_then(|env| steps.iter().map(|step| run_step(spec.id, step, root, &env)).collect::<Validated<(), _>>().ok()),
            Action::XtaskCheck => crate::run(Command::Check, root).map_err(|error| NEVec::new(Failure::Check { id: spec.id, detail: std::error::Report::new(&error).to_string() })),
        };
        let duration_ms = Timestamp::now().duration_since(started).unsigned_abs().as_millis();
        TaskOutcome { id: spec.id, duration_ms, result }
    })
    .unwrap_or_else(|_| TaskOutcome { id: spec.id, duration_ms: 0, result: Err(NEVec::new(Failure::Panicked { id: spec.id })) })
}

fn selected_tasks(only: &[String]) -> Result<BTreeMap<&'static str, &'static TaskSpec>, Failure> {
    let by_id = TASKS.iter().map(|spec| (spec.id, spec)).collect::<BTreeMap<_, _>>();
    if only.is_empty() {
        return Ok(by_id);
    }
    let mut selected = BTreeMap::new();
    let mut stack = Vec::new();
    for raw in only {
        let name = raw.trim();
        let Some(&spec) = by_id.get(name) else {
            return Err(Failure::UnknownTask { name: name.to_owned() });
        };
        if selected.insert(spec.id, spec).is_none() {
            stack.push(spec);
        }
    }
    while let Some(spec) = stack.pop() {
        for &dep in spec.deps {
            let &dependency = by_id.get(dep).ok_or(Failure::Schedule)?;
            if selected.insert(dep, dependency).is_none() {
                stack.push(dependency);
            }
        }
    }
    Ok(selected)
}

pub(crate) fn run_gate<WOut, WErr>(only: &[String], json_report: Option<&Path>, tools: &Tools, root: &Path, stdout: &mut WOut, stderr: &mut WErr) -> Result<(), XtaskError>
where
    WOut: Write,
    WErr: Write,
{
    let selected = selected_tasks(only).map_err(|failure| XtaskError::Gate(NEVec::new(failure)))?;
    let mut state = DagState::new(selected);
    let max_workers = thread::available_parallelism().map_or(4_usize, NonZero::get);
    let total = state.specs.len();

    thread::scope(|scope| {
        let (sender, receiver) = mpsc::channel::<TaskOutcome>();
        let mut in_flight = 0_usize;
        let mut handles = BTreeMap::new();

        while state.reports.len() < total {
            while in_flight < max_workers
                && let Some(spec) = state.next_runnable(stderr)
            {
                let id = spec.id;
                let tx = sender.clone();
                let handle = scope.spawn(move || drop(tx.send(execute_task(spec, root, tools))));
                handles.insert(id, handle);
                in_flight += 1;
            }

            if in_flight == 0 {
                state.failures.extend((state.reports.len() != total).then_some(Failure::Schedule));
                break;
            }

            let Ok(outcome) = receiver.recv() else {
                state.failures.push(Failure::Schedule);
                break;
            };
            in_flight -= 1;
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
        state.reports.sort_unstable_by_key(|row| row.id);
        let mut json = serde_json::to_string_pretty(&Report { host: std::env::consts::OS, tasks: state.reports }).map_err(|source| XtaskError::Gate(NEVec::new(Failure::Encode(source))))?;
        json.push('\n');
        fs_err::write(path, json).map_err(|source| XtaskError::Gate(NEVec::new(Failure::Report { path: path.to_path_buf(), source })))?;
    }

    NEVec::try_from_vec(state.failures).map_or(Ok(()), |errors| Err(XtaskError::Gate(errors)))
}
