use core::iter;
use std::collections::{BTreeSet, HashSet};

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::Itertools;
use strum::VariantArray;
use zirbana::resource::connection::{Audience, Encoding, Interface};
use zirbana_bindings::format_source;
use zirbana_bindings::python::{Spelling, blocks, documentation, identifier, union};

use crate::access::{Access, Entry, Fixtures, Form, LIBRARY, Library, MessageType, WHOLE, request_words, unions};
use crate::reader::{Files, Layout};

// --- [MODULES] -------------------------------------------------------------------------

mod clients;
mod queries;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LAYOUT: Layout = Layout {
    folder: "app_resources",
    reader: "__init__.py",
    library: "zirbana",
    copies_fixtures: true,
    sources: || vec![("connections.py", library()), ("clients.py", document(clients::LIBRARY, clients::TYPES))],
    render,
};

const SPELLING: Spelling = Spelling { json: "object", is_deferred: false, .. };

// --- [TYPES] ---------------------------------------------------------------------------

struct Names {
    connections: &'static str,
    members: HashSet<String>,
}

impl Names {
    fn connection(&self, name: &str) -> python::Tokens { quote!($(python::import(self.connections, name))) }

    fn record(&self, interface: Interface, message: Option<&MessageType>) -> python::Tokens {
        let record = self.connection(&interface.to_string());
        quote!($record$(message.map(|message| -> python::Tokens { quote!([$(python::import(".messages", message.name.as_str()))]) })))
    }

    fn entry(&self, entry: &Entry<'_>) -> python::Tokens {
        match &entry.form {
            Form::Setting(encoding @ (Encoding::Secret | Encoding::Port)) => self.connection(scalar(*encoding)),
            Form::Setting(encoding @ (Encoding::Text | Encoding::Integer | Encoding::Flag)) => class(scalar(*encoding), &self.members),
            Form::Connection { interface, message, .. } => self.record(*interface, message.as_ref()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

fn render(access: &Access<'_>) -> Vec<Files> {
    let connections = (access.library == Library::Embedded).then(|| access.beside("connections.py", connections(&access.heading("Connections"), &access.interfaces(), access.audience, iter::empty())));
    let messages = access.messages.declared().map(|types| access.beside("messages.py", module(access, "Messages", &blocks(SPELLING.declarations(types)))));
    access.files(reader(access), [connections, messages], queries::render, clients::render)
}

fn library() -> String {
    let unions = unions().map(|(capability, members)| -> (String, python::Tokens) {
        let members = union(members.into_iter().map(|member| quote!($(member.to_string())[Payload])));
        (capability.to_string(), quote!(type $(capability.to_string())[Payload = object] = $members))
    });
    let table = quote! {
        CONNECTIONS: Mapping[str, type] = {
            $(for (word, interface) in request_words() => $(quoted(word)): $(interface.to_string()),$['\r'])
        }
        $(documentation("Record that each word of a request gives, such as `postgres`."))
    };
    connections(LIBRARY, &Interface::VARIANTS.iter().copied().collect(), Audience::Server, unions.chain([("CONNECTIONS".to_owned(), table)]))
}

// --- [TEXT]

fn document(heading: &str, body: &str) -> String {
    const DIRECTIVES: &str = "# flake8: noqa\n# fmt: off";
    format!("\"\"\"{heading}\"\"\"\n\n{DIRECTIVES}\n\n{body}")
}

fn module(access: &Access<'_>, content: &str, body: &python::Tokens) -> String { document(&access.heading(content), &format_source(body)) }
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

fn connections(heading: &str, interfaces: &BTreeSet<Interface>, audience: Audience, others: impl Iterator<Item = (String, python::Tokens)>) -> String {
    let declared = interfaces.iter().map(|&interface| (interface.to_string(), connection(interface, audience))).chain(others);
    let (names, declarations): (Vec<_>, Vec<_>) = declared.unzip();
    let exports = names.into_iter().chain(["App", "Fixture", "Port", "Program", "Secret", "Unconnected"].map(str::to_owned)).sorted();
    let body = blocks(declarations.into_iter().chain([quote!(__all__ = [$(for name in exports join (, ) => $(quoted(name)))])]));
    document(heading, &format!("{}\n{}", include_str!("python/reading.py"), format_source(&body)))
}

fn connection(interface: Interface, audience: Audience) -> python::Tokens {
    let carries_messages = !audience.capabilities(interface).is_empty();
    quote! {
        @dataclass(frozen=True, slots=True, kw_only=True)
        class $(interface.to_string())$(if carries_messages { (Generic[Message]) }):
            $(documentation(interface.description()))
            $['\n']
            $(for (property, field) in audience.fields(interface) =>
                $(AsSnakeCase(property.to_string()).to_string()): $(scalar(field.encoding))$(if property.is_nullable() { $[' ']| None })
                $(documentation(field.description.unwrap_or_default()))
                $['\r']
            )
            $(interface.role().map(|role| -> python::Tokens { quote!(role: ClassVar[Literal[$(quoted(role))]] = $(quoted(role))) }))
            $(if carries_messages =>
                message: Mapping[str, object] | None = None
                $(documentation("JSON Schema of its messages, whose type is `Message`. `None` where the definition declares none."))
            )
    }
}

// --- [RESOURCES]

fn reader(access: &Access<'_>) -> String {
    let names = &Names {
        connections: match access.library {
            Library::Embedded => ".connections",
            Library::Referenced => "zirbana.connections",
        },
        members: access.entries.iter().map(|entry| identifier(entry.key.as_ref())).collect(),
    };
    let input = &quote!(values: $(python::import("collections.abc", "Mapping"))[str, str] | None = None, /);
    let entries = &access.entries.iter().map(|entry| (identifier(entry.key.as_ref()), names.entry(entry), entry)).collect_vec();
    let loads = &python::import("json", "loads");
    let tokens: python::Tokens = quote! {
        $("\n")_PROGRAM = $(names.connection("Program"))($(quoted(access.app.as_ref())), {
            $(for (entry, message) in access.message_types() => $(quoted(entry.variable.as_ref())): $loads($(raw_text(&message.schema.to_string()))),$['\r'])
        })
        $("\n\n")@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True)
        class Resources:
            $(documentation(&access.description()))
            $['\n']
            $(for (name, form, _) in entries => $name: $form$['\r'])
        $("\n\n")def resources($input) -> Resources:
            $(documentation(WHOLE))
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
    let leases = access.leases().map(|(entry, interface, message, request)| (identifier(entry.key.as_ref()), entry, names.record(interface, message), raw_text(request)));
    let leases = &leases.collect_vec();
    let processes = processes.iter().map(|(name, interface)| {
        let record = interface.map_or_else(|| "Unconnected".to_owned(), |interface| interface.to_string());
        (identifier(name.as_ref()), names.connection(&record), name)
    });
    quote! {
        $("\n\n")_LOCAL = $loads($(raw_text(local)))
        $("\n\n")class _Leases:
            $(documentation("Resources of the app."))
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
            $(documentation("Processes of the app that keep running."))
            $['\n']
            $(for (name, record, key) in processes => $name = $fixture(program=_PROGRAM, record=$record, key=$(quoted(key.as_ref())))$['\r'])
        $("\n\n")class fixtures:
            $(documentation("What a test leases with `fixture` of the Zirbana SDK: a resource, several together, or `app` with its processes."))
            $['\n']
            $(for (name, ..) in leases.iter().filter(|(name, ..)| name != "app") => $name = _Leases.$name$['\r'])
            app = $(names.connection("App"))(app=$(quoted(access.app.as_ref())), resources=_Leases, processes=_Processes)
    }
}
