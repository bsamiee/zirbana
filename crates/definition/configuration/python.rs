use std::collections::HashSet;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, register};
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::app::App;
use zirbana::names::python_identifier;
use zirbana::resource::connection::Interface;
use zirbana::resource::postgres::Setting;

use crate::messages::{Body, Definition, Field, Type};
use crate::variables::{Entry, Scalar, Typed, Variables, WHOLE, formatted};

#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [OPERATIONS] ----------------------------------------------------------------------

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
        Typed::Record(Interface::QueueSender) => "QueueProducer".to_owned(),
        typed => typed.name(|scalar| scalar.python),
    };
    let import = python::import("zirbana.jobs", name.as_str()).with_alias(format!("Typed{name}"));
    entry.message.as_ref().map(|message| quote!($import[$(annotated(message))]))
}

fn annotated(typed: &Type<'_>) -> python::Tokens {
    match typed {
        Type::Scalar(encoding) => quote!($(Scalar::from(*encoding).python)),
        Type::Number => quote!(float),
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

pub(crate) fn render(app: &App, queries: Option<python::Tokens>) -> String {
    let variables = Variables::new(app, python_identifier);
    let keys = &variables.entries.iter().map(|entry| entry.name.clone()).collect();
    let held = |entry: &Entry<'_>| entry.typed.name(|scalar| scalar.python);
    let read = |entry: &Entry<'_>| -> python::Tokens { quote!(_read($(quoted(variables.app)), $(held(entry)), values, $(quoted(entry.variable.as_ref())))) };
    let mapping = &python::import("collections.abc", "Mapping");
    let input = &quote!(values: $mapping[str, str] | None = None, /);
    let dataclass = &quote!($("\n\n")@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True));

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
                $(for (property, encoding, doc) in record.fields() =>
                    $(AsSnakeCase(property.to_string()).to_string()): $(Scalar::from(encoding).python)
                    $(doc.map(docstring))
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
            $(for entry in &variables.entries =>
                $(&entry.name): $(if let Some(typed) = carried(entry) { $(python::import("typing", "Annotated"))[$typed, $(held(entry))] } else { $(class(&held(entry), keys)) })
                $['\r']
            )
        $("\n\n")def resources($input) -> Resources:
            $(docstring(WHOLE))
            return _read($(quoted(variables.app)), Resources, values, "ZIRBANA")
        $(for entry in &variables.entries =>
            $("\n\n")def get_$(&entry.name)($input) -> $(if let Some(typed) = carried(entry) { $typed } else { $(held(entry)) }):
                return $(if let Some(typed) = carried(entry) { $(python::import("typing", "cast"))($typed, $(read(entry))) } else { $(read(entry)) })
        )
        $(if variables.fixtures().next().is_some() =>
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
                $(for (entry, request) in variables.fixtures() =>
                    $(&entry.name) = Fixture(
                        app=$(quoted(variables.app)),
                        request=$(python::import("json", "loads"))($(format!(r#"r"""{request}""""#))),
                        record=$(held(entry)),
                    )
                    $['\r']
                )
        )
        $(if let Some(queries) = queries => $("\n\n")$queries)
        $(for definition in reading => $("\n\n")$definition$['\r'])
    };
    [&docstring(&variables.heading()), "\n\n# flake8: noqa\n# fmt: off\n\n", &formatted(&tokens)].concat()
}
