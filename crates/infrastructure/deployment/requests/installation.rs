use core::{fmt, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use heck::ToKebabCase;
use itertools::{Either, Itertools};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tempfile::Builder;
use zirbana::machine::Ssh;
use zirbana::names::{self, Domain, Folder, Name, UserName};
use zirbana::reference::LOCAL;
use zirbana_build::{Application, Content, Dockerfile, Ecosystem, WorkingTree};
use zirbana_filesystem::existing;

use crate::host::{Host, Run};
use crate::{DeploymentError, Language};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Init {
    #[arg(long, help = "Backend name, using the directory name when omitted")]
    pub name: Option<Name>,
    #[arg(long, value_enum, help = "Definition language, using Python for a Python-only project")]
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
    pub backend: Name,
    pub apps: BTreeMap<Name, PathBuf>,
    pub skipped: BTreeMap<PathBuf, String>,
    pub environment: Option<Name>,
    pub domain: Option<Domain>,
}

impl fmt::Display for Installation {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Wrote {}", self.file.display())?;
        self.apps.iter().try_for_each(|(name, source)| writeln!(out, "  {name} from {}", source.display()))?;
        self.skipped.iter().try_for_each(|(path, reason)| writeln!(out, "  skipped {}: {reason}", path.display()))?;
        self.domain.iter().try_for_each(|domain| writeln!(out, "Point {domain} at the deployment machine before applying"))
    }
}

struct Remote {
    ssh: Ssh,
    environment: Name,
    domain: Option<Domain>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
    let selected = app.as_ref().map(|path| path.strip_prefix(".").unwrap_or(path));
    let projects = run.bounded(async || Ok::<_, DeploymentError>(WorkingTree::read(root).await?.discover(selected).await?)).await?;
    let (found, skipped): (Vec<_>, BTreeMap<_, _>) = projects.into_iter().partition_map(|(path, candidate)| match candidate {
        Ok(candidate) => Either::Left((path, candidate)),
        Err(error) => Either::Right((path, Report::new(error).to_string())),
    });
    (!found.is_empty()).ok_or_else(|| {
        let faults = skipped.iter().format_with("\n", |(path, error), out| out(&format_args!("  {}: {error}", path.display())));
        let location = selected.map_or_else(String::new, |folder| format!(" at `{}`", folder.display()));
        refused(format!("found no runnable project{location}. Supply a project with a start command and lockfile, a Dockerfile, or `--app public` for a separate folder with index.html\n{faults}"))
    })?;
    (port.is_none() || found.len() == 1).ok_or_else(|| refused("choose one app with `app` before stating its port".to_owned()))?;
    let language = language.unwrap_or_else(|| {
        let python = found.iter().all(|(_, candidate)| matches!(candidate.content, Content::Application(Application { ecosystem: Ecosystem::Python { .. }, .. })));
        if python { Language::Python } else { Language::TypeScript }
    });
    let backend = name.map_or_else(|| project_name(filename(root).unwrap_or_default(), root), Ok)?;
    let mut used = BTreeSet::new();
    let apps = found
        .into_iter()
        .map(|(path, candidate)| {
            let label = match &candidate.content {
                Content::Application(application) if !application.project.is_empty() => application.project.as_str(),
                _ => path.parent().and_then(filename).unwrap_or(backend.as_ref()),
            };
            let base = project_name(label, &path)?;
            let numbered = (2..=u32::MAX).filter_map(|index| format!("{base}-{index}").parse().or_else(|_| format!("app-{index}").parse()).ok());
            let id = iter::once(base.clone()).chain(numbered).find(|id| used.insert(id.clone())).ok_or_else(|| refused(format!("could not name the app at `{}`", path.display())))?;
            let entry = candidate.entry.map(|entry| ("entry".to_owned(), json!(entry)));
            let process = Map::from_iter(iter::chain(entry, port.map(|port| ("port".to_owned(), json!(port)))));
            let options = (!process.is_empty()).then(|| ("processes", json!({ "web": process }).to_string()));
            let (builder, source) = source(language, candidate.content);
            let declaration = call(language, "app", [quote(id.as_ref()), source], options);
            Ok::<_, DeploymentError>((id, path, builder, declaration))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let lines = apps.iter().map(|(_, _, _, source)| source.as_str());
    let sources = apps.iter().map(|(_, _, builder, _)| *builder);
    let text = render(language, &backend, lines, sources, remote.as_ref());
    let file = root.join(language.file());
    let output = file.clone();
    tokio::task::spawn_blocking(move || write(&output, &text)).await.map_err(io::Error::from)??;
    let (environment, domain) = remote.map_or((None, None), |Remote { environment, domain, .. }| (Some(environment), domain));
    Ok(Installation { file, backend, apps: apps.into_iter().map(|(id, path, ..)| (id, path)).collect(), skipped, environment, domain })
}

fn filename(path: &Path) -> Option<&str> { path.file_name().and_then(std::ffi::OsStr::to_str) }

fn project_name(text: &str, path: &Path) -> Result<Name, DeploymentError> {
    let name = text.rsplit('/').next().unwrap_or_default().to_kebab_case();
    name.parse().or_else(|_| Name::derived(&zirbana::literal!(Name, "app"), &path.display().to_string(), None)).map_err(DeploymentError::from)
}

fn source(language: Language, content: Content) -> (&'static str, String) {
    let (builder, path, binary) = match content {
        Content::Application(Application { ecosystem: Ecosystem::Node { folder, .. }, .. }) => ("node", folder, None),
        Content::Application(Application { ecosystem: Ecosystem::Python { folder }, .. }) => ("python", folder, None),
        Content::Application(Application { ecosystem: Ecosystem::Rust { folder, binary }, .. }) => ("rust", folder, binary),
        Content::Application(Application { ecosystem: Ecosystem::Dotnet { project }, .. }) => ("dotnet", project, None),
        Content::Dockerfile(Dockerfile { path, .. }) => ("dockerfile", path, None),
        Content::Files { folder, .. } => ("files", folder, None),
    };
    let source = quote(&format!("./{}", path.display()));
    (builder, call(language, builder, [source], binary.map(|binary| ("bin", quote(&binary)))))
}

fn call<'key>(language: Language, builder: &str, arguments: impl IntoIterator<Item = String>, values: impl IntoIterator<Item = (&'key str, String)>) -> String {
    let separator = match language {
        Language::TypeScript => ": ",
        Language::Python => "=",
    };
    let fields = values.into_iter().format_with(", ", |(key, value), out| out(&format_args!("{key}{separator}{value}"))).to_string();
    let options = (!fields.is_empty()).then(|| match language {
        Language::TypeScript => format!("{{ {fields} }}"),
        Language::Python => fields,
    });
    format!("{builder}({})", iter::chain(arguments, options).join(", "))
}

fn quote(text: &str) -> String { Value::String(text.to_owned()).to_string() }

fn render<'part>(language: Language, backend: &Name, apps: impl IntoIterator<Item = &'part str>, sources: impl IntoIterator<Item = &'part str>, remote: Option<&Remote>) -> String {
    let zone_builder = match language {
        Language::TypeScript => "externalZone",
        Language::Python => "external_zone",
    };
    let routed = remote.and_then(|remote| remote.domain.as_ref());
    let imports = iter::chain(["app", "backend", "local"], sources)
        .chain(remote.into_iter().flat_map(|_| ["environment", "machine", "ssh"]))
        .chain(routed.into_iter().flat_map(|_| ["ingress", zone_builder]))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .join(", ");
    let (imports, binding, export, end) = match language {
        Language::TypeScript => (format!("import {{ {imports} }} from 'zirbana';"), "const server = ", "export default ", ";"),
        Language::Python => (format!("from zirbana import {imports}"), "server = ", "project = ", ""),
    };
    let machine = remote.map_or_else(String::new, |Remote { ssh, .. }| {
        let options = iter::once(("host", quote(ssh.host.as_ref()))).chain(ssh.user.as_ref().map(|user| ("user", quote(user.as_ref())))).chain(ssh.port.map(|port| ("port", port.to_string())));
        let access = call(language, "ssh", [], options);
        format!("{binding}machine(\"server\", {access}){end}\n\n")
    });
    let environment = remote.map(|Remote { environment, domain, .. }| {
        let destination = domain.as_ref().map(|domain| ("zone", format!("{zone_builder}({})", quote(domain.as_ref()))));
        let declarations = iter::chain([quote(environment.as_ref()), "server".to_owned()], domain.as_ref().map(|_| "ingress(server)".to_owned()));
        call(language, "environment", declarations, destination)
    });
    let line = |text: &str| format!("    {text},\n");
    let declared = iter::chain(apps, ["local()"]).map(line).chain(environment.as_deref().map(line)).collect::<String>();
    format!("{imports}\n\n{machine}{export}backend(\n    {},\n{declared}){end}\n", quote(backend.as_ref()))
}

fn vacant(root: &Path) -> Result<(), DeploymentError> {
    [Language::TypeScript, Language::Python].into_iter().try_for_each(|language| {
        let path = root.join(language.file());
        existing(fs_err::symlink_metadata(&path))?.is_none().ok_or_else(|| DeploymentError::Destination { name: path.display().to_string(), reason: "a definition already exists there".to_owned() })
    })
}

fn write(path: &Path, text: &str) -> Result<(), DeploymentError> {
    let root = path.parent().unwrap_or_else(|| Path::new("."));
    let folder = fs_err::File::open(root)?;
    folder.file().lock()?;
    vacant(root)?;
    let mut file = Builder::new().permissions(std::fs::Permissions::from_mode(0o666)).tempfile_in(root)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(io::Error::from)?;
    Ok(folder.sync_all()?)
}
