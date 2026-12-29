use core::future::{pending, ready};
use core::{fmt, iter, time::Duration};
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::{env, io};

use clap::ValueEnum;
use futures::FutureExt;
use futures::future::{BoxFuture, join_all};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tokio::{io::stderr, process::Command, task::spawn_blocking};
use zirbana_build::ecosystems::PackageManager;
use zirbana_code_hosts::actions::workflow::{Expression, Step};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Condition, Lock};
use zirbana_terminal::process::{self, CommandOutput, Streams, line};

use super::{EvaluationError, unread};
use crate::host::Host;
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const DECLARATIONS: &str = "ZIRBANA_DEFINITION_CRATE";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema, ValueEnum)]
#[serde(rename_all = "lowercase")]
#[value(rename_all = "lower")]
pub enum Language {
    TypeScript,
    Python,
    CSharp,
    Rust,
}

impl fmt::Display for Language {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "`{}`", self.file()) }
}

pub(super) struct Runtime {
    file: &'static str,
    pub(super) program: &'static str,
    arguments: fn(&OsStr, &OsStr) -> Vec<OsString>,
    unset: &'static [&'static str],
    variables: fn() -> Vec<(&'static str, &'static str)>,
    pub(super) lock: fn(PathBuf) -> BoxFuture<'static, io::Result<Option<Lock>>>,
    evaluator: Evaluator,
    installation: fn(&Path) -> Result<Option<Installation>, DeploymentError>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Evaluator {
    pub(crate) setup: fn() -> Vec<Step>,
    pub(crate) asset: &'static str,
    pub(crate) folder: &'static str,
    pub(crate) install: &'static str,
    pub(crate) variable: (&'static str, &'static str),
}

struct Installation {
    program: String,
    arguments: Vec<String>,
    programs: Option<&'static str>,
}

impl Language {
    pub(super) const fn runtime(self) -> Runtime {
        match self {
            Self::TypeScript => Runtime {
                file: "backend.ts",
                program: "node",
                arguments: |output, file| {
                    const LOAD: &str = r#"import { pathToFileURL } from "node:url";
const evaluator = process.env.ZIRBANA_EVALUATOR ?? "zirbana/evaluation";
const file = ["/", "./", "../"].some(prefix => evaluator.startsWith(prefix));
await import(file ? pathToFileURL(evaluator) : evaluator);"#;
                    ["--permission-audit", "--input-type=module", "--eval", LOAD].into_iter().map(OsStr::new).chain([output, file]).map(OsStr::to_owned).collect()
                },
                unset: &["NODE_OPTIONS"],
                variables: Vec::new,
                lock: |_| ready(Ok(None)).boxed(),
                evaluator: Evaluator {
                    setup: || {
                        let version = Expression::variable("DELIVERY_NODE_VERSION").or(&Expression::literal("27"));
                        let node = [("node-version", version.embedded()), ("package-manager-cache", "false".to_owned())];
                        vec![
                            Step::uses("actions/setup-node@8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce", node),
                            Step { name: Some("Install Corepack".to_owned()), ..Step::run("npm install --global corepack\ncorepack enable".to_owned()) },
                            Step::uses("oven-sh/setup-bun@0c5077e51419868618aeaa5fe8019c62421857d6", []),
                        ]
                    },
                    asset: "zirbana-$ENGINE_VERSION.tgz",
                    folder: "npm",
                    install: r#"mkdir "$evaluator"
tar -xzf "$packages/zirbana-$ENGINE_VERSION.tgz" --strip-components=1 -C "$evaluator""#,
                    variable: ("ZIRBANA_EVALUATOR", "$evaluator/dist/evaluation.js"),
                },
                installation: |folder| {
                    let manager = PackageManager::of(folder)?;
                    Ok(manager.map(|manager| Installation {
                        program: manager.to_string(),
                        arguments: match manager {
                            PackageManager::Pnpm | PackageManager::Bun => ["install", "--frozen-lockfile"].as_slice(),
                            PackageManager::Yarn => &["install", "--immutable"],
                            PackageManager::Npm => &["ci"],
                        }
                        .iter()
                        .map(|&argument| argument.to_owned())
                        .collect(),
                        programs: None,
                    }))
                },
            },
            Self::Python => Runtime {
                file: "backend.py",
                program: "python3",
                arguments: |output, file| ["-m", "zirbana.evaluation"].into_iter().map(OsStr::new).chain([output, file]).map(OsStr::to_owned).collect(),
                unset: &["PYTHONSAFEPATH", "PYTHONINSPECT"],
                variables: Vec::new,
                lock: |_| ready(Ok(None)).boxed(),
                evaluator: Evaluator {
                    setup: || {
                        let version = Expression::variable("DELIVERY_UV_VERSION").or(&Expression::literal("latest"));
                        vec![Step::uses("astral-sh/setup-uv@36300bab3f61b84e19f32b6bd26b7897f3c7e951", [("version", version.embedded()), ("enable-cache", "false".to_owned())])]
                    },
                    asset: "zirbana-*.whl",
                    folder: "wheels/engine-${ENGINE_ASSET#zirbana-}",
                    install: r#"UV_PYTHON_BIN_DIR="$bundle" uv python install --default 3.15
uv pip install --python "$bundle/python3" --target "$evaluator" --no-index --find-links "$packages" "zirbana==$ENGINE_VERSION""#,
                    variable: ("PYTHONPATH", "$evaluator"),
                },
                installation: |folder| {
                    let lock = existing(fs_err::metadata(folder.join("uv.lock")))?.filter(Metadata::is_file);
                    Ok(lock.map(|_| Installation { program: "uv".to_owned(), arguments: ["sync", "--locked"].map(str::to_owned).into(), programs: Some(".venv/bin") }))
                },
            },
            Self::CSharp => Runtime {
                file: "backend.cs",
                program: "dotnet",
                arguments: |output, file| {
                    const OPTIONS: [&str; 5] = ["run", "--no-launch-profile", "--property:PublishAot=false", "--property:DeterministicSourcePaths=false", "--file"];
                    OPTIONS.into_iter().map(OsStr::new).chain([file, OsStr::new("--"), output]).map(OsStr::to_owned).collect()
                },
                unset: &[],
                variables: || vec![("DOTNET_NOLOGO", "1")],
                lock: |folder| Lock::acquire_if_async(folder, Access::Exclusive, Condition::Exists).boxed(),
                evaluator: Evaluator {
                    setup: || {
                        let version = Expression::variable("DELIVERY_DOTNET_VERSION").or(&Expression::literal("11.0.x"));
                        vec![Step::uses("actions/setup-dotnet@0f4a354dd5547a28c70b7853dbd95d5b67886e73", [("dotnet-version", version.embedded())])]
                    },
                    asset: "Zirbana.Definition.*.nupkg",
                    folder: "nuget",
                    install: "",
                    variable: ("RestoreAdditionalProjectSources", "$packages"),
                },
                installation: |_| {
                    Ok(Some(Installation { program: "dotnet".to_owned(), arguments: ["restore", "--property:PublishAot=false", "backend.cs"].map(str::to_owned).into(), programs: None }))
                },
            },
            Self::Rust => Runtime {
                file: "backend.rs",
                program: "cargo",
                arguments: |output, file| {
                    let programs = setting("build.target-dir", &Path::new(output).join("target"));
                    script().chain(programs).map(OsString::from).chain([file, output].map(OsStr::to_owned)).collect()
                },
                unset: &["CARGO_TARGET_DIR"],
                variables: || {
                    vec![("RUSTUP_TOOLCHAIN", toolchain()), ("CARGO_RESOLVER_LOCKFILE_PATH", ".zirbana/Cargo.lock"), ("CARGO_BUILD_BUILD_DIR", "{cargo-cache-home}/build/{workspace-path-hash}")]
                },
                lock: |_| ready(Ok(None)).boxed(),
                evaluator: Evaluator {
                    setup: || {
                        let installation = format!(
                            r#"export PATH="$HOME/.cargo/bin:$PATH"
type -P rustup >/dev/null || curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
rustup toolchain install {} --profile minimal
printf '%s\n' "$HOME/.cargo/bin" >>"$GITHUB_PATH""#,
                            toolchain()
                        );
                        vec![Step { name: Some("Install Rust".to_owned()), ..Step::run(installation) }]
                    },
                    asset: "zirbana-declarations-*.crate",
                    folder: "cargo",
                    install: r#"mkdir "$evaluator"
tar -xzf "$packages"/zirbana-declarations-*.crate --strip-components=1 -C "$evaluator""#,
                    variable: (DECLARATIONS, "$evaluator"),
                },
                installation: |_| {
                    let arguments = script().chain(["build", "--manifest-path", "backend.rs"].map(str::to_owned)).collect();
                    Ok(Some(Installation { program: "cargo".to_owned(), arguments, programs: None }))
                },
            },
        }
    }

    #[must_use]
    pub const fn file(self) -> &'static str { self.runtime().file }

    pub(crate) const fn evaluator(self) -> Evaluator { self.runtime().evaluator }

    pub(super) fn configure(self, command: &mut Command, output: &Path) {
        let Runtime { file, arguments, unset, variables, .. } = self.runtime();
        command.args(arguments(output.as_os_str(), file.as_ref())).envs(variables());
        unset.iter().for_each(|variable| {
            command.env_remove(variable);
        });
    }

    pub async fn project_at(directory: &Path) -> Result<(PathBuf, Option<Self>), DeploymentError> {
        let directory = fs_err::tokio::canonicalize(directory).await.map_err(|source| DeploymentError::from(source).during("resolve the project directory"))?;
        for folder in directory.ancestors() {
            if let Some(language) = Self::in_folder(folder).await? {
                return Ok((folder.to_owned(), Some(language)));
            }
        }
        Ok((directory, None))
    }

    async fn in_folder(folder: &Path) -> Result<Option<Self>, DeploymentError> {
        let reading = Self::value_variants().iter().map(async |language| {
            let file = existing(fs_err::tokio::metadata(folder.join(language.file())).await).map_err(unread)?;
            Ok::<_, DeploymentError>(file.filter(Metadata::is_file).map(|_| *language))
        });
        let languages = join_all(reading).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
        languages.into_iter().at_most_one().map_err(|languages| EvaluationError::Ambiguous { folder: folder.to_owned(), languages: languages.collect() }.into())
    }

    pub(crate) async fn detect(folder: &Path) -> Result<Self, DeploymentError> { Self::in_folder(folder).await?.ok_or_else(|| EvaluationError::Missing.into()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn toolchain() -> &'static str {
    const PINNED: &str = include_str!("../../../../rust-toolchain.toml");
    PINNED.lines().find_map(|line| line.strip_prefix("channel")?.split('"').nth(1)).unwrap_or("nightly")
}

fn setting(key: &str, value: &Path) -> [String; 2] { ["--config".to_owned(), format!("{key}={}", Value::from(value.display().to_string()))] }

fn script() -> impl Iterator<Item = String> {
    let declarations = env::var_os(DECLARATIONS).map(|folder| setting("patch.crates-io.zirbana-declarations.path", Path::new(&folder)));
    iter::chain(["-Zscript".to_owned()], setting("build.target", Path::new("host-tuple"))).chain(declarations.into_iter().flatten())
}

pub(crate) async fn install(host: Host, withheld: &[&str]) -> Result<Host, DeploymentError> {
    let (language, folder) = (Language::detect(&host.root).await?, host.root.clone());
    let Runtime { installation, variables, .. } = language.runtime();
    let installation = spawn_blocking(move || installation(&folder)).await.map_err(io::Error::from)??;
    let Some(Installation { program, arguments, programs }) = installation else {
        tracing::warn!(definition = language.file(), "no definition lockfile in the commit, using installed packages");
        return Ok(host);
    };
    let search = |programs| env::join_paths(iter::chain([host.root.join(programs)], env::split_paths(&host.path)));
    let path = programs.map(search).transpose().map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during("add the installed packages to PATH"))?;
    let mut command = Command::new(&program);
    command.current_dir(&host.root).args(&arguments).envs(variables()).env("PATH", &host.path).env("YARN_NODE_LINKER", "node-modules");
    iter::chain(withheld, &["NODE_ENV", "UV_PROJECT_ENVIRONMENT"]).for_each(|variable| {
        command.env_remove(variable);
    });
    let streams = Streams::Copied { input: None, stdout: &mut stderr(), stderr: &mut stderr() };
    let ended = process::run(command, streams, Duration::ZERO, pending::<!>()).await.map_err(|source| DeploymentError::foreign(FailureClass::Unavailable, source));
    let installed = ended.and_then(|Ok(status)| {
        let output = CommandOutput { status, stdout: Vec::new(), stderr: Vec::new() };
        output.success(|| line(iter::chain([&program], &arguments))).map_err(|source| DeploymentError::foreign(FailureClass::Refused, source))
    });
    installed.map_err(|error| error.during(format!("install the definition's packages with {program}")))?;
    Ok(Host { path: path.unwrap_or_else(|| host.path.clone()), ..host })
}
