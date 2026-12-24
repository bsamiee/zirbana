use genco::lang::rust;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsShoutySnakeCase, AsSnakeCase};
use itertools::Itertools;
use zirbana::app::App;
use zirbana::resource::connection::{Connection, Encoding};

use crate::location::Library;
use crate::variables::{RESOURCES_HEADING, Typed, Variables, formatted};

// --- [TYPES] ---------------------------------------------------------------------------

struct Field {
    name: String,
    typed: String,
    read: rust::Tokens,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn record(name: &str, prefix: &str, fields: &[Field]) -> rust::Tokens {
    quote! {
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct $name {
            $(for field in fields join ($['\r']) => pub $(&field.name): $(&field.typed),)
        }

        impl Value for $name {
            fn read($(if fields.is_empty() { _ } else { variables }): &mut Variables<'_>, $prefix: &str) -> Option<Self> {
                $(if !fields.is_empty() => let ($(for field in fields => $(&field.name),$[' '])) = ($(for field in fields => $(&field.read),$[' ']));$['\r'])
                Some(Self { $(for field in fields join (, ) => $(&field.name): $(&field.name)?) })
            }
        }
    }
}

fn public(need: &Connection<'_>) -> Vec<Field> {
    let fields = need.fields.iter().map(|field| {
        let name = AsSnakeCase(field.property.to_string()).to_string();
        let typed = match field.encoding {
            Encoding::Text | Encoding::Store => "String",
            Encoding::Port => "core::num::NonZero<u16>",
            Encoding::Flag => "bool",
        };
        let read = quote!(variables.property(name, $(quoted(&name))));
        Field { name, typed: typed.to_owned(), read }
    });
    fields.collect()
}

pub(crate) fn render(app: &App, variables: &Variables<'_>, library: Library) -> String {
    let name = app.id.name().as_ref();
    let entries = variables
        .entries()
        .into_iter()
        .map(|entry| {
            let typed = match &entry.typed {
                Typed::Text => "String".to_owned(),
                Typed::Secret => "Secret".to_owned(),
                Typed::Connection(record) => record.clone(),
                Typed::Public(record) => format!("Public{record}"),
            };
            (AsShoutySnakeCase(entry.key.as_ref()).to_string(), typed, entry)
        })
        .collect::<Vec<_>>();
    let shared = entries.iter().filter_map(|(_, typed, entry)| matches!(entry.typed, Typed::Connection(_)).then_some(typed.as_str()));
    let imports = shared.chain(["Fault", "Resource", "Secret", "Unset", "Value", "Variables"]).sorted_unstable().dedup().format(", ").to_string();
    let fields = entries.iter().map(|(constant, typed, entry)| Field { name: AsSnakeCase(entry.key.as_ref()).to_string(), typed: typed.clone(), read: quote!($constant.find(variables)) });
    let tokens: rust::Tokens = quote! {
        $(format!("// {RESOURCES_HEADING}"))
        #![allow(dead_code, unused_imports, reason = "an app reads the part of its resources it uses")]
        $['\n']
        $(match library {
            Library::Referenced => pub use zirbana_resources::{$imports};,
            Library::Embedded => $(zirbana_resources::SOURCE.trim_end()),
        })
        $['\n']
        $(for (constant, typed, entry) in &entries =>
            pub const $constant: Resource<$typed> = Resource::new($(quoted(name)), $(quoted(entry.variable.as_ref())));$['\r']
        )
        pub const RESOURCES: Resource<Resources> = Resource::new($(quoted(name)), "ZIRBANA");
        $['\n']
        $(for (connection, need) in variables.public_records() => $(record(&format!("Public{connection}"), "name", &public(need)))$['\n'])
        $(record("Resources", "_", &fields.collect::<Vec<_>>()))
    };
    formatted(&tokens)
}
