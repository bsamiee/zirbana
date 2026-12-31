use core::future::pending;
use core::{fmt, iter, time::Duration};
use std::collections::BTreeSet;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::{env, io};

use clap::ValueEnum;
use futures::future::join_all;
use itertools::Itertools;
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::{io::stderr, process::Command, task::spawn_blocking};
use zirbana_build::{Application, Content, Ecosystem};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Lock, LockFile};
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{self, CommandError, ExitStatus, line};

use super::starter::Starter;
use super::{EvaluationError, unread};
use crate::host::Host;
use crate::{DeploymentError, FailureClass, during};

// --- [MODULES] -------------------------------------------------------------------------

mod csharp;
mod python;
mod rust;
mod typescript;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LANGUAGES]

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

impl Language {
    pub(super) const fn runtime(self) -> &'static Runtime {
        match self {
            Self::TypeScript => &typescript::RUNTIME,
            Self::Python => &python::RUNTIME,
            Self::CSharp => &csharp::RUNTIME,
            Self::Rust => &rust::RUNTIME,
        }
    }

    pub const fn file(self) -> &'static str { self.runtime().file }

    pub(crate) const fn sdk_variable(self) -> &'static str { self.runtime().sdk_variable }

    // --- [STARTERS]

    pub(super) const fn of(content: &Content) -> Self {
        match content {
            Content::Application(Application { ecosystem: Ecosystem::Python { .. }, .. }) => Self::Python,
            Content::Application(Application { ecosystem: Ecosystem::Dotnet { .. }, .. }) => Self::CSharp,
            Content::Application(Application { ecosystem: Ecosystem::Rust { .. }, .. }) => Self::Rust,
            Content::Application(Application { ecosystem: Ecosystem::Node { .. }, .. }) | Content::Dockerfile(_) | Content::Files(_) => Self::TypeScript,
        }
    }

    // --- [PROJECTS]

    pub async fn project_at(directory: &Path) -> Result<(PathBuf, Option<Self>), DeploymentError> {
        let directory = fs_err::tokio::canonicalize(directory).await.map_err(during("resolve the project directory"))?;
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

    pub(super) async fn detect(folder: &Path) -> Result<Self, DeploymentError> { Self::in_folder(folder).await?.ok_or_else(|| EvaluationError::Missing.into()) }
}

// --- [RUNTIMES]

pub(super) struct Runtime {
    file: &'static str,
    pub(super) program: &'static str,
    sdk_variable: &'static str,
    pub(super) evaluator: fn(&Path) -> Command,
    pub(super) starter: fn(&Starter, &Path) -> String,
    pub(super) exclude: fn(&Path) -> io::Result<BTreeSet<PathBuf>> = |_| Ok(BTreeSet::new()),
    installer: fn(&Path) -> Result<Option<Installer>, DeploymentError>,
    pub(super) install_state: fn(&Host) -> Vec<PathBuf> = |_| Vec::new(),
    install_locks: fn(&Host) -> Vec<PathBuf> = |_| Vec::new(),
    build_lock: fn(&Path) -> Option<PathBuf> = |_| None,
}

pub(super) struct Installer {
    command: Command,
    programs: Option<PathBuf> = None,
}

impl Runtime {
    pub(super) async fn ready(&self, host: &Host) -> Result<Option<Lock>, DeploymentError> {
        for path in (self.install_locks)(host) {
            let install = LockFile::existing(&path);
            if install.is_locked()? {
                tracing::info!(definition = self.file, lock = %path.display(), "an install is changing the packages of the definition, so its evaluation waits");
            }
            existing(install.lock_async(Access::Shared).await).map_err(during("wait for the install of the definition's packages"))?;
        }
        let Some(output) = (self.build_lock)(&host.root) else { return Ok(None) };
        let building = LockFile::existing(output).lock_async(Access::Exclusive).await;
        existing(building).map_err(during("wait for another evaluation of the definition"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn repository_folders(project: &Path) -> Vec<&Path> {
    let is_repository = |folder: &&Path| [".git", ".jj"].iter().any(|store| fs_err::metadata(folder.join(store)).is_ok());
    let root = project.ancestors().find(is_repository).unwrap_or(project);
    project.ancestors().take_while(|folder| folder.starts_with(root)).collect()
}

pub(crate) async fn install(host: Host, withheld: &[&str]) -> Result<Host, DeploymentError> {
    let (runtime, project) = (Language::detect(&host.root).await?.runtime(), host.root.clone());
    let installer = spawn_blocking(move || (runtime.installer)(&project)).await.map_err(io::Error::from)??;
    let Some(Installer { mut command, programs }) = installer else {
        tracing::warn!(definition = runtime.file, "no definition lockfile in the commit, using installed packages");
        return Ok(host);
    };
    let path = env::join_paths(iter::chain(programs, env::split_paths(&host.path)));
    let path = path.map_err(|source| DeploymentError::reported(FailureClass::Refused, source).during("add the installed packages to PATH"))?;
    let words = line(iter::chain([command.as_std().get_program()], command.as_std().get_args()));
    withheld.iter().for_each(|variable| {
        command.env_remove(variable);
    });
    command.current_dir(&host.root).env("PATH", &host.path);
    let ended = process::run(command, Some(Console::new(stderr(), stderr())), Duration::ZERO, pending::<!>()).await.map_err(|source| DeploymentError::reported(FailureClass::Unavailable, source));
    let installed = ended.and_then(|Ok(status)| match status {
        ExitStatus::Exited(0) => Ok(()),
        ExitStatus::Exited(_) | ExitStatus::Signalled(_) => Err(DeploymentError::reported(FailureClass::Refused, CommandError { command: words, status, diagnostic: String::new() })),
    });
    installed.map_err(during("install the packages of the definition"))?;
    Ok(Host { path, ..host })
}
