use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use heck::ToKebabCase;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::Builder;
use zirbana::machine::Ssh;
use zirbana::names::{self, Domain, Folder, Name, UserName};
use zirbana::reference::LOCAL;
use zirbana_build::{Application, Content, Ecosystem, WorkingTree};
use zirbana_filesystem::existing;

use crate::DeploymentError;
use crate::definition::Language;
use crate::host::{Host, Run};

// --- [MODULES] -------------------------------------------------------------------------

mod builders;
mod csharp;
mod rust;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Init {
    #[arg(long, help = "Backend name, using the directory name when omitted")]
    pub name: Option<Name>,
    #[arg(long, value_enum, help = "Definition language, using the one that all discovered projects share when omitted")]
    pub language: Option<Language>,
    #[arg(long, help = "Select an app by its project folder or manifest path within the directory")]
    pub app: Option<Folder>,
    #[arg(long, help = "Listening port of the only selected app")]
    pub port: Option<NonZero<u16>>,
    #[arg(long, help = "SSH hostname or IP address of the deployment machine")]
    pub host: Option<names::Host>,
    #[arg(long, requires = "host", help = "SSH login user of the deployment machine")]
    pub user: Option<UserName>,
    #[arg(long, requires = "host", help = "SSH port of the deployment machine")]
    pub ssh_port: Option<NonZero<u16>>,
    #[arg(long, requires = "host", help = "Environment name, using production when omitted")]
    pub environment: Option<Name>,
    #[arg(long, requires_all = ["host", "port"], help = "Public HTTP hostname whose DNS record you manage")]
    pub domain: Option<Domain>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Installation {
    pub file: PathBuf,
    pub excluded: BTreeSet<PathBuf>,
    pub backend: Name,
    pub apps: BTreeMap<Name, PathBuf>,
    pub skipped: BTreeMap<PathBuf, String>,
    pub environment: Option<Name>,
    pub domain: Option<Domain>,
}

impl fmt::Display for Installation {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Wrote {}", self.file.display())?;
        self.excluded.iter().try_for_each(|project| writeln!(out, "  excluded it from the build of {}", project.display()))?;
        self.apps.iter().try_for_each(|(name, source)| writeln!(out, "  {name} from {}", source.display()))?;
        self.skipped.iter().try_for_each(|(path, reason)| writeln!(out, "  skipped {}: {reason}", path.display()))?;
        self.domain.iter().try_for_each(|domain| writeln!(out, "Point {domain} at the deployment machine before applying"))
    }
}

struct Starter {
    backend: Name,
    apps: Vec<StarterApp>,
    remote: Option<Remote>,
}

impl Starter {
    fn definition(&self, language: Language, folder: &Path) -> String {
        match language {
            Language::TypeScript => builders::TYPESCRIPT.definition(self),
            Language::Python => builders::PYTHON.definition(self),
            Language::CSharp => csharp::definition(self, folder),
            Language::Rust => rust::definition(self),
        }
    }
}

struct StarterApp {
    id: Name,
    source: Content,
    entry: Option<NEVec<String>>,
    port: Option<NonZero<u16>>,
}

struct Remote {
    ssh: Ssh,
    environment: Name,
    domain: Option<Domain>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISCOVERY]

pub(super) async fn init(request: Init, run: &Run, host: &Host) -> Result<Installation, DeploymentError> {
    let Init { name, language, app, port, host: server, user, ssh_port, environment: destination, domain: public_name } = request;
    let root = &host.root;
    let refused = |reason: String| DeploymentError::Destination { name: root.display().to_string(), reason };
    let remote = match server {
        Some(server) => {
            let environment = destination.unwrap_or_else(|| zirbana::literal!(Name, "production"));
            (environment.as_ref() != LOCAL).ok_or_else(|| refused("choose another name for the deployment environment. `local` names this computer".to_owned()))?;
            (public_name.is_none() || port.is_some()).ok_or_else(|| refused("state the app's listening port to serve a public name".to_owned()))?;
            Some(Remote { ssh: Ssh { host: server, user, port: ssh_port }, environment, domain: public_name })
        }
        None if user.is_some() || ssh_port.is_some() || destination.is_some() || public_name.is_some() => return Err(refused("name the deployment machine with `host`".to_owned())),
        None => None,
    };
    let selected = app.as_deref();
    let (folder, projects) = run
        .bounded(async || {
            let directory = root.clone();
            let folder = tokio::task::spawn_blocking(move || vacant(directory)).await.map_err(io::Error::from)??;
            let projects = WorkingTree::read(root, None).await?.discover(selected).await?;
            Ok::<_, DeploymentError>((folder, projects))
        })
        .await?;
    let (found, skipped): (Vec<_>, BTreeMap<_, _>) = projects.into_iter().partition_map(|(path, candidate)| match candidate {
        Ok(candidate) => Either::Left((path, candidate)),
        Err(error) => Either::Right((path, Report::new(error).to_string())),
    });
    (!found.is_empty()).ok_or_else(|| {
        let faults = skipped.iter().format_with("\n", |(path, error), out| out(&format_args!("  {}: {error}", path.display())));
        let location = selected.map_or_default(|path| format!(" at `{}`", path.display()));
        refused(format!("found no runnable project{location}. Supply a project with a start command and lockfile, a Dockerfile, or `--app public` for a separate folder with index.html\n{faults}"))
    })?;
    (port.is_none() || found.len() == 1).ok_or_else(|| refused("choose one app with `app` before stating its port".to_owned()))?;
    let language = language.unwrap_or_else(|| {
        found
            .iter()
            .map(|(_, candidate)| match candidate.content {
                Content::Application(Application { ecosystem: Ecosystem::Python { .. }, .. }) => Language::Python,
                Content::Application(Application { ecosystem: Ecosystem::Dotnet { .. }, .. }) => Language::CSharp,
                Content::Application(Application { ecosystem: Ecosystem::Rust { .. }, .. }) => Language::Rust,
                Content::Application(Application { ecosystem: Ecosystem::Node { .. }, .. }) | Content::Dockerfile(_) | Content::Files { .. } => Language::TypeScript,
            })
            .all_equal_value()
            .unwrap_or(Language::TypeScript)
    });
    let backend = name.map_or_else(|| project_name(filename(root).unwrap_or_default()), Ok)?;
    let mut sources = BTreeMap::<Name, PathBuf>::new();
    let apps = found
        .into_iter()
        .map(|(path, candidate)| {
            let label = match &candidate.content {
                Content::Application(application) if !application.project.is_empty() => application.project.as_str(),
                _ => path.parent().and_then(filename).unwrap_or(backend.as_ref()),
            };
            let base = project_name(label)?;
            let id = sources.get_key_value(&base).map_or(Ok(base), |(taken, _)| {
                (2..=sources.len() + 1)
                    .filter_map(|index| Name::try_new(format!("{taken}-{index}")).or_else(|_| Name::try_new(format!("app-{index}"))).ok())
                    .find(|id| !sources.contains_key(id))
                    .ok_or_else(|| refused(format!("could not name the app at `{}`", path.display())))
            })?;
            sources.insert(id.clone(), path);
            Ok::<_, DeploymentError>(StarterApp { id, source: candidate.content, entry: candidate.entry, port })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let starter = Starter { backend, apps, remote };
    let written = tokio::task::spawn_blocking(move || {
        let excluded = match language {
            Language::CSharp => csharp::exclude(folder.path())?,
            Language::TypeScript | Language::Python | Language::Rust => BTreeSet::new(),
        };
        write(&folder, language, &starter.definition(language, folder.path())).map(|file| (file, excluded, starter))
    });
    let (file, excluded, starter) = written.await.map_err(io::Error::from)??;
    let (environment, domain) = starter.remote.map_or((None, None), |Remote { environment, domain, .. }| (Some(environment), domain));
    Ok(Installation { file, excluded, backend: starter.backend, apps: sources, skipped, environment, domain })
}

fn filename(path: &Path) -> Option<&str> { path.file_name().and_then(std::ffi::OsStr::to_str) }

fn project_name(text: &str) -> Result<Name, DeploymentError> {
    let name = text.rsplit('/').next().unwrap_or_default().to_kebab_case();
    Name::try_new(name).or_else(|_| Name::derived(&zirbana::literal!(Name, "app"), text, None)).map_err(DeploymentError::from)
}

// --- [DESTINATION]

fn vacant(root: PathBuf) -> Result<fs_err::File, DeploymentError> {
    let folder = fs_err::File::open(root)?;
    folder.try_lock().map_err(|source| DeploymentError::from(io::Error::from(source)).during(format!("initialize `{}`", folder.path().display())))?;
    Language::value_variants().iter().try_for_each(|language| {
        let path = folder.path().join(language.file());
        existing(fs_err::symlink_metadata(&path))?.is_none().ok_or_else(|| DeploymentError::Destination { name: path.display().to_string(), reason: "a definition already exists there".to_owned() })
    })?;
    Ok(folder)
}

fn write(folder: &fs_err::File, language: Language, text: &str) -> io::Result<PathBuf> {
    let path = folder.path().join(language.file());
    let mut file = Builder::new().permissions(std::fs::Permissions::from_mode(0o666)).tempfile_in(folder.path())?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist_noclobber(&path).map_err(io::Error::from)?;
    folder.sync_all()?;
    Ok(path)
}
