use core::iter;
use std::collections::BTreeSet;
use std::path::Path;

use heck::{AsLowerCamelCase, AsUpperCamelCase};
use itertools::Itertools;
use strum::VariantArray;
use zirbana::resource::connection::{Attributes, Capability, Encoding, Interface};
use zirbana_bindings::typescript::{Spelling, documentation, literal, text};

use crate::access::{Access, Audience, Connection, Entry, Fixtures, Form, LIBRARY, Lease, Library, WHOLE, request_words, unions};
use crate::reader::{Files, Language, Layout};

// --- [MODULES] -------------------------------------------------------------------------

mod clients;
mod queries;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SOURCE_IMPORTS: &str = "allowImportingTsExtensions";

pub(crate) const LAYOUT: Layout = Layout { folder: "zirbana", reader: "resources.ts", library: "zirbana", copies_fixtures: true, sources: || vec![("connections.ts", library())], render };

const CONNECTIONS: &str = "zirbana/connections";

const READING: &str = include_str!("typescript/reading.js");

const LOADING: &str = include_str!("typescript/loading.js");

const SPELLING: Spelling = Spelling { json: "object | string | number | bigint | boolean | null" };

// --- [OPERATIONS] ----------------------------------------------------------------------

fn render(file: &Path, access: &Access<'_>) -> Files {
    let beside = |name: &str, title: &str, source: &str| (file.with_file_name(name), titled(access, title, source));
    let messages = access.messages.declared().map(|types| beside("messages.ts", "Messages", &SPELLING.declarations(types)));
    let queries = access.queries.map(queries::render).transpose()?.map(|source| beside("queries.ts", "Queries", &source));
    let clients = access.clients.as_ref().map(|clients| clients::render(&file.with_file_name("clients.ts"), access, clients)).transpose()?;
    let is_script = access.language == Language::JavaScript && access.audience == Audience::Browser;
    let script = is_script.then(|| (file.with_extension("js"), titled(access, "Resources", &script(access))));
    Ok(iter::once((file.to_owned(), titled(access, "Resources", &reader(access)))).chain(messages).chain(queries).chain(clients.into_iter().flatten()).chain(script).collect())
}

fn titled(access: &Access<'_>, title: &str, source: &str) -> String {
    let checks = if access.language == Language::JavaScript { "\n// @ts-nocheck" } else { "" };
    format!("// {}\n/* eslint-disable */{checks}\n\n{source}", access.heading(title))
}

// --- [TEXT]

pub(crate) fn extension(features: &BTreeSet<String>) -> &'static str { if features.contains(SOURCE_IMPORTS) { "ts" } else { "js" } }

fn join(blocks: impl IntoIterator<Item = String>) -> String { format!("{}\n", blocks.into_iter().filter(|block| !block.is_empty()).format_with("\n\n", |block, format| format(&block.trim_end()))) }

fn object(members: impl Iterator<Item = String>, indentation: &str) -> String { format!("{{\n{}{indentation}}}", members.map(|member| format!("{indentation}    {member}\n")).join("")) }

fn exported(description: Option<&str>, name: &str, annotation: &str, value: &str) -> String { format!("{}export const {name}: {annotation} = {value};", documentation("", description)) }

// --- [CONNECTIONS]

const fn scalar(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Text | Encoding::Secret => "string",
        Encoding::Port | Encoding::Integer => "number",
        Encoding::Flag => "boolean",
    }
}

fn fields_name(interface: Interface) -> String { format!("{}Fields", AsLowerCamelCase(interface.to_string())) }

fn fields(interface: Interface, audience: Audience) -> String {
    let fields = audience.fields(interface).map(|(property, Attributes { encoding, description, .. })| {
        let absent = if property.is_nullable() { r#", "absent""# } else { "" };
        format!("{}    {}: [{}, {}{absent}],\n", documentation("    ", description), property.member(), text(&property.to_string()), text(encoding.into_str()))
    });
    let role = interface.role().map(|role| format!("    role: {},\n", text(role)));
    format!("{{\n{}}}", fields.chain(role).join(""))
}

fn connection(interface: Interface, audience: Audience) -> String {
    let capabilities = audience.capabilities(interface);
    let sends = capabilities.contains(&Capability::Sender);
    let receives = capabilities.iter().any(|capability| *capability != Capability::Sender);
    let variance = iter::chain(sends.then_some("in "), receives.then_some("out ")).join("");
    let parameters = if capabilities.is_empty() { String::new() } else { format!("<{variance}Message = Payload>") };
    let message = capabilities.first().map_or_default(|_| {
        format!(
            "
    /** JSON Schema of its messages. Absent where the definition declares none. */
    readonly message?: MessageSchema<Message>;
    /** Type of its messages alone, never a value. */
    readonly [carried]?: ({}) => {};
",
            if sends { "message: Message" } else { "" },
            if receives { "Message" } else { "void" }
        )
    });
    let (name, fields, description) = (fields_name(interface), fields(interface, audience), documentation("", Some(interface.description())));
    format!(
        "/** Fields of `{interface}`, as `read` takes them. */
export const {name} = {fields} as const;

{description}export interface {interface}{parameters} extends Reading<typeof {name}> {{{message}}}"
    )
}

fn connections(interfaces: &BTreeSet<Interface>, audience: Audience) -> String {
    let has_messages = interfaces.iter().any(|&interface| !audience.capabilities(interface).is_empty());
    let carried = has_messages.then(|| "declare const carried: unique symbol;".to_owned());
    let read = exported(Some("Reads a value or connection of an app by its form. An error names each variable that is missing or malformed."), "read", "Read", "decoding.read");
    join(
        [include_str!("typescript/reading.d.ts").to_owned(), format!("{} as Decoding;", READING.trim_end()), read]
            .into_iter()
            .chain(carried)
            .chain(interfaces.iter().map(|&interface| connection(interface, audience))),
    )
}

fn library() -> String {
    let unions = unions().map(|(capability, members)| format!("export type {capability}<Message = Payload> = {};", members.iter().map(|member| format!("{member}<Message>")).join(" | ")));
    let words = request_words().map(|(word, interface)| (word, fields_name(interface))).collect_vec();
    let fields = exported(
        Some("Fields of the connection that each word of a request gives, such as `postgres`."),
        "connectionFields",
        &object(words.iter().map(|(word, fields)| format!("readonly {word}: typeof {fields};")), ""),
        &object(words.iter().map(|(word, fields)| format!("{word}: {fields},")), ""),
    );
    join([format!("// {LIBRARY}"), connections(&Interface::VARIANTS.iter().copied().collect(), Audience::Server)].into_iter().chain(unions).chain([clients::TYPES.to_owned(), fields]))
}

// --- [RESOURCES]

fn annotation(entry: &Entry<'_>, interface: Interface) -> String {
    match entry.connection().and_then(|connection| connection.message.as_ref()) {
        Some(message) => format!("{interface}<{}>", message.name),
        None => interface.to_string(),
    }
}

fn entry_type(entry: &Entry<'_>) -> String {
    match &entry.form {
        Form::Setting(encoding) => scalar(*encoding).to_owned(),
        Form::Connection(connection) => annotation(entry, connection.interface),
    }
}

fn entry_form(entry: &Entry<'_>) -> String {
    match &entry.form {
        Form::Setting(encoding) => text(encoding.into_str()),
        Form::Connection(Connection { interface, message: None, .. }) => fields_name(*interface),
        Form::Connection(Connection { interface, message: Some(message), .. }) => format!("{{ ...{}, message: {} }}", fields_name(*interface), literal(&message.schema)),
    }
}

fn reader(access: &Access<'_>) -> String {
    let app = &text(access.app.as_ref());
    let interfaces = access.interfaces();
    let connected = match access.library {
        Library::Embedded => connections(&interfaces, access.audience),
        Library::Referenced => {
            let has_fixtures = access.fixtures.as_ref().is_some_and(|fixtures| !fixtures.processes.is_empty()) || access.leases().next().is_some();
            let values = interfaces.iter().map(|&interface| fields_name(interface)).chain(["read".to_owned()]).join(", ");
            let types = interfaces.iter().map(ToString::to_string).chain(has_fixtures.then(|| "Fixture".to_owned())).chain(["Values".to_owned()]).join(", ");
            format!("import {{ {values} }} from \"{CONNECTIONS}\";\nimport type {{ {types} }} from \"{CONNECTIONS}\";")
        }
    };
    let messages = access.entries.iter().filter_map(|entry| Some(&entry.connection()?.message.as_ref()?.name)).unique().join(", ");
    let messages = if messages.is_empty() { messages } else { format!("import type {{ {messages} }} from \"./messages.js\";") };
    let (values, loading) = match access.audience {
        Audience::Server => ("values?: Values", None),
        Audience::Browser => ("values: Values", Some(format!("{} as (url?: string, init?: RequestInit) => Promise<Resources>;", LOADING.trim_end()))),
    };

    let entries = access.entries.iter();
    let members = entries.clone().map(|entry| format!("readonly {}: {};", entry.key, entry_type(entry)));
    let resources = format!("{}export interface Resources {}", documentation("", Some(&access.description())), object(members, ""));
    let table = format!("const entries = {} as const;", table(access));
    let whole = exported(Some(WHOLE), "resources", &format!("({values}) => Resources"), &format!("(values) => read({app}, [\"\", entries], values)"));
    let single = entries.map(|entry| {
        let name = format!("get{}", AsUpperCamelCase(entry.key.as_ref()));
        exported(None, &name, &format!("({values}) => {}", entry_type(entry)), &format!("(values) => read({app}, entries.{}, values)", entry.key))
    });
    let fixtures = access.fixtures.as_ref().map(|declared| fixtures(access, declared));
    join([messages, connected, resources, table, whole].into_iter().chain(loading).chain(single).chain(fixtures))
}

fn table(access: &Access<'_>) -> String { object(access.entries.iter().map(|entry| format!("{}: [{}, {}],", entry.key, text(entry.variable.as_ref()), entry_form(entry))), "") }

fn script(access: &Access<'_>) -> String {
    let app = &text(access.app.as_ref());
    let runtime = [READING, LOADING].map(|code| format!("{};", code.trim_end()));
    let fields = access.interfaces().into_iter().map(|interface| format!("const {} = {};", fields_name(interface), fields(interface, access.audience)));
    let read = |name: &str, entry: &str| format!("export const {name} = (values) => decoding.read({app}, {entry}, values);");
    let single = access.entries.iter().map(|entry| read(&format!("get{}", AsUpperCamelCase(entry.key.as_ref())), &format!("entries.{}", entry.key)));
    join(runtime.into_iter().chain(fields).chain([format!("const entries = {};", table(access)), read("resources", r#"["", entries]"#)]).chain(single))
}

// --- [FIXTURES]

fn fixtures(access: &Access<'_>, Fixtures { local, processes }: &Fixtures<'_>) -> String {
    let app = &text(access.app.as_ref());
    let leases = access.leases().map(|(entry, _, lease)| format!("readonly {}: Fixture<{}>;", entry.key, annotation(entry, lease.interface)));
    let connected = |interface: Option<Interface>| interface.map_or_else(|| "object".to_owned(), |interface| interface.to_string());
    let running = processes.iter().map(|(name, interface)| format!(r#"readonly {}: Pick<Fixture<{}>, "key" | "read">;"#, text(name.as_ref()), connected(*interface)));
    let members = access.leases().map(|(entry, connection, Lease { interface, request })| {
        let own = format!("entries.{}[1]", entry.key);
        let form = if *interface == connection.interface { own } else { format!("{{ ...{own}, ...{} }}", fields_name(*interface)) };
        format!("{}: {{ ...lease({}, {form}), request: {}, local: {local} }},", entry.key, text(entry.key.as_ref()), request.replace('\n', "\n    "))
    });
    let members = members.collect_vec();
    let read = processes.iter().map(|(name, interface)| format!("{name}: lease({name}, {}),", interface.map_or_else(|| "{}".to_owned(), fields_name), name = text(name.as_ref())));
    let lease = if members.is_empty() && processes.is_empty() {
        String::new()
    } else {
        format!("const lease = <Form extends object>(key: string, form: Form) => ({{ key, read: (values: Values) => read({app}, [\"\", form], values) }});\n\n")
    };
    format!(
        r#"interface Leases {}

interface Processes {}

export interface Fixtures extends Omit<Leases, "app"> {{
    readonly app: {{ readonly app: string; readonly resources: Leases; readonly processes: Processes }};
}}

{lease}const leases: Leases = {};

/** What a test leases with `fixture` of the Zirbana SDK: a resource, several together, or `app` with its processes. */
export const fixtures: Fixtures = {{
    ...leases,
    app: {{
        app: {app},
        resources: leases,
        processes: {},
    }},
}};
"#,
        object(leases, ""),
        object(running, ""),
        object(members.into_iter(), ""),
        object(read, "        ")
    )
}
