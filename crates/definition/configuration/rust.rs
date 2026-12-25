use genco::lang::rust;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsShoutySnakeCase, AsSnakeCase};
use itertools::Itertools;
use zirbana::resource::connection::{Connection, Encoding};

use crate::location::Library;
use crate::variables::{RESOURCES_HEADING, Typed, Variables, formatted};

// --- [VALUES] --------------------------------------------------------------------------

const RESOURCES: &str = "RESOURCES";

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

const fn typed(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Text | Encoding::Store => "String",
        Encoding::Port => "core::num::NonZero<u16>",
        Encoding::Flag => "bool",
        Encoding::Integer => "i64",
    }
}

fn identifier(key: &str) -> String {
    let name = AsSnakeCase(key).to_string();
    match syn::parse_str::<syn::Ident>(&name) {
        Ok(_) => name,
        Err(_) if matches!(name.as_str(), "crate" | "self" | "super") => format!("{name}_"),
        Err(_) => format!("r#{name}"),
    }
}

fn constant(key: &str) -> String {
    let name = AsShoutySnakeCase(key).to_string();
    if name == RESOURCES { format!("{name}_") } else { name }
}

fn public(need: &Connection<'_>) -> Vec<Field> {
    let fields = need.fields.iter().map(|field| {
        let name = AsSnakeCase(field.property.to_string()).to_string();
        let read = quote!(variables.property(name, $(quoted(&name))));
        Field { name, typed: typed(field.encoding).to_owned(), read }
    });
    fields.collect()
}

pub(crate) fn render(variables: &Variables<'_>, library: Library) -> String {
    let name = variables.app.as_ref();
    let entries = variables
        .entries
        .iter()
        .map(|entry| {
            let typed = match &entry.typed {
                Typed::Plain(encoding) => typed(*encoding).to_owned(),
                Typed::Secret => "Secret".to_owned(),
                Typed::Connection { record, public: false } => record.clone(),
                Typed::Connection { record, public: true } => format!("Public{record}"),
            };
            (constant(entry.key.as_ref()), typed, entry)
        })
        .collect::<Vec<_>>();
    let shared = entries.iter().filter_map(|(_, typed, entry)| matches!(entry.typed, Typed::Connection { public: false, .. }).then_some(typed.as_str()));
    let imports = shared.chain(["Fault", "Resource", "Secret", "Unset", "Value", "Variables"]).sorted_unstable().dedup().format(", ").to_string();
    let fields = entries.iter().map(|(constant, typed, entry)| Field { name: identifier(entry.key.as_ref()), typed: typed.clone(), read: quote!($constant.find(variables)) });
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
        pub const $RESOURCES: Resource<Resources> = Resource::new($(quoted(name)), "ZIRBANA");
        $['\n']
        $(for (connection, need) in variables.public_records() => $(record(&format!("Public{connection}"), "name", &public(need)))$['\n'])
        $(record("Resources", "_", &fields.collect::<Vec<_>>()))
    };
    formatted(&tokens)
}
