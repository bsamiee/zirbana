use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::AsSnakeCase;
use serde_json::json;
use zirbana::names::PYTHON_KEYWORDS;
use zirbana::resource::connection::Encoding;

use crate::variables::{RESOURCES_HEADING, Typed, Variables, formatted};

#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [VALUES] --------------------------------------------------------------------------

const READER: &str = include_str!("python/reader.py");

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn typed(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Text | Encoding::Store => "str",
        Encoding::Port => "Port",
        Encoding::Integer => "int",
        Encoding::Flag => "bool",
    }
}

fn named(key: &str) -> String {
    let name = AsSnakeCase(key).to_string();
    if PYTHON_KEYWORDS.binary_search(&name.as_str()).is_ok() { format!("{name}_") } else { name }
}

pub(crate) fn render(Variables { app, browser, entries, records }: &Variables<'_>, queries: Option<python::Tokens>) -> String {
    let dataclass = &quote!(@dataclass(frozen=True, slots=True, kw_only=True));
    let field = |name: &str, returned: &str, hidden: bool| quote!($name: $returned$(if hidden { $[' ']= field(repr=False) }));
    let input = &quote!(values: Mapping[str, str]$(if !browser { $[' ']| None = None }), /);
    let app = &quote!($(quoted(app.as_ref())));
    let entries = entries.iter().map(|entry| {
        let (returned, hidden) = match &entry.typed {
            Typed::Plain(encoding) => (typed(*encoding), false),
            Typed::Secret => ("str", true),
            Typed::Connection { record, .. } => (record.as_str(), false),
        };
        (named(entry.key.as_ref()), entry, returned, hidden)
    });
    let entries = entries.collect::<Vec<_>>();
    let fixtures = entries.iter().filter_map(|(name, entry, returned, _)| Some((name, *returned, json!(entry.fixture.as_ref()?).to_string()))).collect::<Vec<_>>();
    let tokens: python::Tokens = quote! {
        $(for (record, need) in records =>
            $dataclass
            class $record:
                $(for held in &need.fields => $(field(&AsSnakeCase(held.property.to_string()).to_string(), typed(held.encoding), held.confidential))$['\r'])
                $(match need.request.queue_role().map(|role| role.to_string()) {
                    Some(role) => role: ClassVar[Literal[$(quoted(role.as_str()))]] = $(quoted(role.as_str())),
                    None if need.fields.is_empty() => pass,
                    None => {},
                })
            $['\n']
        )
        $dataclass
        class Resources:
            $(for (name, _, returned, hidden) in &entries => $(field(name, returned, *hidden))$['\r'])
            $(if entries.is_empty() { pass })
        $['\n']
        $(for (name, entry, returned, _) in &entries =>
            def $(format!("get_{name}"))($input) -> $(*returned):
                return _read($app, $(*returned), values, $(quoted(entry.variable.as_ref())))
            $['\n']
        )
        def resources($input) -> Resources:
            return _read($app, Resources, values, "ZIRBANA")
        $(if !fixtures.is_empty() {
            $['\n']
            $dataclass
            class Fixtures:
                $(for (name, returned, _) in &fixtures => $(*name): Fixture[$(*returned)]$['\r'])
            $['\n']
            fixtures: Final = Fixtures(
                $(for (name, returned, request) in &fixtures => $(*name)=Fixture(app=$app, request=$(quoted(request.as_str())), record=$(*returned)),$['\r'])
            )
        })
        $(if let Some(statements) = queries => $['\n']$statements)
    };
    [&format!("# {RESOURCES_HEADING}\n\n"), READER, "\n\n", &formatted(&tokens)].concat()
}
