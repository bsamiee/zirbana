use std::collections::HashSet;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, register};
use heck::{AsSnakeCase, AsUpperCamelCase};
use zirbana::names::python_identifier;
use zirbana::resource::connection::Encoding;

use crate::variables::{Variables, WHOLE, formatted};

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

pub(crate) fn render(variables: &Variables<'_>, queries: Option<python::Tokens>) -> String {
    let app = &quote!($(quoted(variables.app.as_ref())));
    let mapping = &python::import("collections.abc", "Mapping");
    let input = &quote!(values: $mapping[str, str] | None = None, /);
    let dataclass = &quote!($("\n\n")@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True));
    let entries = variables.entries.iter().map(|entry| (python_identifier(entry.key.as_ref()), entry.typed.name(scalar), entry));
    let entries = &entries.collect::<Vec<_>>();
    let keys = &entries.iter().map(|(name, ..)| name.clone()).collect();
    let fixtures = entries.iter().filter_map(|(name, held, entry)| Some((name, held, entry.fixture.as_ref()?))).collect::<Vec<_>>();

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
        $dataclass
        class Resources:
            $(docstring(&variables.description()))
            $['\n']
            $(for (name, held, _) in entries => $name: $(class(held, keys))$['\r'])
        $("\n\n")def resources($input) -> Resources:
            $(docstring(WHOLE))
            return _read($app, Resources, values, "ZIRBANA")
        $(for (name, held, entry) in entries =>
            $("\n\n")def get_$name($input) -> $held:
                return _read($app, $held, values, $(quoted(entry.variable.as_ref())))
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
