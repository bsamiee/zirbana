use genco::lang::{Python, python};
use genco::quote;
use genco::tokens::{quoted, register};
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::chain;
use serde_json::Value;
use zirbana::names::python_identifier;
use zirbana::resource::connection::Encoding;

use crate::variables::{FIXTURES, Variables, WHOLE, formatted, literal};

#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [VALUES] --------------------------------------------------------------------------

const READING: &str = include_str!("python/reading.py");
const BLANK_LINE: &str = "\n";
const BUILTINS: &str = "builtins";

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

fn class(module: &str, name: &str, is_shadowed: bool) -> python::Tokens {
    match (module, is_shadowed) {
        (_, true) => quote!($(python::import(module, name).with_alias(AsUpperCamelCase(name).to_string()))),
        (BUILTINS, false) => quote!($name),
        (_, false) => quote!($(python::import(module, name))),
    }
}

fn docstring(text: &str) -> String { format!(r#""""{text}""""#) }

fn constant(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(flag) => AsUpperCamelCase(flag.to_string()).to_string(),
        _ => value.to_string(),
    }
}

pub(crate) fn render(variables: &Variables<'_>, queries: Option<python::Tokens>) -> String {
    let app = &quote!($(quoted(variables.app.as_ref())));
    let mapping = &python::import("collections.abc", "Mapping");
    let input = &quote!(values: $mapping[str, str] | None = None, /);
    let dataclass = &quote!(@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True));
    let entries = variables.entries.iter().map(|entry| (python_identifier(entry.key.as_ref()), entry.typed.name(scalar), entry));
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
                    $(AsSnakeCase(field.property.to_string()).to_string()): $(scalar(field.encoding))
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
            $(docstring(&variables.description()))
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
            $(docstring(WHOLE))
            return _read($app, Resources, values, "ZIRBANA")
    };
    let requests = entries.iter().filter_map(|(name, returned, entry)| Some((name, returned, literal::<Python>(entry.fixture.as_ref()?, |key| Value::from(key).to_string(), constant))));
    let requests = requests.collect::<Vec<_>>();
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
                    $(docstring(FIXTURES))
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
    let definitions = chain!(blocks(types), records, [resources, whole], readers, fixtures.into_iter().flatten(), queries, blocks(operations));
    let tokens: python::Tokens = quote! {
        $(for import in imports => $(register(import)))
        $(for definition in definitions => $BLANK_LINE$definition$['\n'])
    };
    [&docstring(&variables.heading()), "\n\n# flake8: noqa\n# fmt: off\n\n", &formatted(&tokens)].concat()
}
