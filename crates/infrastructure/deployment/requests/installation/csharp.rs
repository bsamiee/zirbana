use core::iter;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde_json::Value;
use zirbana::project::Version;
use zirbana_build::{Application, Content, Dockerfile, Ecosystem};
use zirbana_filesystem::{existing, replace};

use super::{Remote, Starter, StarterApp};
use crate::definition::Language;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn definition(Starter { backend, apps, remote }: &Starter, folder: &Path) -> String {
    let is_central = folder.ancestors().any(|folder| !matches!(existing(fs_err::metadata(folder.join("Directory.Packages.props"))), Ok(None)));
    let central = if is_central { "#:property ManagePackageVersionsCentrally=false\n" } else { "" };
    let server = remote.iter().format_with("", |Remote { ssh, .. }, out| {
        let user = ssh.user.as_ref().map(|user| format!("user: {}", quote(user)));
        let login = iter::chain([format!("host: {}", quote(&ssh.host))], user).chain(ssh.port.map(|port| format!("port: {port}")));
        out(&format_args!("var server = Machine(\"server\", Ssh({}));\n\n", login.format(", ")))
    });
    let environments = remote.iter().format_with("", |Remote { environment, domain, .. }, out| {
        let public = domain.iter().format_with("", |domain, out| out(&format_args!(", ingress: Ingress(server), zone: ExternalZone({})", quote(domain))));
        out(&format_args!("\n    environments: [Environment({}, machines: [server]{public})],", quote(environment)))
    });
    let apps = apps.iter().map(app).format_with("", |app, out| out(&format_args!("        {app},\n")));
    format!(
        "#:package Zirbana.Definition@{version}
{central}
using Zirbana.Definition;
using static Zirbana.Definition.Builders;

{server}return Backend({backend},
    apps: [
{apps}    ],{environments}
    local: Local()).Write(args);
",
        version = Version::VERSION,
        backend = quote(backend)
    )
}

pub(super) fn exclude(folder: &Path) -> io::Result<BTreeSet<PathBuf>> {
    let paths = fs_err::read_dir(folder)?.map(|entry| entry.map(|entry| entry.path())).collect::<io::Result<Vec<_>>>()?;
    let projects = paths.into_iter().filter(|path| path.extension().is_some_and(|extension| extension == "csproj"));
    projects.filter_map(|project| exclude_from(project).transpose()).collect()
}

fn exclude_from(project: PathBuf) -> io::Result<Option<PathBuf>> {
    const END: &str = "</Project>";
    let (file, text) = (Language::CSharp.file(), fs_err::read_to_string(&project)?);
    let Some((body, rest)) = text.rsplit_once(END).filter(|_| !text.contains(file)) else { return Ok(None) };
    let line = body.strip_suffix("\r\n").map_or("\n", |_| "\r\n");
    let excluded = format!("{body}  <ItemGroup>{line}    <Compile Remove=\"{file}\" />{line}  </ItemGroup>{line}{END}{rest}");
    replace(&project, None, excluded.as_bytes()).map(|()| Some(project))
}

// --- [DECLARATIONS]

fn quote(text: impl AsRef<str>) -> String { Value::from(text.as_ref()).to_string() }

fn app(StarterApp { id, source, entry, port }: &StarterApp) -> String {
    let (builder, path, binary) = match source {
        Content::Application(Application { ecosystem: Ecosystem::Node { folder, .. }, .. }) => ("Node", folder, None),
        Content::Application(Application { ecosystem: Ecosystem::Python { folder }, .. }) => ("Python", folder, None),
        Content::Application(Application { ecosystem: Ecosystem::Rust { folder, binary }, .. }) => ("Rust", folder, binary.as_ref()),
        Content::Application(Application { ecosystem: Ecosystem::Dotnet { project }, .. }) => ("Dotnet", project, None),
        Content::Dockerfile(Dockerfile { path, .. }) => ("Dockerfile", path, None),
        Content::Files { folder, .. } => ("Files", folder, None),
    };
    let binary = binary.iter().format_with("", |binary, out| out(&format_args!(", bin: {}", quote(binary))));
    let entry = entry.as_ref().map(|entry| format!("Entry = [{}]", entry.iter().map(quote).format(", ")));
    let fields = iter::chain(entry, port.map(|port| format!("Port = {port}"))).reduce(|before, field| format!("{before}, {field}"));
    let processes = fields.iter().format_with("", |fields, out| out(&format_args!(", processes: new() {{ [\"web\"] = new() {{ {fields} }} }}")));
    format!("App({}, {builder}({}{binary}){processes})", quote(id), quote(format!("./{}", path.display())))
}
