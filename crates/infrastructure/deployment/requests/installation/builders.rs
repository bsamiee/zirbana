use core::{fmt::Display, iter};
use std::collections::BTreeSet;

use heck::{ToLowerCamelCase, ToSnakeCase};
use itertools::Itertools;
use serde_json::Value;
use zirbana_build::{Application, Content, Dockerfile, Ecosystem};

use super::{Remote, Starter, StarterApp};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Syntax {
    name: fn(&str) -> String,
    options: (&'static str, &'static str, &'static str),
    key: (&'static str, &'static str),
    import: (&'static str, &'static str),
    binding: &'static str,
    export: &'static str,
    end: &'static str,
}

impl Syntax {
    pub(super) fn definition(&self, Starter { backend, apps, remote }: &Starter) -> String {
        let &Self { name, import: (open, close), binding, export, end, .. } = self;
        let apps = apps.iter().map(|app| self.app(app)).collect_vec();
        let routed = remote.as_ref().and_then(|remote| remote.domain.as_ref());
        let imports = iter::chain(["app", "backend", "local"], apps.iter().map(|&(builder, _)| builder))
            .chain(remote.iter().flat_map(|_| ["environment", "machine", "ssh"]))
            .chain(routed.into_iter().flat_map(|_| ["ingress", "external_zone"]))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(name)
            .format(", ");
        let machine = remote.as_ref().map_or_else(String::new, |Remote { ssh, .. }| {
            let options = iter::once(("host", quote(&ssh.host))).chain(ssh.user.as_ref().map(|user| ("user", quote(user)))).chain(ssh.port.map(|port| ("port", port.to_string())));
            let access = self.call("ssh", [], options);
            format!("{binding}machine(\"server\", {access}){end}\n\n")
        });
        let environment = remote.as_ref().map(|Remote { environment, domain, .. }| {
            let zone = domain.as_ref().map(|domain| ("zone", self.call("external_zone", [quote(domain)], None)));
            let declarations = iter::chain([quote(environment), "server".to_owned()], domain.as_ref().map(|_| "ingress(server)".to_owned()));
            self.call("environment", declarations, zone)
        });
        let declarations = apps.iter().map(|(_, text)| text.as_str()).chain(["local()"]).chain(environment.as_deref());
        let declared = declarations.format_with("", |text, out| out(&format_args!("    {text},\n")));
        format!("{open}{imports}{close}\n\n{machine}{export}backend(\n    {},\n{declared}){end}\n", quote(backend))
    }

    fn app(&self, StarterApp { id, source, entry, port }: &StarterApp) -> (&'static str, String) {
        let (builder, path, binary) = match source {
            Content::Application(Application { ecosystem: Ecosystem::Node { folder, .. }, .. }) => ("node", folder, None),
            Content::Application(Application { ecosystem: Ecosystem::Python { folder }, .. }) => ("python", folder, None),
            Content::Application(Application { ecosystem: Ecosystem::Rust { folder, binary }, .. }) => ("rust", folder, binary.as_ref()),
            Content::Application(Application { ecosystem: Ecosystem::Dotnet { project }, .. }) => ("dotnet", project, None),
            Content::Dockerfile(Dockerfile { path, .. }) => ("dockerfile", path, None),
            Content::Files { folder, .. } => ("files", folder, None),
        };
        let source = self.call(builder, [quote(format!("./{}", path.display()))], binary.map(|binary| ("bin", quote(binary))));
        let entry = entry.as_ref().map(|entry| self.field("entry", format_args!("[{}]", entry.iter().map(quote).format(", "))));
        let process = iter::chain(entry, port.map(|port| self.field("port", port))).reduce(|before, field| format!("{before}, {field}"));
        let processes = process.map(|fields| ("processes", format!("{{ {} }}", self.field("web", format_args!("{{ {fields} }}")))));
        (builder, self.call("app", [quote(id), source], processes))
    }

    fn field(&self, name: &str, value: impl Display) -> String {
        let (open, separator) = self.key;
        format!("{open}{name}{separator}{value}")
    }

    fn call<'key>(&self, builder: &str, arguments: impl IntoIterator<Item = String>, values: impl IntoIterator<Item = (&'key str, String)>) -> String {
        let (open, separator, close) = self.options;
        let mut values = values.into_iter().peekable();
        let options = values.peek().is_some().then(|| {
            let fields = values.format_with(", ", |(key, value), out| out(&format_args!("{key}{separator}{value}")));
            format!("{open}{fields}{close}")
        });
        format!("{}({})", (self.name)(builder), iter::chain(arguments, options).format(", "))
    }
}

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const TYPESCRIPT: Syntax = Syntax {
    name: str::to_lower_camel_case,
    options: ("{ ", ": ", " }"),
    key: ("", ": "),
    import: ("import { ", " } from 'zirbana';"),
    binding: "const server = ",
    export: "export default ",
    end: ";",
};

pub(super) const PYTHON: Syntax =
    Syntax { name: str::to_snake_case, options: ("", "=", ""), key: ("\"", "\": "), import: ("from zirbana import ", ""), binding: "server = ", export: "project = ", end: "" };

// --- [OPERATIONS] ----------------------------------------------------------------------

fn quote(text: impl AsRef<str>) -> String { Value::from(text.as_ref()).to_string() }
