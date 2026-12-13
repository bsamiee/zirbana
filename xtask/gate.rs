use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::thread;

use nonempty_collections::NEVec;
use serde::Serialize;
use tokio::runtime::Builder;
use tokio::task::JoinError;
use tokio::time::Instant;
use tokio_util::task::JoinMap;
use validated::Validated;

use crate::XtaskError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvMode {
    Default,
    PackageUnification,
    SyncedPython,
    StableCheck,
    StableClippy,
}

impl EnvMode {
    fn environment(self, id: &'static str, tools: &Tools) -> Result<Vec<(&'static str, OsString)>, Failure> {
        let require = |path: Option<&Path>, variable| path.filter(|path| !path.is_empty()).map(|path| path.as_os_str().to_owned()).ok_or(Failure::MissingTool { id, variable });
        let package = || ("CARGO_RESOLVER_FEATURE_UNIFICATION", OsString::from("package"));
        let stable = || {
            Ok::<_, Failure>([
                ("RUSTC", require(tools.rustc.as_deref(), "RUSTC_STABLE")?),
                ("CARGO_ENCODED_RUSTFLAGS", OsString::new()),
                ("CARGO_BUILD_FINGERPRINT", OsString::from("mtime")),
                package(),
            ])
        };
        match self {
            Self::Default => Ok(Vec::new()),
            Self::PackageUnification => Ok(vec![package()]),
            Self::SyncedPython => Ok(vec![("UV_NO_SYNC", OsString::from("1"))]),
            Self::StableCheck => Ok(iter::chain(stable()?, [("INSTA_UPDATE", OsString::from("no"))]).collect()),
            Self::StableClippy => {
                let driver = require(tools.clippy_driver.as_deref(), "CLIPPY_DRIVER_STABLE")?;
                Ok(iter::chain(stable()?, [("RUSTC_WORKSPACE_WRAPPER", driver)]).collect())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Passed,
    Failed,
    Blocked,
}

// --- [MODELS] --------------------------------------------------------------------------

struct Step {
    program: &'static str,
    args: &'static [&'static str],
}

impl Step {
    fn run(&self, id: &'static str, root: &Path, env: &[(&'static str, OsString)]) -> Result<(), Failure> {
        let Self { program, args } = *self;
        let Output { status, stdout, stderr } = Command::new(program)
            .args(args)
            .current_dir(root)
            .env_remove("UV_PROJECT_ENVIRONMENT")
            .env_remove("UV_PROJECT")
            .envs(env.iter().map(|(key, value)| (*key, value)))
            .output()
            .map_err(|source| Failure::Started { id, program, source })?;
        status.success().then_some(()).ok_or_else(|| {
            let streams = [stdout, stderr].map(String::from_utf8_lossy_owned);
            let detail = streams.iter().map(|text| text.trim_end()).filter(|text| !text.is_empty()).collect::<Vec<_>>().join("\n");
            Failure::Exited { id, program, arguments: args.join(" "), status, detail }
        })
    }
}

enum Action {
    Commands(&'static [Step]),
    Build(&'static [Step]),
    XtaskCheck,
}

struct TaskSpec {
    id: &'static str,
    deps: &'static [&'static str],
    env: EnvMode,
    action: Action,
}

impl TaskSpec {
    const fn uses_target(&self) -> bool { matches!(self.action, Action::Build(_)) }

    fn run(&self, root: &Path, tools: &Tools) -> TaskOutcome {
        let started = Instant::now();
        let result = match &self.action {
            Action::Commands(steps) | Action::Build(steps) =>
                self.env.environment(self.id, tools).map_err(NEVec::new).and_then(|env| steps.iter().map(|step| step.run(self.id, root, &env)).collect::<Validated<(), _>>().ok()),
            Action::XtaskCheck => crate::run(crate::Command::Check, root).map_err(|source| NEVec::new(Failure::Check { id: self.id, source: Box::new(source) })),
        };
        TaskOutcome { duration_ms: started.elapsed().as_millis(), result }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Tools {
    pub(crate) rustc: Option<PathBuf>,
    pub(crate) clippy_driver: Option<PathBuf>,
}

#[derive(Default)]
struct DagState {
    pending: Vec<&'static TaskSpec>,
    reports: BTreeMap<&'static str, TaskReport>,
    failures: Vec<Failure>,
}

impl DagState {
    fn record(&mut self, report: TaskReport, stream: &mut dyn Write) {
        let TaskReport { id, status, duration_ms, diagnostics } = &report;
        let printed = match status {
            Status::Passed => writeln!(stream, "[PASS] {id} ({duration_ms} ms)"),
            Status::Failed => writeln!(stream, "[FAIL] {id} ({duration_ms} ms)\n{}", diagnostics.join("\n")),
            Status::Blocked => writeln!(stream, "[BLOCKED] {id} by {}", diagnostics.join(", ")),
        };
        match printed {
            Ok(()) => (),
            Err(source) if source.kind() == io::ErrorKind::BrokenPipe => (),
            Err(source) => self.failures.push(Failure::Progress { id, source }),
        }
        self.reports.insert(*id, report);
    }

    fn next_runnable(&mut self, target_busy: bool, stderr: &mut dyn Write) -> Option<&'static TaskSpec> {
        loop {
            let spec = self.pending.extract_if(.., |spec| (!target_busy || !spec.uses_target()) && spec.deps.iter().all(|dep| self.reports.contains_key(dep))).next()?;
            let blocked = spec.deps.iter().filter_map(|dep| self.reports.get(dep)).filter(|report| report.status != Status::Passed).map(|report| report.id.to_owned()).collect::<Vec<_>>();
            if blocked.is_empty() {
                return Some(spec);
            }
            self.record(TaskReport { id: spec.id, status: Status::Blocked, duration_ms: 0, diagnostics: blocked }, stderr);
        }
    }

    fn record_outcome(&mut self, id: &'static str, outcome: TaskOutcome, stdout: &mut dyn Write, stderr: &mut dyn Write) {
        let TaskOutcome { duration_ms, result } = outcome;
        let Err(failures) = result else { return self.record(TaskReport { id, status: Status::Passed, duration_ms, diagnostics: Vec::new() }, stdout) };
        let diagnostics = failures
            .iter()
            .map(|failure| {
                let cause = std::error::Report::new(failure);
                let Failure::Exited { id: _, program: _, arguments: _, status: _, detail } = failure else { return cause.to_string() };
                format!("{cause}\n{detail}")
            })
            .collect();
        self.failures.extend(failures);
        self.record(TaskReport { id, status: Status::Failed, duration_ms, diagnostics }, stderr);
    }
}

impl From<Failure> for XtaskError {
    fn from(value: Failure) -> Self { Self::Gate(NEVec::new(value)) }
}

#[derive(Debug, Serialize)]
struct TaskReport {
    id: &'static str,
    status: Status,
    duration_ms: u128,
    diagnostics: Vec<String>,
}

#[derive(Debug, Serialize)]
struct Report {
    host: &'static str,
    tasks: Vec<TaskReport>,
}

struct TaskOutcome {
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
    #[error("gate task `{id}`: `{program} {arguments}` exited with {status}")]
    Exited { id: &'static str, program: &'static str, arguments: String, status: ExitStatus, detail: String },
    #[error("gate task `{id}` failed")]
    Check { id: &'static str, source: Box<XtaskError> },
    #[error("gate task `{id}` requires `{variable}`; enter the project dev shell")]
    MissingTool { id: &'static str, variable: &'static str },
    #[error("could not schedule all gate tasks")]
    Schedule,
    #[error("gate task `{id}` worker panicked")]
    Panicked { id: &'static str, source: JoinError },
    #[error("could not report progress for gate task `{id}`")]
    Progress { id: &'static str, source: io::Error },
    #[error("could not write gate report `{path}`", path = path.display())]
    Report { path: PathBuf, source: io::Error },
    #[error("could not encode gate report")]
    Encode(#[from] serde_json::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run_gate(only: &[String], json_report: Option<&Path>, tools: &Tools, root: &Path, stdout: &mut dyn Write, stderr: &mut dyn Write) -> Result<(), XtaskError> {
    const TASKS: &[TaskSpec] = &[
        TaskSpec { id: "fetch", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { program: "cargo", args: &["fetch", "--locked"] }]) },
        TaskSpec { id: "pnpm", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { program: "pnpm", args: &["install", "--frozen-lockfile"] }]) },
        TaskSpec { id: "uv", deps: &["fetch"], env: EnvMode::Default, action: Action::Build(&[Step { program: "dev-setup", args: &["uv"] }]) },
        TaskSpec { id: "tsc", deps: &["pnpm"], env: EnvMode::Default, action: Action::Commands(&[Step { program: "pnpm", args: &["exec", "tsc", "--build", "tests/fixtures", "live-tests"] }]) },
        TaskSpec { id: "oxlint", deps: &["tsc"], env: EnvMode::Default, action: Action::Commands(&[Step { program: "pnpm", args: &["exec", "oxlint"] }]) },
        TaskSpec {
            id: "ruff",
            deps: &["uv"],
            env: EnvMode::SyncedPython,
            action: Action::Commands(&[Step { program: "uv", args: &["run", "--directory", "packages/python/zirbana", "ruff", "check"] }]),
        },
        TaskSpec {
            id: "ty",
            deps: &["uv"],
            env: EnvMode::SyncedPython,
            action: Action::Commands(&[Step { program: "uv", args: &["run", "--directory", "packages/python/zirbana", "ty", "check", "--project", "../../.."] }]),
        },
        TaskSpec { id: "pytest", deps: &["uv"], env: EnvMode::SyncedPython, action: Action::Commands(&[Step { program: "uv", args: &["run", "--directory", "packages/python/zirbana", "pytest"] }]) },
        TaskSpec {
            id: "insta",
            deps: &["fetch", "tsc", "uv"],
            env: EnvMode::SyncedPython,
            action: Action::Build(&[Step {
                program: "cargo",
                args: &["insta", "test", "--workspace", "--test-runner", "nextest", "--check", "--unreferenced", "reject", "--disable-nextest-doctest"],
            }]),
        },
        TaskSpec { id: "fmt", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { program: "cargo", args: &["fmt", "--all", "--check"] }]) },
        TaskSpec { id: "xtask", deps: &[], env: EnvMode::Default, action: Action::XtaskCheck },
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
        TaskSpec { id: "tombi", deps: &[], env: EnvMode::Default, action: Action::Commands(&[Step { program: "tombi", args: &["lint"] }]) },
        TaskSpec { id: "deny", deps: &["fetch"], env: EnvMode::Default, action: Action::Commands(&[Step { program: "cargo", args: &["deny", "check", "-D", "warnings"] }]) },
        TaskSpec { id: "shear", deps: &["fetch"], env: EnvMode::Default, action: Action::Commands(&[Step { program: "cargo", args: &["shear", "--deny-warnings"] }]) },
        TaskSpec { id: "clippy", deps: &["fetch"], env: EnvMode::Default, action: Action::Build(&[Step { program: "cargo", args: &["clippy", "--locked", "--workspace", "--all-targets"] }]) },
        TaskSpec {
            id: "clippy-worker",
            deps: &["fetch"],
            env: EnvMode::PackageUnification,
            action: Action::Build(&[Step { program: "cargo", args: &["clippy", "--locked", "-p", "zirbana-worker", "--all-targets"] }]),
        },
        TaskSpec {
            id: "clippy-stable",
            deps: &["fetch"],
            env: EnvMode::StableClippy,
            action: Action::Build(&[
                Step { program: "cargo", args: &["check", "--locked", "-p", "zirbana-worker", "--all-targets"] },
                Step { program: "cargo", args: &["check", "--locked", "-p", "zirbana-worker", "--all-targets", "--features", "postgres"] },
            ]),
        },
        TaskSpec {
            id: "nextest-stable",
            deps: &["fetch"],
            env: EnvMode::StableCheck,
            action: Action::Build(&[
                Step { program: "cargo", args: &["nextest", "run", "--locked", "-p", "zirbana-worker-tests"] },
                Step { program: "cargo", args: &["nextest", "run", "--locked", "-p", "zirbana-worker-tests", "--features", "postgres"] },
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
            action: Action::Build(&[Step { program: "cargo", args: &["doc", "--locked", "--workspace", "--no-deps", "--document-private-items"] }]),
        },
        TaskSpec {
            id: "musl",
            deps: &["fetch"],
            env: EnvMode::Default,
            action: Action::Build(&[Step {
                program: "cargo-zigbuild",
                args: &["check", "--locked", "--workspace", "--all-targets", "--target", "x86_64-unknown-linux-musl", "--target", "aarch64-unknown-linux-musl"],
            }]),
        },
    ];

    let mut selected = BTreeSet::new();
    let mut pending = only.iter().map(|raw| raw.trim()).collect::<Vec<_>>();
    while let Some(name) = pending.pop() {
        let task = TASKS.iter().find(|spec| spec.id == name).ok_or_else(|| Failure::UnknownTask { name: name.to_owned() })?;
        if selected.insert(task.id) {
            pending.extend(task.deps);
        }
    }
    let mut state = DagState { pending: TASKS.iter().filter(|spec| only.is_empty() || selected.contains(spec.id)).collect(), ..DagState::default() };
    let max_workers = thread::available_parallelism().map(NonZero::get)?;

    Builder::new_current_thread().build()?.block_on(async {
        // Cargo locks the same target directory for these builds. Dylint uses its own.
        let mut workers = JoinMap::new();
        loop {
            while workers.len() < max_workers
                && let Some(spec) = state.next_runnable(workers.keys().any(|&(_, building)| building), stderr)
            {
                let (root, tools) = (root.to_owned(), tools.clone());
                workers.spawn_blocking((spec.id, spec.uses_target()), move || spec.run(&root, &tools));
            }
            let Some(((id, _), result)) = workers.join_next().await else { break };
            let outcome = result.unwrap_or_else(|source| TaskOutcome { duration_ms: 0, result: Err(NEVec::new(Failure::Panicked { id, source })) });
            state.record_outcome(id, outcome, stdout, stderr);
        }
    });
    state.failures.extend((!state.pending.is_empty()).then_some(Failure::Schedule));

    let write_report = |path: &Path| {
        let report_error = |source| Failure::Report { path: path.to_path_buf(), source };
        if let Some(parent) = path.parent().filter(|parent| !parent.is_empty()) {
            fs_err::create_dir_all(parent).map_err(report_error)?;
        }
        let mut json = serde_json::to_string_pretty(&Report { host: std::env::consts::OS, tasks: state.reports.into_values().collect() }).map_err(Failure::Encode)?;
        json.push('\n');
        fs_err::write(path, json).map_err(report_error)
    };
    state.failures.extend(json_report.and_then(|path| write_report(path).err()));

    NEVec::try_from_vec(state.failures).map_or(Ok(()), |errors| Err(XtaskError::Gate(errors)))
}
