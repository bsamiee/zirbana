use std::collections::HashSet;

use genco::lang::{Python, python};
use genco::quote;
use genco::tokens::{quoted, register};
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::names::python_identifier;
use zirbana::resource::connection::{Encoding, Interface};
use zirbana::values::SettingValue;

use crate::messages::{Body, Field, Messages, Syntax};
use crate::variables::{Entry, Record, VariableType, Variables, WHOLE, format_source};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Syntax for Python {
    const NUMBER: &'static str = "float";
    const NULL: &'static str = "None";

    fn scalar(encoding: Encoding) -> &'static str {
        match encoding {
            Encoding::Text => "str",
            Encoding::Secret => "Secret",
            Encoding::Port => "Port",
            Encoding::Integer => "int",
            Encoding::Flag => "bool",
        }
    }

    fn constant(values: &[SettingValue]) -> python::Tokens {
        let values = values.iter().map(|value| if let SettingValue::Boolean(flag) = value { AsUpperCamelCase(flag.to_string()).to_string() } else { json!(value).to_string() });
        quote!($(python::import("typing", "Literal"))[$(values.format(", ").to_string())])
    }

    fn list(item: python::Tokens) -> python::Tokens { quote!(list[$item]) }

    fn definition(name: &str, description: Option<String>, body: Body<'_, Self>) -> Option<python::Tokens> {
        let documented = |text: Option<String>| text.map(|text| docstring(&text.replace('\\', r"\\").replace('"', r#"\""#)));
        let is_plain = |field: &Field<'_, Self>| field.is_identifier() && !python_identifier(field.key).ends_with('_') && !["bool", "float", "int", "list", "str"].contains(&field.key);
        let stated = |is_required: bool, typed: python::Tokens| -> python::Tokens { if is_required { typed } else { quote!($(python::import("typing", "NotRequired"))[$typed]) } };
        Some(match body {
            Body::Alias(target) => quote! {
                type $name = $target
                $(documented(description))
            },
            Body::Record(fields) if !fields.is_empty() && fields.iter().all(is_plain) => quote! {
                class $name($(python::import("typing", "TypedDict"))):
                    $(if description.is_some() => $(documented(description))$['\n'])
                    $(for field in fields =>
                        $(field.key): $(stated(field.is_required, field.annotation))
                        $(documented(field.description))
                        $['\r']
                    )
            },
            Body::Record(fields) => quote! {
                $name = $(python::import("typing", "TypedDict"))($(quoted(name)), {
                    $(for field in fields => $(Value::from(field.key).to_string()): $(stated(field.is_required, field.annotation)),$['\r'])
                })
                $(documented(description))
            },
        })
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

fn carried(entry: &Entry<'_>, messages: &mut Messages<Python>) -> Option<python::Tokens> {
    let name = match entry.value_type {
        VariableType::Record(Record { interface: Interface::QueueSender, .. }) => "QueueProducer".to_owned(),
        typed => typed.name(Python::scalar),
    };
    let import = python::import("zirbana.jobs", name.as_str()).with_alias(format!("Typed{name}"));
    entry.message.as_ref().map(|message| quote!($import[$(messages.reference(message))]))
}

pub(crate) fn render(variables: &Variables<'_>, queries: Option<python::Tokens>) -> String {
    let app = &quote!($(quoted(variables.app.as_ref())));
    let mapping = &python::import("collections.abc", "Mapping");
    let input = &quote!(values: $mapping[str, str] | None = None, /);
    let dataclass = &quote!($("\n\n")@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True));
    let mut messages = Messages::default();
    let entries = variables.entries.iter().map(|entry| (python_identifier(entry.key.as_ref()), entry.value_type.name(Python::scalar), carried(entry, &mut messages), entry));
    let entries = &entries.collect::<Vec<_>>();
    let keys = &entries.iter().map(|(name, ..)| name.clone()).collect();
    let fixtures = entries.iter().filter_map(|(name, held, _, entry)| Some((name, held, entry.fixture.as_ref()?))).collect::<Vec<_>>();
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
                    $(AsSnakeCase(field.property.to_string()).to_string()): $(Python::scalar(field.encoding))
                    $(field.description.map(docstring))
                    $['\r']
                )
                $(if let Some(role) = record.interface.role() =>
                    role: $(python::import("typing", "ClassVar"))[$(python::import("typing", "Literal"))[$(quoted(role))]] = $(quoted(role)))
        )
        $(for definition in messages.definitions => $("\n\n")$definition)
        $dataclass
        class Resources:
            $(docstring(&variables.description()))
            $['\n']
            $(for (name, held, carried, _) in entries =>
                $name: $(if let Some(typed) = carried { $(python::import("typing", "Annotated"))[$typed, $held] } else { $(class(held, keys)) })
                $['\r']
            )
        $("\n\n")def resources($input) -> Resources:
            $(docstring(WHOLE))
            return _read($app, Resources, values, "ZIRBANA")
        $(for (name, held, carried, entry) in entries =>
            $("\n\n")def get_$name($input) -> $(if let Some(typed) = carried { $typed } else { $held }):
                return $(if let Some(typed) = carried { $(python::import("typing", "cast"))($typed, $(read(held, entry))) } else { $(read(held, entry)) })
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
    [&docstring(&variables.heading()), "\n\n# flake8: noqa\n# fmt: off\n\n", &format_source(&tokens)].concat()
}
