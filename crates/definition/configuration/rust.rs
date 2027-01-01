use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use heck::AsShoutySnakeCase;
use itertools::Itertools;
use strum::VariantArray;
use zirbana::resource::connection::{Attributes, Encoding, Interface};
use zirbana_bindings::rust::{declarations, documentation, identifier};

use crate::access::{Access, Audience, Connection, Entry, Fixtures, Form, LIBRARY, Library, WHOLE};
use crate::reader::{Files, Layout};

// --- [MODULES] -------------------------------------------------------------------------

mod clients;
mod queries;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LAYOUT: Layout = Layout { folder: "resources", reader: "mod.rs", library: "zirbana-resources", copies_fixtures: false, sources: || vec![("connections.rs", library())], render };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

fn render(path: &Path, access: &Access<'_>) -> Files {
    let connections = (access.library == Library::Embedded).then(|| {
        let reading = include_str!("rust/reading.rs").replace("#[macro_export]\n", "").replace("$crate::", "");
        ("connections.rs", file(access, "Connections", &format!("{reading}\n{}", records(access.interfaces(), access.audience))))
    });
    let messages = access.messages.declared().map(|types| ("messages.rs", file(access, "Messages", &declarations(types, access.messages.names.values().map(String::as_str)))));
    let queries = access.queries.map(|queries| queries::render(access, queries)).transpose()?.map(|text| ("queries.rs", text));
    let clients = access.clients.as_ref().map(|clients| clients::render(&path.with_file_name("clients.rs"), access, clients)).transpose()?;
    let beside = iter::chain(connections, messages).chain(queries).map(|(name, text)| (path.with_file_name(name), text));
    Ok(iter::once((path.to_owned(), reader(access))).chain(beside).chain(clients.into_iter().flatten()).collect())
}

fn library() -> String { format!("// {LIBRARY}\n\nuse crate::reading::{{DatabaseUrl, Secret, record}};\n\n{}", records(Interface::VARIANTS.iter().copied(), Audience::Server)) }

// --- [TEXT]

fn file(access: &Access<'_>, content: &str, body: &str) -> String {
    const ATTRIBUTES: &str = r#"#![cfg_attr(rustfmt, rustfmt::skip)]
#![allow(elided_lifetimes_in_paths, missing_copy_implementations, missing_debug_implementations, missing_docs, single_use_lifetimes, unnameable_types)]
#![allow(unreachable_pub, unused, unused_lifetimes, unused_qualifications, unused_results)]
#![allow(clippy::all, clippy::nursery, clippy::pedantic, clippy::restriction, reason = "an app uses a part of this file and formats none of it")]"#;
    format!("// {}\n{ATTRIBUTES}\n\n{body}", access.heading(content))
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

fn records(interfaces: impl IntoIterator<Item = Interface>, audience: Audience) -> String {
    let records = interfaces.into_iter().map(|interface| {
        let fields = audience.fields(interface).map(|(property, Attributes { encoding, description, is_database_url, .. })| {
            let value = if is_database_url { "DatabaseUrl" } else { scalar(encoding) };
            let annotation = if property.is_nullable() { format!("Option<{value}>") } else { value.to_owned() };
            (property.to_string(), description, annotation)
        });
        record(&interface.to_string(), interface.description(), fields)
    });
    format!("record! {{\n{}}}\n", records.format("\n"))
}

fn record(name: &str, description: &str, fields: impl Iterator<Item = (String, Option<&'static str>, String)>) -> String {
    let fields = fields.map(|(property, description, annotation)| format!("{}        {}: {annotation} = {property:?},\n", documentation("        ", description), identifier(&property)));
    format!("{}    pub struct {name} {{\n{}    }}\n", documentation("    ", Some(description)), fields.format(""))
}

// --- [RESOURCES]

fn reader(access: &Access<'_>) -> String {
    let (app, entries): (&str, _) = (access.app.as_ref(), &access.entries);
    let source = match access.library {
        Library::Embedded => "self::connections",
        Library::Referenced => "zirbana_resources",
    };
    let modules = [
        (access.library == Library::Embedded).then_some("mod connections;\n"),
        access.messages.declared().map(|_| "pub mod messages;\n"),
        access.queries.map(|_| "pub mod queries;\n"),
        access.clients.as_ref().map(|_| "pub mod clients;\n"),
    ];
    let messages = entries.iter().filter_map(|entry| entry.connection()?.message.as_ref()).map(|message| (message.name.as_str(), message.schema.to_string())).collect::<BTreeMap<_, _>>();

    let shared = ["DatabaseUrl", "Fault", "Reason", "Resource", "Scalar", "Secret", "Unset", "Value"];
    let channels = messages.first_key_value().map(|_| ["Channel", "Message"]).into_iter().flatten();
    let leases = access.fixtures.iter().flat_map(|_| ["App", "AppProcess", "Request"]);
    let names = access.interfaces().iter().map(ToString::to_string).chain(shared.into_iter().chain(channels).chain(leases).map(str::to_owned)).collect::<BTreeSet<_>>();

    let implementations = messages.iter().map(|(message, schema)| format!("impl Message for messages::{message} {{\n    const SCHEMA: &'static str = {schema:?};\n}}\n\n"));
    let constants = entries.iter().map(|entry| {
        let leased = entry.connection().and_then(|connection| connection.lease.as_ref()).zip(access.fixtures.as_ref());
        let (parameter, request) = leased.map_or_default(|(lease, fixtures)| {
            let key: &str = entry.key.as_ref();
            (", Request", format!(".with_request(Request {{ key: {key:?}, declaration: {:?}, local: Some({:?}) }})", lease.request, fixtures.local))
        });
        let variable: &str = entry.variable.as_ref();
        format!("pub const {}: Resource<{}{parameter}> = Resource::new({app:?}, {variable:?}){request};\n", constant(entry), annotation(entry))
    });
    let body = format!(
        "{}
pub(crate) use {source}::record;
pub use {source}::{{{}}};

record! {{
{}}}

{}/// {WHOLE}
pub const RESOURCES: Resource<Resources> = Resource::new({app:?}, \"ZIRBANA\");

{}{}",
        modules.iter().flatten().format(""),
        names.iter().format(", "),
        record("Resources", &access.description(), entries.iter().map(|entry| (property(entry), None, annotation(entry)))),
        implementations.format(""),
        constants.format(""),
        access.fixtures.as_ref().map_or_default(|declared| fixtures(app, source, declared))
    );
    file(access, "Resources", &body)
}

fn fixtures(app: &str, source: &str, Fixtures { processes, .. }: &Fixtures<'_>) -> String {
    let processes = processes.iter().map(|(name, interface)| {
        let connection = interface.map_or_else(|| "()".to_owned(), |interface| interface.to_string());
        let name: &str = name.as_ref();
        format!("    pub const {}: AppProcess<{connection}> = AppProcess::new({app:?}, {name:?});\n", AsShoutySnakeCase(name))
    });
    format!(
        "
/// The app with its resources and processes, as a test leases it.
pub const APP: App = App {{ name: {app:?} }};

pub mod processes {{
    use {source}::{{AppProcess, Endpoint}};

{}}}
",
        processes.format("")
    )
}

fn annotation(entry: &Entry<'_>) -> String {
    match &entry.form {
        Form::Setting(encoding) => scalar(*encoding).to_owned(),
        Form::Connection(Connection { interface, message: None, .. }) => interface.to_string(),
        Form::Connection(Connection { interface, message: Some(message), .. }) => format!("Channel<{interface}, messages::{}>", message.name),
    }
}

fn constant(entry: &Entry<'_>) -> String {
    match property(entry) {
        name if matches!(name.as_str(), "APP" | "RESOURCES") => format!("{name}_"),
        name => name,
    }
}

fn property(entry: &Entry<'_>) -> String { AsShoutySnakeCase(entry.key.as_ref()).to_string() }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use clients::RELEASES;
