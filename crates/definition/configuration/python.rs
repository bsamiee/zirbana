use std::collections::HashSet;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, register};
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::names::python_identifier;
use zirbana::resource::connection::{Encoding, Interface};
use zirbana::resource::postgres::Setting;

use crate::messages::{Body, Definition, Field, Type};
use crate::variables::{Entry, Record, Typed, Variables, WHOLE, formatted};

#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [OPERATIONS] ----------------------------------------------------------------------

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

fn docstring(text: &str) -> String { format!(r#""""{text}""""#) }

fn carried(entry: &Entry<'_>) -> Option<python::Tokens> {
    let name = match entry.typed {
        Typed::Record(Record { interface: Interface::QueueSender, .. }) => "QueueProducer".to_owned(),
        typed => typed.name(scalar),
    };
    let import = python::import("zirbana.jobs", name.as_str()).with_alias(format!("Typed{name}"));
    entry.message.as_ref().map(|message| quote!($import[$(annotated(message))]))
}

fn annotated(typed: &Type<'_>) -> python::Tokens {
    match typed {
        Type::String => quote!(str),
        Type::Number => quote!(float),
        Type::Integer => quote!(int),
        Type::Boolean => quote!(bool),
        Type::Null => quote!(None),
        Type::Constant(values) => {
            let values = values.iter().map(|value| if let Setting::Boolean(flag) = value { AsUpperCamelCase(flag.to_string()).to_string() } else { json!(value).to_string() });
            quote!($(python::import("typing", "Literal"))[$(values.format(", ").to_string())])
        }
        Type::List(item) => quote!(list[$(annotated(item))]),
        Type::Union(members) => quote!($(for member in members join ($[' ']|$[' ']) => $(annotated(member)))),
        Type::Record(name) | Type::Alias { name, .. } => quote!($name),
    }
}

fn definition(Definition { name, description, body }: &Definition<'_>) -> python::Tokens {
    let documented = |text: &Option<String>| text.as_ref().map(|text| docstring(&text.replace('\\', r"\\").replace('"', r#"\""#)));
    let is_plain = |field: &Field<'_>| field.is_identifier() && !python_identifier(field.key).ends_with('_') && !["bool", "float", "int", "list", "str"].contains(&field.key);
    let stated = |field: &Field<'_>| -> python::Tokens {
        let typed = annotated(&field.typed);
        if field.is_required { typed } else { quote!($(python::import("typing", "NotRequired"))[$typed]) }
    };
    match body {
        Body::Alias(target) => quote! {
            type $name = $(annotated(target))
            $(documented(description))
        },
        Body::Record(fields) if !fields.is_empty() && fields.iter().all(is_plain) => quote! {
            class $name($(python::import("typing", "TypedDict"))):
                $(documented(description))
                $(if description.is_some() { $['\n'] })
                $(for field in fields =>
                    $(field.key): $(stated(field))
                    $(documented(&field.description))
                    $['\r']
                )
        },
        Body::Record(fields) => quote! {
            $name = $(python::import("typing", "TypedDict"))($(quoted(name.as_str())), {
                $(for field in fields => $(Value::from(field.key).to_string()): $(stated(field)),$['\r'])
            })
            $(documented(description))
        },
    }
}

pub(crate) fn render(variables: &Variables<'_>, queries: Option<python::Tokens>) -> String {
    let app = &quote!($(quoted(variables.app.as_ref())));
    let mapping = &python::import("collections.abc", "Mapping");
    let input = &quote!(values: $mapping[str, str] | None = None, /);
    let dataclass = &quote!($("\n\n")@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True));
    let entries = variables.entries.iter().map(|entry| (python_identifier(entry.key.as_ref()), entry.typed.name(scalar), entry));
    let entries = &entries.collect::<Vec<_>>();
    let keys = &entries.iter().map(|(name, ..)| name.clone()).collect();
    let fixtures = entries.iter().filter_map(|(name, held, entry)| Some((name, held, entry.fixture.as_ref()?))).collect::<Vec<_>>();
    let read = |held: &str, entry: &Entry<'_>| -> python::Tokens { quote!(_read($app, $held, values, $(quoted(entry.variable.as_ref())))) };

    let mut reading = include_str!("python/reading.py").trim_end().split("\n\n\n");
    let imports = reading.next().into_iter().flat_map(str::lines).filter_map(|line| line.strip_prefix("from ")?.split_once(" import "));
    let tokens: python::Tokens = quote! {
        $(for (module, names) in imports => $(for name in names.split(", ") => $(register(python::import(module, name)))))
        $("\n")$(for definition in reading.by_ref().take(2) join ($['\r']$("\n\n")) => $definition)
        $(for record in &variables.records =>
            $dataclass
            class $(record.interface.to_string()):
                $(docstring(record.interface.description()))
                $['\n']
                $(for field in record.fields() =>
                    $(AsSnakeCase(field.property.to_string()).to_string()): $(scalar(field.encoding))
                    $(field.doc.map(docstring))
                    $['\r']
                )
                $(if let Some(role) = record.interface.role() =>
                    role: $(python::import("typing", "ClassVar"))[$(python::import("typing", "Literal"))[$(quoted(role))]] = $(quoted(role)))
        )
        $(for message in &variables.definitions => $("\n\n")$(definition(message)))
        $dataclass
        class Resources:
            $(docstring(&variables.description()))
            $['\n']
            $(for (name, held, entry) in entries =>
                $name: $(if let Some(typed) = carried(entry) { $(python::import("typing", "Annotated"))[$typed, $held] } else { $(class(held, keys)) })
                $['\r']
            )
        $("\n\n")def resources($input) -> Resources:
            $(docstring(WHOLE))
            return _read($app, Resources, values, "ZIRBANA")
        $(for (name, held, entry) in entries =>
            $("\n\n")def get_$name($input) -> $(if let Some(typed) = carried(entry) { $typed } else { $held }):
                return $(if let Some(typed) = carried(entry) { $(python::import("typing", "cast"))($typed, $(read(held, entry))) } else { $(read(held, entry)) })
        )
        $(if !fixtures.is_empty() =>
            $dataclass
            class Fixture[Record]:
                app: str
                request: $mapping[str, object]
                record: type[Record]
                $['\n']
                def read(self, values: $mapping[str, str], /) -> Record:
                    return _read(self.app, self.record, values, "")
            $("\n\n")class fixtures:
                $(docstring("Databases a test starts with `fixture` of the Zirbana SDK."))
                $['\n']
                $(for (name, held, request) in fixtures =>
                    $name = Fixture(
                        app=$app,
                        request=$(python::import("json", "loads"))($(format!(r#"r"""{request}""""#))),
                        record=$held,
                    )
                    $['\r']
                )
        )
        $(if let Some(queries) = queries => $("\n\n")$queries)
        $(for definition in reading => $("\n\n")$definition$['\r'])
    };
    [&docstring(&variables.heading()), "\n\n# flake8: noqa\n# fmt: off\n\n", &formatted(&tokens)].concat()
}
