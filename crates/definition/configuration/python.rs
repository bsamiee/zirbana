use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, register};
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::chain;
use serde_json::{Value, json};
use zirbana::names::python_identifier;
use zirbana::resource::connection::Encoding;

use crate::variables::{Typed, Variables, formatted};

#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [VALUES] --------------------------------------------------------------------------

const READING: &str = include_str!("python/reading.py");
const BLANK_LINE: &str = "\n";
const BUILTINS: &str = "builtins";

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn typed(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Text => "str",
        Encoding::Secret => "Secret",
        Encoding::Port => "Port",
        Encoding::Integer => "int",
        Encoding::Flag => "bool",
    }
}

fn class(module: &str, name: &str, is_shadowed: bool) -> python::Tokens {
    match (module, is_shadowed) {
        (_, true) => quote!($(python::import(module, name).with_alias(AsUpperCamelCase(name).to_string()))),
        (BUILTINS, false) => quote!($name),
        (_, false) => quote!($(python::import(module, name))),
    }
}

fn docstring(text: &str) -> String { format!(r#""""{text}""""#) }

fn literal(value: &Value) -> python::Tokens {
    match value {
        Value::Null => quote!(None),
        Value::Bool(true) => quote!(True),
        Value::Bool(false) => quote!(False),
        Value::Array(items) => quote!([$(for item in items join (, ) => $(literal(item)))]),
        Value::Object(fields) if !fields.is_empty() => quote! {
            {
                $(for (key, held) in fields => $(json!(key).to_string()): $(literal(held)),$['\r'])
            }
        },
        Value::Object(_) | Value::Number(_) | Value::String(_) => quote!($(value.to_string())),
    }
}

pub(crate) fn render(variables: &Variables<'_>, queries: Option<python::Tokens>) -> String {
    let app = &quote!($(quoted(variables.app.as_ref())));
    let mapping = &python::import("collections.abc", "Mapping");
    let input = &quote!(values: $mapping[str, str] | None = None, /);
    let dataclass = &quote!(@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True));
    let entries = variables.entries.iter().map(|entry| {
        let returned = match entry.typed {
            Typed::Value(encoding) => typed(encoding).to_owned(),
            Typed::Record(record) => record.interface.to_string(),
        };
        (python_identifier(entry.key.as_ref()), returned, entry)
    });
    let entries = &entries.collect::<Vec<_>>();

    let mut reading = READING.trim_end().split("\n\n\n");
    let imports = reading.next().into_iter().flat_map(str::lines).filter_map(|line| line.strip_prefix("from ")?.split_once(" import "));
    let imports = imports.flat_map(|(module, names)| names.split(", ").map(move |name| python::import(module, name)));
    let (types, operations): (Vec<_>, Vec<_>) = reading.partition(|block| block.starts_with("type ") || block.starts_with("class "));

    let records = variables.records.iter().map(|record| {
        quote! {
            $dataclass
            class $(record.interface.to_string()):
                $(docstring(record.interface.description()))
                $['\n']
                $(for field in record.fields() =>
                    $(AsSnakeCase(field.property.to_string()).to_string()): $(typed(field.encoding))
                    $(field.doc.map(docstring))
                    $['\r']
                )
                $(if let Some(role) = record.interface.role() =>
                    role: $(python::import("typing", "ClassVar"))[$(python::import("typing", "Literal"))[$(quoted(role))]] = $(quoted(role)))
        }
    });
    let resources = quote! {
        $dataclass
        class Resources:
            $(docstring("Resources and settings of this app."))
            $['\n']
            $(for (name, returned, _) in entries => $name: $(class(BUILTINS, returned, entries.iter().any(|(key, ..)| key == returned)))$['\r'])
    };
    let readers = entries.iter().map(|(name, returned, entry)| {
        quote! {
            def get_$name($input) -> $returned:
                return _read($app, $returned, values, $(quoted(entry.variable.as_ref())))
        }
    });
    let whole = quote! {
        def resources($input) -> Resources:
            $(docstring("Read every resource and setting, from the environment unless `values` holds them."))
            return _read($app, Resources, values, "ZIRBANA")
    };
    let requests = entries.iter().filter_map(|(name, returned, entry)| Some((name, returned, literal(&json!(entry.fixture.as_ref()?))))).collect::<Vec<_>>();
    let fixtures = (!requests.is_empty()).then(|| {
        [
            quote! {
                $dataclass
                class Fixture[Record]:
                    $(docstring("Request for a database of its own, and the record that holds its connection."))
                    $['\n']
                    app: str
                    request: $mapping[str, object]
                    record: type[Record]
                    $['\n']
                    def read(self, values: $mapping[str, str], /) -> Record:
                        return _read(self.app, self.record, values, "")
            },
            quote! {
                class fixtures:
                    $(docstring("Databases a test starts with `fixture` from `zirbana.testing`."))
                    $['\n']
                    $(for (name, returned, request) in requests =>
                        $name = Fixture(
                            app=$app,
                            request=$request,
                            record=$returned,
                        )
                        $['\r']
                    )
            },
        ]
    });

    let blocks = |blocks: Vec<&'static str>| blocks.into_iter().map(|block| quote!($block));
    let definitions = chain!(blocks(types), records, [resources], readers, [whole], fixtures.into_iter().flatten(), queries, blocks(operations));
    let tokens: python::Tokens = quote! {
        $(for import in imports => $(register(import)))
        $(for definition in definitions => $BLANK_LINE$definition$['\n'])
    };
    format!("{}\n\n{}", docstring(&variables.heading()), formatted(&tokens))
}
