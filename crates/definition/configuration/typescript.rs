use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use heck::{AsLowerCamelCase, AsUpperCamelCase};
use itertools::Itertools;
use strum::VariantArray;
use zirbana::resource::connection::{Capability, Encoding, Interface};
use zirbana_bindings::typescript::{Spelling, documentation, literal, text};

use crate::access::{Access, Audience, Connection, Entry, Fixtures, Form, LIBRARY, Lease, Library, WHOLE, request_words, unions};
use crate::errors::unwritten;
use crate::writer::{Content, Files, Layout, Writer};

// --- [MODULES] -------------------------------------------------------------------------

mod clients;
mod queries;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SOURCE_IMPORTS: &str = "allowImportingTsExtensions";

const TYPESCRIPT: Layout =
    Layout { folder: "zirbana", reader: "resources.ts", beside: &[(Content::Messages, "messages.ts"), (Content::Queries, "queries.ts"), (Content::Clients, "clients.ts")], copies_fixtures: true };

const CONNECTIONS: &str = "zirbana/connections";

const UNCHECKED: &str = "\n// @ts-nocheck";

const READING: &str = include_str!("typescript/reading.js");

const LOADING: &str = include_str!("typescript/loading.js");

const SPELLING: Spelling = Spelling { json: "object | string | number | bigint | boolean | null" };

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct TypeScript;

impl Writer for TypeScript {
    fn layout(&self) -> &'static Layout { &TYPESCRIPT }

    fn library(&self) -> String { library() }

    fn write(&self, content: Content, file: PathBuf, access: &Access<'_>) -> Files { written(content, &file, access, "") }
}

pub(crate) struct JavaScript;

impl Writer for JavaScript {
    fn layout(&self) -> &'static Layout { &TYPESCRIPT }

    fn library(&self) -> String { library() }

    fn write(&self, content: Content, file: PathBuf, access: &Access<'_>) -> Files {
        let script = matches!((content, access.audience), (Content::Reader, Audience::Browser)).then(|| (file.with_extension("js"), titled(access, "Resources", UNCHECKED, &script(access))));
        Ok(written(content, &file, access, UNCHECKED)?.into_iter().chain(script).collect())
    }
}

struct Module {
    file: PathBuf,
    title: String,
    source: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn written(content: Content, file: &Path, access: &Access<'_>, checks: &str) -> Files {
    let module = |title: &str, source| vec![Module { file: file.to_owned(), title: title.to_owned(), source }];
    let modules = match content {
        Content::Reader => module("Resources", reader(access)),
        Content::Connections => module("Connections", connections(&access.interfaces(), access.audience)),
        Content::Messages => module("Messages", SPELLING.declarations(&access.messages.types)),
        Content::Queries => module("Queries", queries::render(access).map_err(unwritten)?),
        Content::Clients => clients::modules(access, file)?,
    };
    let stubs = matches!(content, Content::Clients).then(|| clients::stubs(access, file)).into_iter().flatten();
    Ok(modules.into_iter().map(|Module { file, title, source }| (file, titled(access, &title, checks, &source))).chain(stubs).collect())
}

fn titled(access: &Access<'_>, title: &str, checks: &str, source: &str) -> String { format!("// {}\n/* eslint-disable */{checks}\n\n{source}", access.heading(title)) }

// --- [TEXT]

fn join(blocks: impl IntoIterator<Item = String>) -> String { format!("{}\n", blocks.into_iter().filter(|block| !block.is_empty()).format_with("\n\n", |block, format| format(&block.trim_end()))) }

fn object(members: impl Iterator<Item = String>, indentation: &str) -> String { format!("{{\n{}{indentation}}}", members.map(|member| format!("{indentation}    {member}\n")).join("")) }

fn exported(description: Option<&str>, name: &str, annotation: &str, value: &str) -> String { format!("{}export const {name}: {annotation} = {value};", documentation("", description)) }

// --- [CONNECTIONS]

const fn form(encoding: Encoding) -> (&'static str, &'static str) {
    match encoding {
        Encoding::Text => ("text", "string"),
        Encoding::Secret => ("secret", "string"),
        Encoding::Port => ("port", "number"),
        Encoding::Flag => ("flag", "boolean"),
        Encoding::Integer => ("integer", "number"),
    }
}

fn fields_name(interface: Interface) -> String { format!("{}Fields", AsLowerCamelCase(interface.to_string())) }

fn fields(interface: Interface, audience: Audience) -> String {
    let fields = audience.fields(interface).map(|field| {
        let absent = if field.property.is_nullable() { r#", "absent""# } else { "" };
        format!("{}    {}: [{}, {}{absent}],\n", documentation("    ", field.description), field.property.member(), text(&field.property.to_string()), text(form(field.encoding).0))
    });
    let role = interface.role().map(|role| format!("    role: {},\n", text(role)));
    format!("{{\n{}}}", fields.chain(role).join(""))
}

fn connection(interface: Interface, audience: Audience) -> String {
    let capabilities = audience.capabilities(interface);
    let (sends, receives) = (capabilities.contains(&Capability::Sender), capabilities.iter().any(|capability| matches!(capability, Capability::Receiver | Capability::Subscriber)));
    let (parameters, carried) = match (sends, receives) {
        (true, true) => ("<in out Message = Payload>", Some("(message: Message) => Message")),
        (true, false) => ("<in Message = Payload>", Some("(message: Message) => void")),
        (false, true) => ("<out Message = Payload>", Some("() => Message")),
        (false, false) => ("", None),
    };
    let message = carried.map_or_default(|carried| {
        format!(
            "
    /** JSON Schema of its messages. Absent where the definition declares none. */
    readonly message?: MessageSchema<Message>;
    /** Type of its messages alone, never a value. */
    readonly [carried]?: {carried};
"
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
        Form::Setting(encoding) => form(*encoding).1.to_owned(),
        Form::Connection(connection) => annotation(entry, connection.interface),
    }
}

fn entry_form(entry: &Entry<'_>) -> String {
    match &entry.form {
        Form::Setting(encoding) => text(form(*encoding).0),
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
        let members = [
            format!("key: {},", text(entry.key.as_ref())),
            format!("request: {},", request.replace('\n', "\n        ")),
            format!("read: (values) => read({app}, [\"\", {form}], values),"),
            "local,".to_owned(),
        ];
        format!("{}: {},", entry.key, object(members.into_iter(), "    "))
    });
    let members = members.collect_vec();
    let declared = if members.is_empty() { String::new() } else { format!("const local = {local} as const;\n\n") };
    let read = processes.iter().map(|(name, interface)| {
        let read = interface.map_or_else(|| "() => ({})".to_owned(), |interface| format!("(values) => read({app}, [\"\", {}], values)", fields_name(interface)));
        format!("{name}: {{ key: {name}, read: {read} }},", name = text(name.as_ref()))
    });
    format!(
        r#"interface Leases {}

interface Processes {}

export interface Fixtures extends Omit<Leases, "app"> {{
    readonly app: {{ readonly app: string; readonly resources: Leases; readonly processes: Processes }};
}}

{declared}const leases: Leases = {};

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
