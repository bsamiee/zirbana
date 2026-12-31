use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::Itertools;
use strum::VariantArray;
use zirbana::names::python_identifier;
use zirbana::resource::connection::{Encoding, Interface};
use zirbana_bindings::format_source;
use zirbana_bindings::python::{Spelling, blocks};

use crate::access::{Access, Audience, Entry, Fixtures, Form, LIBRARY, Library, WHOLE, request_words, unions};
use crate::errors::unwritten;
use crate::writer::{Content, Files, Layout, Writer};

// --- [MODULES] -------------------------------------------------------------------------

mod clients;
mod queries;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LAYOUT: Layout = Layout {
    folder: "app_resources",
    reader: "__init__.py",
    beside: &[(Content::Connections, "connections.py"), (Content::Messages, "messages.py"), (Content::Queries, "queries.py"), (Content::Clients, "clients/__init__.py")],
    copies_fixtures: true,
};

const DIRECTIVES: &str = "# flake8: noqa\n# fmt: off";

const SPELLING: Spelling = Spelling { json: "object", is_deferred: false };

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Python;

impl Writer for Python {
    fn layout(&self) -> &'static Layout { &LAYOUT }

    fn library(&self) -> String {
        let unions = unions().map(|(capability, members)| (capability.to_string(), members.iter().map(|member| format!("{member}[Payload]")).join(" | "))).collect_vec();
        let types = unions.iter().map(|(name, members)| format!("type {name}[Payload = object] = {members}")).join("\n");
        let words = request_words().map(|(word, interface)| format!("    \"{word}\": {interface},\n")).join("");
        let table = format!("CONNECTIONS: Mapping[str, type] = {{\n{words}}}\n{}", docstring("Record that each word of a request gives, such as `postgres`."));
        let shared = unions.into_iter().map(|(name, _)| name).chain(["CONNECTIONS".to_owned()]);
        connections(LIBRARY, &Interface::VARIANTS.iter().copied().collect(), Audience::Server, [types, table], shared)
    }

    fn client_types(&self) -> Option<String> { Some(document(clients::LIBRARY, clients::TYPES)) }

    fn write(&self, content: Content, file: PathBuf, access: &Access<'_>) -> Files {
        Ok(match content {
            Content::Reader => vec![(file, reader(access))],
            Content::Connections => vec![(file, connections(&access.heading("Connections"), &access.interfaces(), access.audience, [], []))],
            Content::Messages => vec![(file, module(access, "Messages", &blocks(SPELLING.declarations(&access.messages.types))))],
            Content::Queries =>
                vec![(file.with_file_name("_queries.py"), document(&access.heading("Queries"), include_str!("python/queries.py"))), (file, queries::render(access).map_err(unwritten)?)],
            Content::Clients => clients::render(&file, access)?,
        })
    }
}

struct Names {
    connections: &'static str,
    members: HashSet<String>,
}

impl Names {
    fn connection(&self, name: &str) -> python::Tokens { quote!($(python::import(self.connections, name))) }

    fn setting(&self, encoding: Encoding) -> python::Tokens {
        match encoding {
            Encoding::Secret | Encoding::Port => self.connection(scalar(encoding)),
            Encoding::Text | Encoding::Integer | Encoding::Flag => class(scalar(encoding), &self.members),
        }
    }

    fn record(&self, interface: Interface, message: Option<&str>) -> python::Tokens {
        let record = self.connection(&interface.to_string());
        match message {
            Some(message) => quote!($record[$(python::import(".messages", message))]),
            None => record,
        }
    }

    fn entry(&self, entry: &Entry<'_>) -> python::Tokens {
        match &entry.form {
            Form::Setting(encoding) => self.setting(*encoding),
            Form::Connection(connection) => self.record(connection.interface, connection.message.as_ref().map(|message| message.name.as_str())),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [TEXT]

fn document(heading: &str, body: &str) -> String { format!("{}\n\n{DIRECTIVES}\n\n{body}", docstring(heading)) }

fn module(access: &Access<'_>, content: &str, body: &python::Tokens) -> String { document(&access.heading(content), &format_source(body)) }

fn docstring(text: &str) -> String { format!(r#""""{text}""""#) }

fn raw_text(text: &str) -> String { format!(r#"r"""{text}""""#) }

const fn scalar(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Text => "str",
        Encoding::Secret => "Secret",
        Encoding::Port => "Port",
        Encoding::Integer => "int",
        Encoding::Flag => "bool",
    }
}

fn class(path: &str, members: &HashSet<String>) -> python::Tokens {
    let (module, name) = path.rsplit_once('.').unwrap_or(("builtins", path));
    match module {
        _ if members.contains(name) => quote!($(python::import(module, name).with_alias(AsUpperCamelCase(name).to_string()))),
        "builtins" => quote!($name),
        _ => quote!($(python::import(module, name))),
    }
}

// --- [CONNECTIONS]

fn connections(heading: &str, interfaces: &BTreeSet<Interface>, audience: Audience, declared: impl IntoIterator<Item = String>, names: impl IntoIterator<Item = String>) -> String {
    let declarations = interfaces.iter().map(|&interface| connection(interface, audience)).chain(declared).join("\n\n\n");
    let common = ["App", "Fixture", "Port", "Program", "Secret", "Unconnected"].map(str::to_owned);
    let public = interfaces.iter().map(ToString::to_string).chain(names).chain(common).sorted().map(|name| format!("\"{name}\"")).join(", ");
    document(heading, &format!("{}\n\n{declarations}\n\n\n__all__ = [{public}]\n", include_str!("python/reading.py")))
}

fn connection(interface: Interface, audience: Audience) -> String {
    let carries_messages = !audience.capabilities(interface).is_empty();
    let fields = audience.fields(interface).map(|field| {
        let annotation = format!("{}{}", scalar(field.encoding), if field.property.is_nullable() { " | None" } else { "" });
        let documentation = field.description.map_or_default(|text| format!("\n    {}", docstring(text)));
        format!("    {}: {annotation}{documentation}\n", AsSnakeCase(field.property.to_string()))
    });
    let role = interface.role().map(|role| format!("    role: ClassVar[Literal[\"{role}\"]] = \"{role}\"\n"));
    let message = carries_messages.then(|| {
        let documentation = docstring("JSON Schema of its messages, whose type is `Message`. `None` where the definition declares none.");
        format!("    message: Mapping[str, object] | None = None\n    {documentation}\n")
    });
    let base = if carries_messages { "(Generic[Message])" } else { "" };
    let members = fields.chain(role).chain(message).join("");
    format!("@dataclass(frozen=True, slots=True, kw_only=True)\nclass {interface}{base}:\n    {}\n\n{}", docstring(interface.description()), members.trim_end())
}

// --- [RESOURCES]

fn reader(access: &Access<'_>) -> String {
    let names = &Names {
        connections: match access.library {
            Library::Embedded => ".connections",
            Library::Referenced => "zirbana.connections",
        },
        members: access.entries.iter().map(|entry| python_identifier(entry.key.as_ref())).collect(),
    };
    let input = &quote!(values: $(python::import("collections.abc", "Mapping"))[str, str] | None = None, /);
    let entries = &access.entries.iter().map(|entry| (python_identifier(entry.key.as_ref()), names.entry(entry), entry)).collect_vec();
    let schemas = access.entries.iter().filter_map(|entry| Some((entry.variable.as_ref(), &entry.connection()?.message.as_ref()?.schema)));
    let loads = &python::import("json", "loads");
    let tokens: python::Tokens = quote! {
        $("\n")_PROGRAM = $(names.connection("Program"))($(quoted(access.app.as_ref())), {
            $(for (variable, schema) in schemas => $(quoted(variable)): $loads($(raw_text(&schema.to_string()))),$['\r'])
        })
        $("\n\n")@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True)
        class Resources:
            $(docstring(&access.description()))
            $['\n']
            $(for (name, form, _) in entries => $name: $form$['\r'])
        $("\n\n")def resources($input) -> Resources:
            $(docstring(WHOLE))
            return _PROGRAM.read(Resources, "ZIRBANA", values)
        $(for (name, form, entry) in entries =>
            $("\n\n")def get_$name($input) -> $form:
                return _PROGRAM.read($form, $(quoted(entry.variable.as_ref())), values)
        )
        $(access.fixtures.as_ref().map(|declared| fixtures(access, names, declared)))
    };
    module(access, "Resources", &tokens)
}

fn fixtures(access: &Access<'_>, names: &Names, Fixtures { local, processes }: &Fixtures<'_>) -> python::Tokens {
    let (fixture, loads) = (&names.connection("Fixture"), &python::import("json", "loads"));
    let leases = access.leases().map(|(entry, connection, lease)| {
        let record = names.record(lease.interface, connection.message.as_ref().map(|message| message.name.as_str()));
        (python_identifier(entry.key.as_ref()), entry, record, raw_text(&lease.request))
    });
    let leases = &leases.collect_vec();
    let processes = processes.iter().map(|(name, interface)| {
        let record = interface.map_or_else(|| "Unconnected".to_owned(), |interface| interface.to_string());
        (python_identifier(name.as_ref()), names.connection(&record), name)
    });
    quote! {
        $("\n\n")_LOCAL = $loads($(raw_text(local)))
        $("\n\n")class _Leases:
            $(docstring("Resources of the app."))
            $['\n']
            $(for (name, entry, record, request) in leases =>
                $name = $fixture(
                    program=_PROGRAM,
                    record=$record,
                    key=$(quoted(entry.key.as_ref())),
                    variable=$(quoted(entry.variable.as_ref())),
                    request=$loads($request),
                    local=_LOCAL,
                )
                $['\r']
            )
        $("\n\n")class _Processes:
            $(docstring("Processes of the app that keep running."))
            $['\n']
            $(for (name, record, key) in processes => $name = $fixture(program=_PROGRAM, record=$record, key=$(quoted(key.as_ref())))$['\r'])
        $("\n\n")class fixtures:
            $(docstring("What a test leases with `fixture` of the Zirbana SDK: a resource, several together, or `app` with its processes."))
            $['\n']
            $(for (name, ..) in leases.iter().filter(|(name, ..)| name != "app") => $name = _Leases.$name$['\r'])
            app = $(names.connection("App"))(app=$(quoted(access.app.as_ref())), resources=_Leases, processes=_Processes)
    }
}
