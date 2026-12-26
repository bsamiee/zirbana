use genco::{lang::rust, quote, tokens::quoted};
use heck::{AsShoutySnakeCase, AsSnakeCase};
use zirbana::resource::connection::Encoding;

use crate::discovery::Library;
use crate::variables::{LIBRARY, Record, Variables, WHOLE, format_source, template};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn identifier(property: &str) -> String {
    let name = AsSnakeCase(property).to_string();
    match syn::parse_str::<syn::Ident>(&name) {
        Err(_) if matches!(name.as_str(), "crate" | "self" | "super") => format!("{name}_"),
        Ok(_) if name != "gen" => name,
        Ok(_) | Err(_) => format!("r#{name}"),
    }
}

const fn scalar(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Text => "String",
        Encoding::Secret => "Secret",
        Encoding::Port => "core::num::NonZero<u16>",
        Encoding::Flag => "bool",
        Encoding::Integer => "i64",
    }
}

fn declaration(name: &str, description: &str, fields: impl IntoIterator<Item = (String, Option<&'static str>, String)>) -> rust::Tokens {
    quote! {
        $(format!("/// {description}"))
        pub struct $name {
            $(for (property, doc, typed) in fields =>
                $(doc.map(|doc| format!("/// {doc}")))
                $(identifier(&property)): $typed = $(quoted(property)),$['\r']
            )
        }
    }
}

fn connection(record: Record) -> rust::Tokens {
    let fields = record.fields().map(|field| (field.property.to_string(), field.description, scalar(field.encoding).to_owned()));
    declaration(&record.interface.to_string(), record.interface.description(), fields)
}

#[must_use]
pub fn library() -> String {
    let tokens = quote! {
        $(format!("// {LIBRARY}"))
        $['\n']
        use crate::reading::{Secret, Value, Variables, record};
        $['\n']
        record! {
            $(for record in Record::shared() join ($['\n']) => $(connection(record)))
        }
    };
    format_source::<rust::Rust>(&tokens)
}

pub(crate) fn render(variables: &Variables<'_>, library: Library) -> String {
    let app = &quote!($(quoted(variables.app.as_ref())));
    let source = if library == Library::Embedded { "self::reading" } else { "zirbana_resources" };
    let (shared, own) = variables.referenced_and_embedded(library);
    let entries = variables.entries.iter().map(|entry| (AsShoutySnakeCase(entry.key.as_ref()).to_string(), entry.variable.as_ref(), entry.value_type.name(scalar)));
    let entries = &entries.collect::<Vec<_>>();
    let fields = entries.iter().map(|(property, _, typed)| (property.clone(), None, typed.clone()));
    let tokens: rust::Tokens = quote! {
        $(format!("// {}", variables.heading()))
        #![cfg_attr(rustfmt, rustfmt::skip)]
        #![allow(unused, unreachable_pub, clippy::all, clippy::pedantic, clippy::nursery, reason = "an app uses a part of this file and formats none of it")]
        $['\n']
        pub(crate) use $source::record;
        $(for record in shared => pub use $source::$(record.interface.to_string());$['\r'])
        pub use $source::{Fault, Reason, Resource, Secret, Unset, Value, Variables};
        $['\n']
        record! {
            $(for record in own => $(connection(record))$['\n'])
            $(declaration("Resources", &variables.description(), fields))
        }
        $['\n']
        $(format!("/// {WHOLE}"))
        pub const RESOURCES: Resource<Resources> = Resource::new($app, "ZIRBANA");
        $['\n']
        $(for (property, variable, typed) in entries =>
            pub const $property$(if property == "RESOURCES" { _ }): Resource<$typed> = Resource::new($app, $(quoted(*variable)));$['\r'])
        $(if library == Library::Embedded {
            $['\n']
            mod reading {
                $(template(zirbana_resources::SOURCE.lines().filter(|line| *line != "#[macro_export]")))
            }
        })
    };
    format_source(&tokens)
}
