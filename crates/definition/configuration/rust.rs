use std::collections::BTreeMap;

use genco::{lang::rust, quote, tokens::quoted};
use heck::{AsShoutySnakeCase, AsSnakeCase};
use itertools::Itertools;
use zirbana::resource::connection::Encoding;

use crate::discovery::Library;
use crate::variables::{LIBRARY, Record, Variables, WHOLE, format_source, template};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod messages;
#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [VALUES] --------------------------------------------------------------------------

const ATTRIBUTES: &str = r#"#![cfg_attr(rustfmt, rustfmt::skip)]
#![allow(unused, unreachable_pub, clippy::all, clippy::pedantic, clippy::nursery, reason = "an app uses a part of this file and formats none of it")]"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn identifier(key: &str) -> String {
    let name = AsSnakeCase(key).to_string();
    match syn::parse_str::<syn::Ident>(&name) {
        _ if name.is_empty() => "field".to_owned(),
        _ if name.starts_with(|first: char| first.is_ascii_digit()) => format!("_{name}"),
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
    let fields = record.fields().map(|field| {
        let value = if field.is_database_url { "DatabaseUrl" } else { scalar(field.encoding) };
        let annotation = if field.property.is_nullable() { format!("Option<{value}>") } else { value.to_owned() };
        (field.property.to_string(), field.description, annotation)
    });
    declaration(&record.interface.to_string(), record.interface.description(), fields)
}

#[must_use]
pub fn library() -> String {
    let tokens = quote! {
        $(format!("// {LIBRARY}"))
        $['\n']
        use crate::reading::{DatabaseUrl, Secret, Value, Variables, record};
        $['\n']
        record! {
            $(for record in Record::shared() join ($['\n']) => $(connection(record)))
        }
    };
    format_source::<rust::Rust>(&tokens)
}

pub(crate) fn render(variables: &Variables<'_>) -> String {
    let app = &quote!($(quoted(variables.app.as_ref())));
    let is_shared = variables.library == Library::Referenced;
    let source = if is_shared { "zirbana_resources" } else { "self::reading" };
    let shared = variables.records.iter().filter(|_| is_shared);
    let own = variables.records_without_leases().into_iter().filter(|_| !is_shared);
    let entries = variables.entries.iter().map(|entry| {
        let connection = entry.value_type.name(scalar);
        let form = entry.message.as_ref().filter(|_| is_shared).map(|message| format!("Channel<{connection}, messages::{}>", message.name)).unwrap_or(connection);
        let request = entry
            .request
            .as_ref()
            .filter(|_| is_shared)
            .map(|request| format!(".with_request(Request {{ key: {:?}, declaration: {request:?}, local: Some({:?}) }})", entry.key.as_ref(), variables.local));
        (AsShoutySnakeCase(entry.key.as_ref()).to_string(), entry.variable.as_ref(), form, request)
    });
    let entries = &entries.collect_vec();
    let fields = entries.iter().map(|(property, _, form, _)| (property.clone(), None, form.clone()));
    let schemas =
        variables.entries.iter().filter(|_| is_shared).filter_map(|entry| entry.message.as_ref()).map(|message| (message.name.as_str(), message.schema.to_string())).collect::<BTreeMap<_, _>>();
    let processes = variables.processes.iter().map(|(name, record)| {
        let connection = record.map_or("()", |_| "Endpoint");
        format!("pub const {}: AppProcess<{connection}> = AppProcess::new({:?}, {:?});", AsShoutySnakeCase(name.as_ref()), variables.app.as_ref(), name.as_ref())
    });
    let tokens: rust::Tokens = quote! {
        $(format!("// {}", variables.heading("Resources")))
        $ATTRIBUTES
        $['\n']
        $(if !variables.messages.declarations.is_empty() => pub mod messages;$['\n'])
        pub(crate) use $source::record;
        $(for record in shared => pub use $source::$(record.interface.to_string());$['\r'])
        $(if !schemas.is_empty() => pub use $source::{Channel, Message};$['\r'])
        pub use $source::{DatabaseUrl, Fault, Reason, Request, Resource, Secret, Unset, Value, Variables};
        $['\n']
        record! {
            $(for record in own => $(connection(record))$['\n'])
            $(declaration("Resources", &variables.description(), fields))
        }
        $['\n']
        $(for (message, schema) in schemas =>
            impl Message for messages::$message {
                const SCHEMA: &'static str = $(format!("{schema:?}"));
            }$['\n']
        )
        $(format!("/// {WHOLE}"))
        pub const RESOURCES: Resource<Resources> = Resource::new($app, "ZIRBANA");
        $['\n']
        $(for (property, variable, form, request) in entries =>
            pub const $property$(if matches!(property.as_str(), "APP" | "RESOURCES") { _ }): Resource<$form> = Resource::new($app, $(quoted(*variable)))$(request.as_ref());$['\r'])
        $(if is_shared {
            $['\n']
            pub use $source::{App, AppProcess};
            $("/// The app with its resources and processes, as a test leases it.")
            pub const APP: App = App { name: $app };
            $['\n']
            pub mod processes {
                use $source::{AppProcess, Endpoint};
                $['\n']
                $(for process in processes => $process$['\r'])
            }
        })
        $(if !is_shared {
            $['\n']
            mod reading {
                $(template(zirbana_resources::SOURCE.lines().filter(|line| *line != "#[macro_export]")))
            }
        })
    };
    format_source(&tokens)
}
