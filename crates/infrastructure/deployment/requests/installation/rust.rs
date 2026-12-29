use core::iter;
use std::collections::BTreeSet;

use itertools::Itertools;
use zirbana::project::Version;
use zirbana_build::{Application, Content, Dockerfile, Ecosystem};

use super::{Remote, Starter, StarterApp};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn definition(Starter { backend, apps, remote }: &Starter) -> String {
    let apps = apps.iter().map(app).collect_vec();
    let domain = remote.iter().find_map(|remote| remote.domain.as_ref());
    let imports = iter::chain(["Backend", "app", "backend", "local"], apps.iter().flat_map(|(names, _)| names).copied())
        .chain(remote.iter().flat_map(|_| ["environment", "machine", "ssh"]))
        .chain(domain.into_iter().flat_map(|_| ["external_zone", "ingress"]))
        .collect::<BTreeSet<_>>();
    let server = remote.iter().format_with("", |Remote { ssh, .. }, out| {
        let user = ssh.user.iter().format_with("", |user, out| out(&format_args!(".user({})", quote(user))));
        let port = ssh.port.iter().format_with("", |port, out| out(&format_args!(".port({port})")));
        out(&format_args!("    let server = machine(\"server\", ssh().host({}){user}{port});\n\n", quote(&ssh.host)))
    });
    let environments = remote.iter().format_with("", |Remote { environment, domain, .. }, out| {
        let public = domain.iter().format_with("", |domain, out| out(&format_args!(".ingress(ingress(&server)).zone(external_zone({}))", quote(domain))));
        out(&format_args!("\n        .environments([environment({}).machines([&server]){public}])", quote(environment)))
    });
    format!(
        r#"---
[package]
edition = "2024"

[dependencies]
zirbana-declarations = "{version}"
---

use zirbana_declarations::{{{imports}}};

fn main() -> Backend {{
{server}    backend({backend})
        .apps([
{apps}        ]){environments}
        .local(local())
}}
"#,
        version = Version::VERSION,
        imports = imports.into_iter().format(", "),
        backend = quote(backend),
        apps = apps.iter().format_with("", |(_, app), out| out(&format_args!("            {app},\n")))
    )
}

// --- [DECLARATIONS]

fn quote(text: impl AsRef<str>) -> String { format!("{:?}", text.as_ref()) }

fn app(StarterApp { id, source, entry, port }: &StarterApp) -> (Vec<&'static str>, String) {
    let (builder, path, binary) = match source {
        Content::Application(Application { ecosystem: Ecosystem::Node { folder, .. }, .. }) => ("node", folder, None),
        Content::Application(Application { ecosystem: Ecosystem::Python { folder }, .. }) => ("python", folder, None),
        Content::Application(Application { ecosystem: Ecosystem::Rust { folder, binary }, .. }) => ("rust", folder, binary.as_ref()),
        Content::Application(Application { ecosystem: Ecosystem::Dotnet { project }, .. }) => ("dotnet", project, None),
        Content::Dockerfile(Dockerfile { path, .. }) => ("dockerfile", path, None),
        Content::Files { folder, .. } => ("files", folder, None),
    };
    let binary = binary.iter().format_with("", |binary, out| out(&format_args!(".bin({})", quote(binary))));
    let entry = entry.as_ref().map(|entry| format!(".entry([{}])", entry.iter().map(quote).format(", ")));
    let process = iter::chain(entry, port.map(|port| format!(".port({port})"))).reduce(|before, field| format!("{before}{field}"));
    let processes = process.iter().format_with("", |fields, out| out(&format_args!(".process(\"web\", Process::new(){fields})")));
    let declaration = format!("app({}, {builder}({}){binary}){processes}", quote(id), quote(format!("./{}", path.display())));
    (iter::chain([builder], process.as_ref().map(|_| "Process")).collect(), declaration)
}
