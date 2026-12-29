use std::collections::{BTreeSet, HashSet};

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::Itertools;
use strum::VariantArray;
use zirbana::names::python_identifier;
use zirbana::resource::connection::{Capability, Encoding, Interface};

use crate::discovery::Library;
use crate::variables::{Entry, LIBRARY, Record, VariableType, Variables, WHOLE, format_source, interfaces};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod messages;
#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MODULES]

fn module(variables: &Variables<'_>, content: &str, body: &python::Tokens) -> String { format!("{}\n\n# flake8: noqa\n# fmt: off\n\n{}", docstring(&variables.heading(content)), format_source(body)) }

fn docstring(text: &str) -> String { format!(r#""""{text}""""#) }

// --- [CONNECTIONS]

const CONNECTIONS: &str = include_str!("python/reading.py");

#[must_use]
pub fn library() -> String { connections(LIBRARY, &Record::shared().collect()) }

pub(crate) fn embedded_connections(variables: &Variables<'_>) -> String { connections(&variables.heading("Connections"), &variables.records) }

fn connections(heading: &str, records: &BTreeSet<Record>) -> String {
    let own = |interface: &Interface| records.contains(&Record { interface: *interface, public_only: false });
    let unions = Capability::VARIANTS.iter().filter_map(|capability| {
        let members = interfaces(*capability).filter(own).map(|interface| format!("{interface}[Payload]")).join(" | ");
        (!members.is_empty()).then(|| (capability.to_string(), format!("type {capability}[Payload = object] = {members}")))
    });
    let (names, unions): (Vec<_>, Vec<_>) = unions.unzip();
    let words = Interface::VARIANTS.iter().map(|interface| (interface.request_word(), interface.leased())).filter(|(_, leased)| own(leased));
    let words = words.filter_map(|(word, leased)| Some(format!("    \"{}\": {leased},\n", word?))).join("");
    let table = (!words.is_empty()).then(|| format!("CONNECTIONS: Mapping[str, type] = {{\n{words}}}\n{}", docstring("Record that each word of a request gives, such as `postgres`.")));
    let common = ["App", "Fixture", "Port", "Program", "Secret", "Unconnected"].into_iter().chain(table.is_some().then_some("CONNECTIONS")).map(str::to_owned);
    let public = records.iter().map(|record| record.interface.to_string()).chain(names).chain(common).sorted().map(|name| format!("\"{name}\"")).join(", ");
    let declarations = records.iter().map(|&record| connection(record)).chain((!unions.is_empty()).then(|| unions.join("\n"))).chain(table).join("\n\n\n");
    format!("{}\n\n# flake8: noqa\n# fmt: off\n\n{CONNECTIONS}\n\n{declarations}\n\n\n__all__ = [{public}]\n", docstring(heading))
}

fn connection(record: Record) -> String {
    let carries_messages = !record.capabilities().is_empty();
    let fields = record.fields().map(|field| {
        let annotation = format!("{}{}", scalar(field.encoding), if field.property.is_nullable() { " | None" } else { "" });
        let documentation = field.description.map_or_default(|text| format!("\n    {}", docstring(text)));
        format!("    {}: {annotation}{documentation}\n", AsSnakeCase(field.property.to_string()))
    });
    let role = record.interface.role().map(|role| format!("    role: ClassVar[Literal[\"{role}\"]] = \"{role}\"\n"));
    let message = carries_messages.then(|| {
        let documentation = docstring("JSON Schema of its messages, whose type is `Message`. `None` where the definition declares none.");
        format!("    message: Mapping[str, object] | None = None\n    {documentation}\n")
    });
    let base = if carries_messages { "(Generic[Message])" } else { "" };
    let members = fields.chain(role).chain(message).join("");
    format!("@dataclass(frozen=True, slots=True, kw_only=True)\nclass {}{base}:\n    {}\n\n{}", record.interface, docstring(record.interface.description()), members.trim_end())
}

// --- [RESOURCES]

const fn scalar(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Text => "str",
        Encoding::Secret => "Secret",
        Encoding::Port => "Port",
        Encoding::Integer => "int",
        Encoding::Flag => "bool",
    }
}

fn class(path: &str, shadowing: &HashSet<String>) -> python::Tokens {
    let (module, name) = path.rsplit_once('.').unwrap_or(("builtins", path));
    match module {
        _ if shadowing.contains(name) => quote!($(python::import(module, name).with_alias(AsUpperCamelCase(name).to_string()))),
        "builtins" => quote!($name),
        _ => quote!($(python::import(module, name))),
    }
}

pub(crate) fn render(variables: &Variables<'_>) -> String {
    let source = if variables.library == Library::Embedded { ".connections" } else { "zirbana.connections" };
    let mapping = &python::import("collections.abc", "Mapping");
    let input = &quote!(values: $mapping[str, str] | None = None, /);
    let names = variables.entries.iter().map(|entry| python_identifier(entry.key.as_ref())).collect_vec();
    let keys = &names.iter().cloned().collect();
    let record_type = |entry: &Entry<'_>, value_type: VariableType| -> python::Tokens {
        match value_type {
            VariableType::Record(record) =>
                quote!($(python::import(source, record.interface.to_string()))$(if let Some(message) = &entry.message { [$(python::import(".messages", message.name.as_str()))] })),
            VariableType::Value(encoding @ (Encoding::Secret | Encoding::Port)) => quote!($(python::import(source, scalar(encoding)))),
            VariableType::Value(encoding @ (Encoding::Text | Encoding::Integer | Encoding::Flag)) => class(scalar(encoding), keys),
        }
    };
    let entries = &names.into_iter().zip(&variables.entries).map(|(name, entry)| (name, record_type(entry, entry.value_type), entry)).collect_vec();
    let leases = &entries.iter().filter_map(|(name, _, entry)| Some((name.clone(), record_type(entry, entry.value_type.leased()), entry, entry.request.as_ref()?))).collect_vec();
    let fixture = &python::import(source, "Fixture");
    let processes = variables.processes.iter().map(|(name, record)| (name, python_identifier(name.as_ref()), if record.is_some() { "Endpoint" } else { "Unconnected" }));
    let loads = &python::import("json", "loads");
    let tokens: python::Tokens = quote! {
        $("\n")_PROGRAM = $(python::import(source, "Program"))($(quoted(variables.app.as_ref())), {
            $(for (_, _, entry) in entries => $(if let Some(message) = &entry.message => $(quoted(entry.variable.as_ref())): $loads($(raw_text(&message.schema.to_string()))),$['\r']))
        })
        $("\n\n")@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True)
        class Resources:
            $(docstring(&variables.description()))
            $['\n']
            $(for (name, form, _) in entries => $name: $form$['\r'])
        $("\n\n")def resources($input) -> Resources:
            $(docstring(WHOLE))
            return _PROGRAM.read(Resources, "ZIRBANA", values)
        $(for (name, form, entry) in entries =>
            $("\n\n")def get_$name($input) -> $form:
                return _PROGRAM.read($form, $(quoted(entry.variable.as_ref())), values)
        )
        $(if !variables.browser =>
            $("\n\n")_LOCAL = $loads($(raw_text(&variables.local)))
            $("\n\n")class _Leases:
                $(docstring("Resources of the app."))
                $['\n']
                $(for (name, form, entry, request) in leases =>
                    $name = $fixture(
                        program=_PROGRAM,
                        record=$form,
                        key=$(quoted(entry.key.as_ref())),
                        variable=$(quoted(entry.variable.as_ref())),
                        request=$loads($(raw_text(request))),
                        local=_LOCAL,
                    )
                    $['\r']
                )
            $("\n\n")class _Processes:
                $(docstring("Processes of the app that keep running."))
                $['\n']
                $(for (key, name, record) in processes => $name = $fixture(program=_PROGRAM, record=$(python::import(source, record)), key=$(quoted(key.as_ref())))$['\r'])
            $("\n\n")class fixtures:
                $(docstring("What a test leases with `fixture` of the Zirbana SDK: a resource, several together, or `app` with its processes."))
                $['\n']
                $(for (name, ..) in leases.iter().filter(|(name, ..)| name != "app") => $name = _Leases.$name$['\r'])
                app = $(python::import(source, "App"))(app=$(quoted(variables.app.as_ref())), resources=_Leases, processes=_Processes)
        )
    };
    module(variables, "Resources", &tokens)
}

fn raw_text(text: &str) -> String { format!(r#"r"""{text}""""#) }
