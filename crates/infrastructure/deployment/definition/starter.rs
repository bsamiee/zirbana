use core::fmt::{self, Display};
use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use heck::ToKebabCase;
use itertools::{Either, Itertools};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tempfile::Builder;
use tokio::task::spawn_blocking;
use zirbana::names::{self, Domain, Folder, Name, UserName};
use zirbana::reference::{Id, Kind};
use zirbana_build::{Application, Candidate, Content, Dockerfile, Ecosystem, WorkingTree};
use zirbana_filesystem::existing;

use super::Language;
use crate::DeploymentError;
use crate::errors::failure::report;
use crate::host::{Host, Run};
use crate::requests::describe;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
pub struct Choices {
    #[arg(long, help = "Backend name, using the directory name when omitted")]
    pub name: Option<Name>,
    #[arg(long, value_enum, help = "Definition language, using the one that all discovered projects share when omitted")]
    pub language: Option<Language>,
    #[arg(long, help = "Select an app by its project folder or manifest path within the directory")]
    pub app: Option<Folder>,
    #[arg(long, help = "Listening port of the only selected app")]
    pub port: Option<NonZero<u16>>,
    #[command(flatten)]
    #[schemars(description = "The machine to deploy to")]
    pub remote: Option<DeploymentServer>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = describe::<Self>)]
pub struct DeploymentServer {
    #[arg(long, required = false, help = "SSH hostname or IP address of the deployment machine")]
    pub host: names::Host,
    #[arg(long, requires = "host", help = "SSH login user of the deployment machine")]
    pub user: Option<UserName>,
    #[arg(long, requires = "host", help = "SSH port of the deployment machine")]
    pub ssh_port: Option<NonZero<u16>>,
    #[arg(long, requires = "host", help = "Environment name, using production when omitted")]
    pub environment: Option<Name>,
    #[arg(long, requires = "host", help = "Public HTTP hostname whose DNS record you manage")]
    pub domain: Option<Domain>,
}

impl DeploymentServer {
    fn machine(&self) -> Call {
        let options = iter::chain(self.user.as_ref().map(|user| ("user", Term::text(user))), self.ssh_port.map(|port| ("port", Term::Number(port))));
        let access = Call { builder: "ssh", keys: vec![Term::text(&self.host)], options: options.collect(), .. };
        Call { builder: "machine", keys: vec![Term::text("server"), Term::Call(access)], .. }
    }

    fn environment(&self, id: &Id<{ Kind::Environment }>) -> Call {
        let ingress = self.domain.as_ref().map(|_| Term::Call(Call { builder: "ingress", declared: vec![Term::Server], .. }));
        let zone = self.domain.as_ref().map(|domain| ("zone", Term::Call(Call { builder: "external_zone", keys: vec![Term::text(domain)], .. })));
        let declared = iter::chain([Term::Server], ingress).collect();
        Call { builder: "environment", keys: vec![Term::text(id.name())], declared, options: zone.into_iter().collect() }
    }
}

#[report]
pub struct Installation {
    pub file: PathBuf,
    pub excluded: BTreeSet<PathBuf>,
    pub backend: Name,
    pub apps: BTreeMap<Name, PathBuf>,
    pub skipped: BTreeMap<PathBuf, String>,
    pub environment: Option<Name>,
    pub domain: Option<Domain>,
}

impl Display for Installation {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Wrote {}", self.file.display())?;
        self.excluded.iter().try_for_each(|project| writeln!(out, "  excluded it from the build of {}", project.display()))?;
        self.apps.iter().try_for_each(|(name, source)| writeln!(out, "  {name} from {}", source.display()))?;
        self.skipped.iter().try_for_each(|(path, reason)| writeln!(out, "  skipped {}: {reason}", path.display()))?;
        self.domain.iter().try_for_each(|domain| writeln!(out, "Point {domain} at the deployment machine before applying"))
    }
}

pub(super) struct Starter {
    pub(super) backend: Name,
    pub(super) apps: Vec<Call>,
    pub(super) server: Option<Call>,
    pub(super) environment: Option<Call>,
}

pub(super) struct Call {
    pub(super) builder: &'static str,
    pub(super) keys: Vec<Term> = Vec::new(),
    pub(super) declared: Vec<Term> = Vec::new(),
    pub(super) options: Vec<(&'static str, Term)> = Vec::new(),
}

impl Call {
    pub(super) fn builders(&self) -> BTreeSet<&'static str> {
        let terms = iter::chain(&self.keys, &self.declared).chain(self.options.iter().map(|(_, term)| term));
        let within = terms.filter_map(|term| match term {
            Term::Call(call) => Some(call.builders()),
            Term::Text(_) | Term::Number(_) | Term::Words(_) | Term::Server | Term::Web(_) => None,
        });
        iter::chain([self.builder], within.flatten()).collect()
    }

    fn app(id: &Name, Candidate { content, entry }: &Candidate, port: Option<NonZero<u16>>) -> Self {
        let (_, builder, path, binary) = source(content);
        let source = Self { builder, keys: vec![Term::text(format_args!("./{}", path.display()))], options: binary.map(|binary| ("bin", Term::text(binary))).into_iter().collect(), .. };
        let entry = entry.as_ref().map(|entry| ("entry", Term::Words(entry.iter().cloned().collect())));
        let web = iter::chain(entry, port.map(|port| ("port", Term::Number(port)))).collect_vec();
        let processes = (!web.is_empty()).then_some(("processes", Term::Web(web)));
        Self { builder: "app", keys: vec![Term::text(id), Term::Call(source)], options: processes.into_iter().collect(), .. }
    }
}

pub(super) enum Term {
    Text(String),
    Number(NonZero<u16>),
    Words(Vec<String>),
    Server,
    Web(Vec<(&'static str, Self)>),
    Call(Call),
}

impl Term {
    fn text(text: impl Display) -> Self { Self::Text(text.to_string()) }
}

pub(super) struct Syntax {
    pub(super) name: fn(&str) -> String,
    pub(super) declared: (&'static str, &'static str) = ("", ""),
    pub(super) options: (&'static str, &'static str, &'static str),
    pub(super) web: (&'static str, &'static str),
    pub(super) field: (&'static str, &'static str) = ("", ": "),
}

impl Syntax {
    pub(super) fn parts(&self, Starter { backend, apps, server, environment }: &Starter) -> Parts {
        let builders = iter::chain(apps, server).chain(environment).flat_map(Call::builders).chain(["backend", "local"]).collect::<BTreeSet<_>>();
        Parts {
            imports: builders.into_iter().map(self.name).join(", "),
            server: server.as_ref().map(|server| self.call(server)),
            backend: quoted(backend),
            declared: iter::chain(apps, environment).chain([&Call { builder: "local", .. }]).format_with("", |call, out| out(&format_args!("    {},\n", self.call(call)))).to_string(),
        }
    }

    fn call(&self, Call { builder, keys, declared, options }: &Call) -> String {
        let written = |terms: &[Term]| terms.iter().map(|term| self.term(term)).join(", ");
        let ((first, last), (open, separator, close)) = (self.declared, self.options);
        let declared = (!declared.is_empty()).then(|| format!("{first}{}{last}", written(declared)));
        let options = (!options.is_empty()).then(|| format!("{open}{}{close}", options.iter().map(|(name, term)| format!("{name}{separator}{}", self.term(term))).format(", ")));
        let keys = (!keys.is_empty()).then(|| written(keys));
        format!("{}({})", (self.name)(builder), [keys, declared, options].into_iter().flatten().format(", "))
    }

    fn term(&self, term: &Term) -> String {
        match term {
            Term::Text(text) => quoted(text),
            Term::Number(number) => number.to_string(),
            Term::Words(words) => format!("[{}]", words.iter().map(quoted).format(", ")),
            Term::Server => "server".to_owned(),
            Term::Web(fields) => {
                let ((first, last), (open, separator)) = (self.web, self.field);
                format!("{first}{}{last}", fields.iter().map(|(name, term)| format!("{open}{}{separator}{}", (self.name)(name), self.term(term))).format(", "))
            }
            Term::Call(call) => self.call(call),
        }
    }
}

pub(super) struct Parts {
    pub(super) imports: String,
    pub(super) server: Option<String>,
    pub(super) backend: String,
    pub(super) declared: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Host {
    pub async fn initialize(&self, run: &Run, Choices { name, language, app, port, remote }: Choices) -> Result<Installation, DeploymentError> {
        let root = &self.root;
        let refused = |reason: String| DeploymentError::refused(root.display(), reason);
        let is_public = remote.as_ref().is_some_and(|remote| remote.domain.is_some());
        (port.is_some() || !is_public).ok_or_else(|| DeploymentError::refused("port", "state the port the app listens on, as `domain` leads visitors there"))?;
        let environment = remote.as_ref().map(|server| Id::parse_name(server.environment.as_ref().map_or("production", AsRef::as_ref))).transpose()?;
        let discovering = async || {
            let directory = root.clone();
            let folder = spawn_blocking(move || vacant(directory)).await.map_err(io::Error::from)??;
            Ok::<_, DeploymentError>((folder, WorkingTree::read(root, None).await?.discover(app.as_deref()).await?))
        };
        let (folder, projects) = run.bounded(discovering).await?;
        let (found, skipped): (Vec<_>, BTreeMap<_, _>) = projects.into_iter().partition_map(|(path, candidate)| match candidate {
            Ok(candidate) => Either::Left((path, candidate)),
            Err(error) => Either::Right((path, Report::new(error).to_string())),
        });
        match found.as_slice() {
            [] => {
                let faults = skipped.iter().format_with("\n", |(path, error), out| out(&format_args!("  {}: {error}", path.display())));
                let location = app.as_ref().map_or_default(|path| format!(" at `{}`", path.display()));
                return Err(refused(format!(
                    "found no runnable project{location}. Supply a project with a start command and lockfile, a Dockerfile, or `--app public` for a separate folder with index.html\n{faults}"
                )));
            }
            [_, _, ..] if port.is_some() => return Err(refused("choose one app with `app` before stating its port".to_owned())),
            [_, ..] => (),
        }
        let language = language.unwrap_or_else(|| found.iter().map(|(_, candidate)| source(&candidate.content).0).all_equal_value().unwrap_or(Language::TypeScript));
        let backend = name.map_or_else(|| project_name(filename(root).unwrap_or_default()), Ok)?;
        let mut sources = BTreeMap::<Name, PathBuf>::new();
        let apps = found.into_iter().map(|(path, candidate)| {
            let project = match &candidate.content {
                Content::Application(Application { project, .. }) => Some(project.as_str()).filter(|project| !project.is_empty()),
                Content::Dockerfile(_) | Content::Files(_) => None,
            };
            let base = project_name(project.or_else(|| path.parent().and_then(filename)).unwrap_or(backend.as_ref()))?;
            let numbered = (2..).filter_map(|index| format!("{base}-{index}").parse::<Name>().or_else(|_| format!("app-{index}").parse()).ok());
            let id = iter::chain([base.clone()], numbered).take(sources.len() + 1).find(|id| !sources.contains_key(id));
            let id = id.ok_or_else(|| refused(format!("could not name the app at `{}`", path.display())))?;
            let app = Call::app(&id, &candidate, port);
            sources.insert(id, path);
            Ok::<_, DeploymentError>(app)
        });
        let apps = apps.collect::<Result<_, _>>()?;
        let declared = remote.as_ref().zip(environment.as_ref()).map(|(server, id)| server.environment(id));
        let starter = Starter { backend: backend.clone(), apps, server: remote.as_ref().map(DeploymentServer::machine), environment: declared };
        let writing = spawn_blocking(move || {
            let excluded = (language.runtime().exclude)(folder.path())?;
            write(&folder, language, &(language.runtime().starter)(&starter, folder.path())).map(|file| (file, excluded))
        });
        let (file, excluded) = writing.await.map_err(io::Error::from)??;
        let (environment, domain) = (environment.map(|id| id.name().clone()), remote.and_then(|server| server.domain));
        Ok(Installation { file, excluded, backend, apps: sources, skipped, environment, domain })
    }
}

pub(super) fn quoted(text: impl AsRef<str>) -> String { Value::from(text.as_ref()).to_string() }

fn source(content: &Content) -> (Language, &'static str, &Path, Option<&String>) {
    match content {
        Content::Application(Application { ecosystem: Ecosystem::Node { folder, .. }, .. }) => (Language::TypeScript, "node", folder, None),
        Content::Application(Application { ecosystem: Ecosystem::Python { folder }, .. }) => (Language::Python, "python", folder, None),
        Content::Application(Application { ecosystem: Ecosystem::Rust { folder, binary }, .. }) => (Language::Rust, "rust", folder, binary.as_ref()),
        Content::Application(Application { ecosystem: Ecosystem::Dotnet { project }, .. }) => (Language::CSharp, "dotnet", project, None),
        Content::Dockerfile(Dockerfile { path, .. }) => (Language::TypeScript, "dockerfile", path, None),
        Content::Files(folder) => (Language::TypeScript, "files", folder, None),
    }
}

fn filename(path: &Path) -> Option<&str> { path.file_name().and_then(OsStr::to_str) }

fn project_name(text: &str) -> Result<Name, DeploymentError> {
    let name = text.rsplit('/').next().unwrap_or_default().to_kebab_case();
    name.parse::<Name>().or_else(|_| Name::derived(&zirbana::literal!(Name, "app"), text, None)).map_err(DeploymentError::from)
}

fn vacant(root: PathBuf) -> Result<fs_err::File, DeploymentError> {
    let folder = fs_err::File::open(root)?;
    folder.try_lock().map_err(|source| DeploymentError::from(io::Error::from(source)).during(format!("initialize `{}`", folder.path().display())))?;
    Language::value_variants().iter().try_for_each(|language| {
        let path = folder.path().join(language.file());
        existing(fs_err::symlink_metadata(&path))?.is_none().ok_or_else(|| DeploymentError::refused(path.display(), "a definition already exists there"))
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
