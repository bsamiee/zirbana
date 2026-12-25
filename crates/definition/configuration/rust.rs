use genco::lang::rust;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsShoutySnakeCase, AsSnakeCase};
use strum::VariantArray;
use zirbana::resource::connection::{Encoding, Interface};

use crate::location::Library;
use crate::variables::{Record, Typed, Variables, formatted};

// --- [VALUES] --------------------------------------------------------------------------

const RESOURCES: &str = "RESOURCES";

// --- [TYPES] ---------------------------------------------------------------------------

struct Field {
    property: String,
    doc: Option<&'static str>,
    typed: rust::Tokens,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

fn identifier(property: &str) -> String {
    let name = AsSnakeCase(property).to_string();
    match syn::parse_str::<syn::Ident>(&name) {
        Err(_) if matches!(name.as_str(), "crate" | "self" | "super") => format!("{name}_"),
        Ok(_) if name != "gen" => name,
        Ok(_) | Err(_) => format!("r#{name}"),
    }
}

fn typed(encoding: Encoding) -> rust::Tokens {
    match encoding {
        Encoding::Text => quote!(String),
        Encoding::Secret => quote!(Secret),
        Encoding::Port => quote!($(rust::import("core::num", "NonZero"))<u16>),
        Encoding::Flag => quote!(bool),
        Encoding::Integer => quote!(i64),
    }
}

fn documented(text: &str) -> rust::Tokens { quote!($(static_literal("///")) $text$['\r']) }

fn declaration(name: &str, doc: &str, fields: impl IntoIterator<Item = Field>) -> rust::Tokens {
    let fields = &fields.into_iter().map(|field| (identifier(&field.property), field)).collect::<Vec<_>>();
    let variables = match fields.as_slice() {
        [] => "_",
        fields if fields.iter().any(|(field, _)| field == "variables") => "variables_",
        _ => "variables",
    };
    quote! {
        $(documented(doc))
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct $name {
            $(for (identifier, field) in fields => $(field.doc.map(documented))pub $identifier: $(&field.typed),$['\r'])
        }
        $['\n']
        impl Value for $name {
            fn read($variables: &mut Variables<'_>) -> Option<Self> {
                $(for (identifier, field) in fields => let $identifier = $variables.property($(quoted(&field.property)));$['\r'])
                Some(Self {
                    $(for (identifier, _) in fields => $identifier: $identifier?,$['\r'])
                })
            }
        }
    }
}

fn connection(record: Record) -> rust::Tokens {
    let fields = record.fields().map(|field| Field { property: field.property.to_string(), doc: field.doc, typed: typed(field.encoding) });
    declaration(&record.interface.to_string(), record.interface.description(), fields)
}

// --- [FILES]

#[must_use]
pub fn library() -> String {
    let records = Interface::VARIANTS.iter().map(|&interface| connection(Record { interface, is_public: false }));
    let tokens = quote! {
        use crate::reading::{Secret, Value, Variables};
        $['\n']
        $(for record in records join ($['\n']) => $record)
    };
    ["// Written by `cargo xtask generate` from `crates/definition/project/resource/connection.rs`.\n\n", &formatted(&tokens)].concat()
}

pub(crate) fn render(variables: &Variables<'_>, library: Library) -> String {
    let app = &quote!($(quoted(variables.app.as_ref())));
    let source = match library {
        Library::Embedded => "self::reading",
        Library::Referenced => "zirbana_resources",
    };
    let (shared, own) = variables.records.iter().copied().partition::<Vec<_>, _>(|record| library == Library::Referenced && record.is_shared());
    let entries = variables.entries.iter().map(|entry| {
        let typed = match entry.typed {
            Typed::Value(encoding) => typed(encoding),
            Typed::Record(record) => quote!($(record.interface.to_string())),
        };
        (AsShoutySnakeCase(entry.key.as_ref()).to_string(), entry.variable.as_ref(), typed)
    });
    let entries = &entries.collect::<Vec<_>>();
    let fields = entries.iter().map(|(property, _, typed)| Field { property: property.clone(), doc: None, typed: typed.clone() });

    let heading: rust::Tokens = quote! {
        $(format!("// {}", variables.heading()))
        #![allow(dead_code, unused_imports, reason = "an app reads the part of its resources it uses")]
    };
    let tokens = quote! {
        $(for record in shared => pub use $source::$(record.interface.to_string());$['\r'])
        pub use $source::{Fault, Reason, Resource, Secret, Unset, Value, Variables};
        $['\n']
        $(for record in own => $(connection(record))$['\n'])
        $(declaration("Resources", &format!("Every resource of app `{}`.", variables.app), fields))
        $['\n']
        pub const $RESOURCES: Resource<Resources> = Resource::new($app, "ZIRBANA");
        $['\n']
        $(for (property, variable, typed) in entries =>
            pub const $property$(if property == RESOURCES { _ }): Resource<$typed> = Resource::new($app, $(quoted(*variable)));$['\r'])
        $(if library == Library::Embedded {
            $['\n']
            mod reading {
                $(for paragraph in zirbana_resources::SOURCE.split("\n\n") join ($['\n']) => $(for line in paragraph.lines() join ($['\r']) => $line))
            }
        })
    };
    [&formatted(&heading), "\n", &formatted(&tokens)].concat()
}
