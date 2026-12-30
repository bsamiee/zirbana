use std::collections::BTreeMap;
use std::path::PathBuf;

use genco::{lang::rust, quote, tokens::quoted};
use heck::{AsShoutySnakeCase, AsSnakeCase};
use strum::VariantArray;
use zirbana::resource::connection::{Encoding, Interface};
use zirbana_resources::Module;

use crate::access::{Access, Audience, Connection, Entry, Fixtures, Form, LIBRARY, Library, WHOLE};
use crate::errors::unwritten;
use crate::writer::{Content, Files, Layout, Writer, format_source};

// --- [MODULES] -------------------------------------------------------------------------

mod clients;
mod messages;
mod queries;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LAYOUT: Layout = Layout {
    folder: "resources",
    reader: "mod.rs",
    beside: &[(Content::Connections, "connections.rs"), (Content::Messages, "messages.rs"), (Content::Queries, "queries.rs"), (Content::Clients, "clients.rs")],
    copies_fixtures: false,
};

const ATTRIBUTES: &str = r#"#![cfg_attr(rustfmt, rustfmt::skip)]
#![allow(elided_lifetimes_in_paths, missing_copy_implementations, missing_debug_implementations, missing_docs, single_use_lifetimes, unnameable_types)]
#![allow(unreachable_pub, unused, unused_lifetimes, unused_qualifications, unused_results)]
#![allow(clippy::all, clippy::nursery, clippy::pedantic, clippy::restriction, reason = "an app uses a part of this file and formats none of it")]"#;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Rust;

impl Writer for Rust {
    fn layout(&self) -> &'static Layout { &LAYOUT }

    fn library(&self) -> String {
        let tokens = quote! {
            $(format!("// {LIBRARY}"))
            $['\n']
            use crate::reading::{DatabaseUrl, Secret, record};
            $['\n']
            $(records(Interface::VARIANTS.iter().copied(), Audience::Server))
        };
        format_source::<rust::Rust>(&tokens)
    }

    fn write(&self, content: Content, path: PathBuf, access: &Access<'_>) -> Files {
        let text = match content {
            Content::Reader => reader(access),
            Content::Connections => connections(access),
            Content::Messages => messages::render(access),
            Content::Queries => queries::render(access).map_err(unwritten)?,
            Content::Clients => return clients::render(&path, access),
        };
        Ok(vec![(path, text)])
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [TEXT]

fn file(access: &Access<'_>, content: &str, body: &str) -> String { format!("// {}\n{ATTRIBUTES}\n\n{body}", access.heading(content)) }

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

// --- [CONNECTIONS]

fn connections(access: &Access<'_>) -> String { file(access, "Connections", &format!("{}\n{}", Module::Reading.source(), format_source::<rust::Rust>(&records(access.interfaces(), access.audience)))) }

fn records(interfaces: impl IntoIterator<Item = Interface>, audience: Audience) -> rust::Tokens {
    let records = interfaces.into_iter().map(|interface| {
        let fields = audience.fields(interface).map(|field| {
            let value = if field.is_database_url { "DatabaseUrl" } else { scalar(field.encoding) };
            let annotation = if field.property.is_nullable() { format!("Option<{value}>") } else { value.to_owned() };
            (field.property.to_string(), field.description, annotation)
        });
        record(&interface.to_string(), interface.description(), fields)
    });
    quote! {
        record! {
            $(for record in records join ($['\n']) => $record)
        }
    }
}

fn record(name: &str, description: &str, fields: impl IntoIterator<Item = (String, Option<&'static str>, String)>) -> rust::Tokens {
    quote! {
        $(format!("/// {description}"))
        pub struct $name {
            $(for (property, description, annotation) in fields =>
                $(description.map(|text| format!("/// {text}")))
                $(identifier(&property)): $annotation = $(quoted(property)),$['\r']
            )
        }
    }
}

// --- [RESOURCES]

fn property(entry: &Entry<'_>) -> String { AsShoutySnakeCase(entry.key.as_ref()).to_string() }

fn constant(entry: &Entry<'_>) -> String {
    match property(entry) {
        name if matches!(name.as_str(), "APP" | "RESOURCES") => format!("{name}_"),
        name => name,
    }
}

fn annotation(entry: &Entry<'_>) -> String {
    match &entry.form {
        Form::Setting(encoding) => scalar(*encoding).to_owned(),
        Form::Connection(Connection { interface, message: None, .. }) => interface.to_string(),
        Form::Connection(Connection { interface, message: Some(message), .. }) => format!("Channel<{interface}, messages::{}>", message.name),
    }
}

fn reader(access: &Access<'_>) -> String {
    let (app, entries) = (&quote!($(quoted(access.app.as_ref()))), &access.entries);
    let source = match access.library {
        Library::Embedded => "self::connections",
        Library::Referenced => "zirbana_resources",
    };
    let request = |entry: &Entry<'_>| {
        let (lease, fixtures) = entry.connection()?.lease.as_ref().zip(access.fixtures.as_ref())?;
        Some(format!(".with_request(Request {{ key: {:?}, declaration: {:?}, local: Some({:?}) }})", entry.key.as_ref(), lease.request, fixtures.local))
    };
    let messages = entries.iter().filter_map(|entry| entry.connection()?.message.as_ref()).map(|message| (message.name.as_str(), message.schema.to_string())).collect::<BTreeMap<_, _>>();
    let tokens: rust::Tokens = quote! {
        $(if access.library == Library::Embedded => mod connections;)
        $(if Content::Messages.is_written(access) => pub mod messages;)
        $(if Content::Queries.is_written(access) => pub mod queries;)
        $(if Content::Clients.is_written(access) => pub mod clients;)
        $['\n']
        pub(crate) use $source::record;
        $(for interface in access.interfaces() => pub use $source::$(interface.to_string());$['\r'])
        $(if !messages.is_empty() => pub use $source::{Channel, Message};)
        $(if access.library == Library::Referenced => pub use $source::Request;)
        pub use $source::{DatabaseUrl, Fault, Reason, Rejection, Resource, Scalar, Secret, Unset, Value, Variables};
        $['\n']
        record! {
            $(record("Resources", &access.description(), entries.iter().map(|entry| (property(entry), None, annotation(entry)))))
        }
        $['\n']
        $(for (message, schema) in messages =>
            impl Message for messages::$message {
                const SCHEMA: &'static str = $(format!("{schema:?}"));
            }$['\n']
        )
        $(format!("/// {WHOLE}"))
        pub const RESOURCES: Resource<Resources> = Resource::new($app, "ZIRBANA");
        $['\n']
        $(for entry in entries =>
            pub const $(constant(entry)): Resource<$(annotation(entry))$(if request(entry).is_some() { , Request })> = Resource::new($app, $(quoted(entry.variable.as_ref())))$(request(entry));$['\r'])
        $(access.fixtures.as_ref().map(|declared| fixtures(access, source, declared)))
    };
    file(access, "Resources", &format_source(&tokens))
}

fn fixtures(access: &Access<'_>, source: &str, Fixtures { processes, .. }: &Fixtures<'_>) -> rust::Tokens {
    let app: &str = access.app.as_ref();
    let processes = processes.iter().map(|(name, interface)| {
        let connection = interface.map_or_else(|| "()".to_owned(), |interface| interface.to_string());
        format!("pub const {}: AppProcess<{connection}> = AppProcess::new({app:?}, {:?});", AsShoutySnakeCase(name.as_ref()), name.as_ref())
    });
    quote! {
        $['\n']
        pub use $source::{App, AppProcess};
        $("/// The app with its resources and processes, as a test leases it.")
        pub const APP: App = App { name: $(quoted(app)) };
        $['\n']
        pub mod processes {
            use $source::{AppProcess, Endpoint};
            $['\n']
            $(for process in processes => $process$['\r'])
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use clients::RELEASES;
