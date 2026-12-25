use genco::lang::rust;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsShoutySnakeCase, AsSnakeCase};
use zirbana::app::App;

use crate::location::Library;
use crate::variables::{Entry, LIBRARY, Record, Scalar, Variables, WHOLE, formatted, passage};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn identifier(property: &str) -> String {
    match AsSnakeCase(property).to_string() {
        name if matches!(name.as_str(), "crate" | "self" | "super") => format!("{name}_"),
        name if name == "gen" || syn::parse_str::<syn::Ident>(&name).is_err() => format!("r#{name}"),
        name => name,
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

fn connection(record: &Record) -> rust::Tokens {
    let fields = record.fields().map(|(property, encoding, doc)| (property.to_string(), doc, Scalar::from(encoding).rust.to_owned()));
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
            $(for record in Record::every() join ($['\n']) => $(connection(&record)))
        }
    };
    formatted::<rust::Rust>(&tokens)
}

pub(crate) fn render(app: &App, library: Library) -> String {
    let variables = Variables::new(app, |key| AsShoutySnakeCase(key).to_string());
    let held = |entry: &Entry<'_>| entry.typed.name(|scalar| scalar.rust);
    let fields = variables.entries.iter().map(|entry| (entry.name.clone(), None, held(entry)));
    let source = if library == Library::Embedded { "self::reading" } else { "zirbana_resources" };
    let (shared, own) = variables.shared_and_own(library);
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
        pub const RESOURCES: Resource<Resources> = Resource::new($(quoted(variables.app)), "ZIRBANA");
        $['\n']
        $(for entry in &variables.entries =>
            pub const $(&entry.name)$(if entry.name == "RESOURCES" { _ }): Resource<$(held(entry))> = Resource::new($(quoted(variables.app)), $(quoted(entry.variable.as_ref())));$['\r'])
        $(if library == Library::Embedded {
            $['\n']
            mod reading {
                $(passage(zirbana_resources::SOURCE.lines().filter(|line| *line != "#[macro_export]")))
            }
        })
    };
    formatted(&tokens)
}
