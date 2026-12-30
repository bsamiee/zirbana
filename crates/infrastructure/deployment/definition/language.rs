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
use zirbana_terminal::process::{self, CommandError, ExitStatus, Streams, line};

use self::{csharp::CSharp, python::Python, rust::Rust, typescript::TypeScript};
use super::starter::Starter;
use super::{EvaluationError, unread};
use crate::host::Host;
use crate::{DeploymentError, FailureClass};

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
    pub(super) const fn runtime(self) -> &'static dyn Runtime {
        match self {
            Self::TypeScript => &TypeScript,
            Self::Python => &Python,
            Self::CSharp => &CSharp,
            Self::Rust => &Rust,
        }
    }

    #[must_use]
    pub fn file(self) -> &'static str { self.runtime().file() }

    pub(crate) fn sdk_variable(self) -> &'static str { self.runtime().sdk_variable() }

    // --- [STARTERS]

    pub(crate) const fn of(content: &Content) -> Self {
        match content {
            Content::Application(Application { ecosystem: Ecosystem::Python { .. }, .. }) => Self::Python,
            Content::Application(Application { ecosystem: Ecosystem::Dotnet { .. }, .. }) => Self::CSharp,
            Content::Application(Application { ecosystem: Ecosystem::Rust { .. }, .. }) => Self::Rust,
            Content::Application(Application { ecosystem: Ecosystem::Node { .. }, .. }) | Content::Dockerfile(_) | Content::Files { .. } => Self::TypeScript,
        }
    }

    pub(crate) fn starter(self, starter: &Starter, folder: &Path) -> String { self.runtime().starter(starter, folder) }

    pub(crate) fn exclude(self, folder: &Path) -> io::Result<BTreeSet<PathBuf>> { self.runtime().exclude(folder) }

    // --- [PROJECTS]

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

    pub(super) async fn detect(folder: &Path) -> Result<Self, DeploymentError> { Self::in_folder(folder).await?.ok_or_else(|| EvaluationError::Missing.into()) }
}

// --- [RUNTIMES]

pub(super) trait Runtime: Sync {
    fn file(&self) -> &'static str;

    fn program(&self) -> &'static str;

    fn sdk_variable(&self) -> &'static str;

    fn evaluator(&self, output: &Path) -> Command;

    fn starter(&self, starter: &Starter, folder: &Path) -> String;

    fn exclude(&self, _: &Path) -> io::Result<BTreeSet<PathBuf>> { Ok(BTreeSet::new()) }

    fn installer(&self, project: &Path) -> Result<Option<Installer>, DeploymentError>;

    fn install_state(&self, _: &Host) -> Vec<PathBuf> { Vec::new() }

    fn install_locks(&self, _: &Host) -> Vec<PathBuf> { Vec::new() }

    fn build_lock(&self, _: &Path) -> Option<PathBuf> { None }
}

pub(super) struct Installer {
    command: Command,
    programs: Option<PathBuf> = None,
}

impl dyn Runtime {
    pub(super) async fn ready(&self, host: &Host) -> Result<Option<Lock>, DeploymentError> {
        for path in self.install_locks(host) {
            let install = LockFile::existing(&path);
            if install.is_locked()? {
                tracing::info!(definition = self.file(), lock = %path.display(), "an install is changing the packages of the definition, so its evaluation waits");
            }
            existing(install.lock_async(Access::Shared).await).map_err(|source| DeploymentError::from(source).during("wait for the install of the definition's packages"))?;
        }
        let Some(output) = self.build_lock(&host.root) else { return Ok(None) };
        let building = LockFile::existing(output).lock_async(Access::Exclusive).await;
        existing(building).map_err(|source| DeploymentError::from(source).during("wait for another evaluation of the definition"))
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
    let installer = spawn_blocking(move || runtime.installer(&project)).await.map_err(io::Error::from)??;
    let Some(Installer { mut command, programs }) = installer else {
        tracing::warn!(definition = runtime.file(), "no definition lockfile in the commit, using installed packages");
        return Ok(host);
    };
    let path = env::join_paths(iter::chain(programs, env::split_paths(&host.path)));
    let path = path.map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during("add the installed packages to PATH"))?;
    let words = line(iter::chain([command.as_std().get_program()], command.as_std().get_args()));
    withheld.iter().for_each(|variable| {
        command.env_remove(variable);
    });
    command.current_dir(&host.root).env("PATH", &host.path);
    let streams = Streams::Copied { input: None, stdout: &mut stderr(), stderr: &mut stderr() };
    let ended = process::run(command, streams, Duration::ZERO, pending::<!>()).await.map_err(|source| DeploymentError::foreign(FailureClass::Unavailable, source));
    let installed = ended.and_then(|Ok(status)| match status {
        ExitStatus::Exited(0) => Ok(()),
        ExitStatus::Exited(_) | ExitStatus::Signalled(_) => Err(DeploymentError::foreign(FailureClass::Refused, CommandError { command: words, status, diagnostic: String::new() })),
    });
    installed.map_err(|error| error.during("install the packages of the definition"))?;
    Ok(Host { path, ..host })
}
