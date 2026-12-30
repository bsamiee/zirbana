use core::iter;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use heck::{AsLowerCamelCase, AsUpperCamelCase};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_json::Value;
use strum::VariantArray;
use zirbana::resource::connection::{Capability, Encoding, Interface};

use crate::access::{Access, Audience, Connection, Entry, Fixtures, Form, LIBRARY, Lease, Library, WHOLE, request_words, unions};
use crate::errors::{RenderError, unwritten};
use crate::names::is_identifier;
use crate::writer::{Content, Files, Layout, Writer};

// --- [MODULES] -------------------------------------------------------------------------

mod clients;
mod messages;
mod queries;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SOURCE_IMPORTS: &str = "allowImportingTsExtensions";

const TYPESCRIPT: Layout =
    Layout { folder: "zirbana", reader: "resources.ts", beside: &[(Content::Messages, "messages.ts"), (Content::Queries, "queries.ts"), (Content::Clients, "clients.ts")], copies_fixtures: true };

const JAVASCRIPT: Layout = Layout { reader: "resources.js", beside: &[(Content::Messages, "messages.js"), (Content::Queries, "queries.js"), (Content::Clients, "clients.js")], ..TYPESCRIPT };

const CONNECTIONS: &str = "zirbana/connections";

const UNCHECKED: &str = "// @ts-nocheck";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [WRITERS]

pub(crate) struct TypeScript;

impl Writer for TypeScript {
    fn layout(&self) -> &'static Layout { &TYPESCRIPT }

    fn library(&self) -> String { library().typescript() }

    fn write(&self, content: Content, file: PathBuf, access: &Access<'_>) -> Files { written(content, &file, access, |file, module| vec![(file, module.typescript())]) }
}

pub(crate) struct JavaScript;

impl Writer for JavaScript {
    fn layout(&self) -> &'static Layout { &JAVASCRIPT }

    fn library(&self) -> String { library().javascript() }

    fn write(&self, content: Content, file: PathBuf, access: &Access<'_>) -> Files {
        written(content, &file, access, |file, module| {
            let declarations = (file.with_extension("d.ts"), module.declarations());
            (!module.bindings.is_empty()).then(|| (file, module.javascript())).into_iter().chain([declarations]).collect()
        })
    }
}

// --- [MODULES]

struct Module {
    heading: String = String::new(),
    imports: Vec<Import> = Vec::new(),
    runtimes: Vec<Runtime> = Vec::new(),
    types: Vec<String> = Vec::new(),
    bindings: Vec<Binding> = Vec::new(),
}

impl Module {
    fn typescript(&self) -> String { join(self.typed().chain(self.runtimes.iter().map(Runtime::typescript)).chain(self.bindings.iter().map(Binding::typescript))) }

    fn javascript(&self) -> String {
        let opening = [self.heading.clone(), UNCHECKED.to_owned(), imported(self.imports.iter().filter(|import| !import.is_type))];
        join(opening.into_iter().chain(self.runtimes.iter().map(|runtime| runtime.code.to_owned())).chain(self.bindings.iter().map(Binding::javascript)))
    }

    fn declarations(&self) -> String { join(self.typed().chain(self.bindings.iter().filter_map(Binding::declaration)).chain(["export {};".to_owned()])) }

    fn typed(&self) -> impl Iterator<Item = String> {
        let opening = [self.heading.clone(), imported(&self.imports)];
        opening.into_iter().chain(self.runtimes.iter().map(|runtime| runtime.types.to_owned())).chain(self.types.iter().cloned())
    }

    fn with(self, part: Self) -> Self {
        Self {
            heading: self.heading,
            imports: iter::chain(self.imports, part.imports).collect(),
            runtimes: iter::chain(self.runtimes, part.runtimes).collect(),
            types: iter::chain(self.types, part.types).collect(),
            bindings: iter::chain(self.bindings, part.bindings).collect(),
        }
    }
}

struct Import {
    is_type: bool,
    names: Vec<String>,
    module: String,
}

impl Import {
    fn values(names: impl IntoIterator<Item: Into<String>>, module: &str) -> Self { Self { is_type: false, names: names.into_iter().map(Into::into).collect(), module: module.to_owned() } }

    fn types(names: impl IntoIterator<Item: Into<String>>, module: &str) -> Self { Self { is_type: true, ..Self::values(names, module) } }
}

struct Runtime {
    types: &'static str,
    code: &'static str,
    annotation: &'static str,
}

impl Runtime {
    fn typescript(&self) -> String { format!("{} as {};", self.code.trim_end(), self.annotation) }
}

struct Binding {
    documentation: Option<String> = None,
    is_exported: bool = false,
    name: String,
    annotation: Option<String> = None,
    is_asserted: bool = false,
    value: String,
}

impl Binding {
    const fn exported(documentation: Option<String>, name: String, annotation: String, value: String) -> Self {
        Self { documentation, is_exported: true, name, annotation: Some(annotation), value, .. }
    }

    fn asserted(documentation: &str, name: &str, annotation: String, value: &str) -> Self {
        Self { is_asserted: true, ..Self::exported(Some(documentation.to_owned()), name.to_owned(), annotation, value.to_owned()) }
    }

    fn typescript(&self) -> String {
        let Self { name, value, .. } = self;
        match &self.annotation {
            Some(annotation) if self.is_asserted => format!("{}const {name} = {value} as {annotation};", self.opening()),
            Some(annotation) => format!("{}const {name}: {annotation} = {value};", self.opening()),
            None => format!("{}const {name} = {value} as const;", self.opening()),
        }
    }

    fn javascript(&self) -> String { format!("{}const {} = {};", self.opening(), self.name, self.value) }

    fn declaration(&self) -> Option<String> {
        let annotation = self.annotation.as_ref().filter(|_| self.is_exported)?;
        Some(format!("{}export declare const {}: {annotation};", documentation("", self.documentation.as_deref()), self.name))
    }

    fn opening(&self) -> String { format!("{}{}", documentation("", self.documentation.as_deref()), if self.is_exported { "export " } else { "" }) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn written(content: Content, file: &Path, access: &Access<'_>, render: impl Fn(PathBuf, Module) -> Vec<(PathBuf, String)>) -> Files {
    let stubs = matches!(content, Content::Clients).then(|| clients::stubs(access, file)).into_iter().flatten();
    Ok(modules(content, file, access)?.into_iter().flat_map(|(file, module)| render(file, module)).chain(stubs).collect())
}

fn modules(content: Content, file: &Path, access: &Access<'_>) -> Result<Vec<(PathBuf, Module)>, NEVec<RenderError>> {
    let module = match content {
        Content::Reader => reader(access),
        Content::Connections => connections(app_heading(access, "Connections"), &access.interfaces(), access.audience),
        Content::Messages => Module { heading: app_heading(access, "Messages"), types: vec![messages::declarations(&access.messages.types)], .. },
        Content::Queries => queries::module(access).map_err(unwritten)?,
        Content::Clients => return clients::modules(access, file),
    };
    Ok(vec![(file.to_owned(), module)])
}

// --- [TEXT]

fn join(blocks: impl Iterator<Item = String>) -> String { format!("{}\n", blocks.filter(|block| !block.is_empty()).format_with("\n\n", |block, format| format(&block.trim_end()))) }

fn imported<'module>(imports: impl IntoIterator<Item = &'module Import>) -> String {
    let named = imports.into_iter().flat_map(|Import { is_type, names, module }| names.iter().map(move |name| ((*is_type, module), name))).collect_vec();
    let sources = named.iter().map(|&(source, _)| source).unique();
    let imports = sources.map(|source @ (is_type, module)| {
        let names = named.iter().filter(|(other, _)| *other == source).map(|&(_, name)| name).sorted().dedup();
        format!("import {}{{ {} }} from \"{module}\";", if is_type { "type " } else { "" }, names.format(", "))
    });
    imports.collect_vec().join("\n")
}

fn app_heading(access: &Access<'_>, content: &str) -> String { format!("// {}\n/* eslint-disable */", access.heading(content)) }

fn documentation(indentation: &str, text: Option<&str>) -> String { text.map_or_default(|text| format!("{indentation}/** {} */\n", text.replace("*/", r"*\/"))) }

fn object(members: impl Iterator<Item = String>, indentation: &str) -> String { format!("{{\n{}{indentation}}}", members.map(|member| format!("{indentation}    {member}\n")).join("")) }

fn text(value: &str) -> String { Value::from(value).to_string() }

fn literal_key(key: &str) -> String {
    match key {
        "__proto__" => format!("[{}]", text(key)),
        _ if is_identifier(key) => key.to_owned(),
        _ => text(key),
    }
}

fn schema_literal(schema: &Value) -> String {
    match schema {
        Value::Object(fields) => format!("{{ {} }}", fields.iter().map(|(key, value)| format!("{}: {}", literal_key(key), schema_literal(value))).join(", ")),
        Value::Array(items) => format!("[{}]", items.iter().map(schema_literal).join(", ")),
        Value::Number(number) if number.as_i64().map_or_else(|| number.is_u64(), |integer| integer.unsigned_abs() >= 1 << f64::MANTISSA_DIGITS) => format!("{number}n"),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => schema.to_string(),
    }
}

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

fn fields(interface: Interface, audience: Audience) -> Binding {
    let fields = audience.fields(interface).map(|field| {
        let absent = if field.property.is_nullable() { ", null" } else { "" };
        format!("{}: [{}, {}{absent}],", field.property.member(), text(&field.property.to_string()), text(form(field.encoding).0))
    });
    let role = interface.role().map(|role| format!("role: {},", text(role)));
    Binding { documentation: Some(format!("Fields of `{interface}`, as `read` takes them.")), name: fields_name(interface), value: object(fields.chain(role), ""), .. }
}

fn declaration(interface: Interface, audience: Audience) -> String {
    let capabilities = audience.capabilities(interface);
    let (sends, receives) = (capabilities.contains(&Capability::Sender), capabilities.iter().any(|capability| matches!(capability, Capability::Receiver | Capability::Subscriber)));
    let (parameters, carried) = match (sends, receives) {
        (true, true) => ("<in out Message = Payload>", Some("(message: Message) => Message")),
        (true, false) => ("<in Message = Payload>", Some("(message: Message) => void")),
        (false, true) => ("<out Message = Payload>", Some("() => Message")),
        (false, false) => ("", None),
    };
    let fields = audience.fields(interface).map(|field| {
        let absent = if field.property.is_nullable() { " | null" } else { "" };
        format!("{}    readonly {}: {}{absent};\n", documentation("    ", field.description), field.property.member(), form(field.encoding).1)
    });
    let role = interface.role().map(|role| format!("    readonly role: {};\n", text(role)));
    let message = carried.map(|carried| {
        format!(
            "    /** JSON Schema of its messages. Absent where the definition declares none. */
    readonly message?: MessageSchema<Message>;
    /** Type of its messages alone, never a value. */
    readonly [carried]?: {carried};
"
        )
    });
    format!("{}export interface {interface}{parameters} {{\n{}}}", documentation("", Some(interface.description())), fields.chain(role).chain(message).join(""))
}

fn connections(heading: String, interfaces: &BTreeSet<Interface>, audience: Audience) -> Module {
    const DECODING: Runtime = Runtime { types: include_str!("typescript/reading.d.ts"), code: include_str!("typescript/reading.js"), annotation: "Decoding" };
    let has_messages = interfaces.iter().any(|&interface| !audience.capabilities(interface).is_empty());
    let types = has_messages.then(|| "declare const carried: unique symbol;".to_owned()).into_iter().chain(interfaces.iter().map(|&interface| declaration(interface, audience)));
    let read = Binding {
        documentation: Some("Reads a value or connection of an app by its form. An error names each variable that is missing or malformed.".to_owned()),
        name: "read".to_owned(),
        annotation: Some("Read".to_owned()),
        value: "decoding.read".to_owned(),
        ..
    };
    Module { heading, runtimes: vec![DECODING], types: types.collect(), bindings: iter::once(read).chain(interfaces.iter().map(|&interface| fields(interface, audience))).collect(), .. }
}

fn library() -> Module {
    let module = connections(format!("// {LIBRARY}"), &Interface::VARIANTS.iter().copied().collect(), Audience::Server);
    let unions = unions().map(|(capability, members)| format!("export type {capability}<Message = Payload> = {};", members.iter().map(|member| format!("{member}<Message>")).join(" | ")));
    let words = request_words().map(|(word, interface)| (word, fields_name(interface))).collect_vec();
    let fields = Binding::exported(
        Some("Fields of the connection that each word of a request gives, such as `postgres`.".to_owned()),
        "connectionFields".to_owned(),
        object(words.iter().map(|(word, fields)| format!("readonly {word}: typeof {fields};")), ""),
        object(words.iter().map(|(word, fields)| format!("{word}: {fields},")), ""),
    );
    let bindings = module.bindings.into_iter().map(|binding| Binding { is_exported: true, ..binding });
    Module { types: module.types.into_iter().chain(unions).chain([clients::TYPES.to_owned()]).collect(), bindings: bindings.chain([fields]).collect(), ..module }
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
        Form::Connection(Connection { interface, message: Some(message), .. }) => format!("{{ ...{}, message: {} }}", fields_name(*interface), schema_literal(&message.schema)),
    }
}

fn reader(access: &Access<'_>) -> Module {
    let app = &text(access.app.as_ref());
    let heading = app_heading(access, "Resources");
    let module = match access.library {
        Library::Embedded => connections(heading, &access.interfaces(), access.audience),
        Library::Referenced => {
            let interfaces = access.interfaces();
            let has_fixtures = access.fixtures.as_ref().is_some_and(|fixtures| !fixtures.processes.is_empty()) || access.leases().next().is_some();
            let values = interfaces.iter().map(|&interface| fields_name(interface)).chain(["read".to_owned()]);
            let types = interfaces.iter().map(ToString::to_string).chain(has_fixtures.then(|| "Fixture".to_owned())).chain(["Values".to_owned()]);
            Module { heading, imports: vec![Import::values(values, CONNECTIONS), Import::types(types, CONNECTIONS)], .. }
        }
    };
    let messages = access.entries.iter().filter_map(|entry| Some(entry.connection()?.message.as_ref()?.name.clone())).unique();
    let messages = Import::types(messages, "./messages.js");
    let (values, loading) = match access.audience {
        Audience::Server => ("values?: Values", None),
        Audience::Browser => ("values: Values", Some(loading())),
    };
    let (runtime, load) = loading.unzip();

    let entries = access.entries.iter();
    let members = entries.clone().map(|entry| format!("readonly {}: {};", entry.key, entry_type(entry)));
    let resources = format!("{}export interface Resources {}", documentation("", Some(&access.description())), object(members, ""));
    let table = entries.clone().map(|entry| format!("{}: [{}, {}],", entry.key, text(entry.variable.as_ref()), entry_form(entry)));
    let table = Binding { name: "entries".to_owned(), value: object(table, ""), .. };
    let whole = Binding::exported(Some(WHOLE.to_owned()), "resources".to_owned(), format!("({values}) => Resources"), format!("(values) => read({app}, [\"\", entries], values)"));
    let single = entries.map(|entry| {
        let name = format!("get{}", AsUpperCamelCase(entry.key.as_ref()));
        Binding::exported(None, name, format!("({values}) => {}", entry_type(entry)), format!("(values) => read({app}, entries.{}, values)", entry.key))
    });
    let (fixture_types, fixture_bindings) = access.fixtures.as_ref().map_or_default(|declared| fixtures(access, declared));
    Module {
        imports: module.imports.into_iter().chain([messages]).collect(),
        runtimes: module.runtimes.into_iter().chain(runtime).collect(),
        types: module.types.into_iter().chain([resources]).chain(fixture_types).collect(),
        bindings: module.bindings.into_iter().chain([table, whole]).chain(load).chain(single).chain(fixture_bindings).collect(),
        ..module
    }
}

fn loading() -> (Runtime, Binding) {
    let load = Binding::exported(
        Some("Resources and settings that the file server of the app publishes.".to_owned()),
        "loadResources".to_owned(),
        "(url?: string, init?: RequestInit) => Promise<Resources>".to_owned(),
        r#"async (url = "/zirbana.json", init) => resources(await server.load(url, init))"#.to_owned(),
    );
    (Runtime { types: "", code: include_str!("typescript/loading.js"), annotation: "{ readonly load: (url: string, init?: RequestInit) => Promise<Values> }" }, load)
}

// --- [FIXTURES]

fn fixtures(access: &Access<'_>, Fixtures { local, processes }: &Fixtures<'_>) -> (Vec<String>, Vec<Binding>) {
    let app = &text(access.app.as_ref());
    let leases = access.leases().map(|(entry, _, lease)| format!("readonly {}: Fixture<{}>;", entry.key, annotation(entry, lease.interface)));
    let connected = |interface: Option<Interface>| interface.map_or_else(|| "object".to_owned(), |interface| interface.to_string());
    let running = processes.iter().map(|(name, interface)| format!(r#"readonly {}: Pick<Fixture<{}>, "key" | "read">;"#, text(name.as_ref()), connected(*interface)));
    let types = vec![
        format!("interface Leases {}", object(leases, "")),
        format!("interface Processes {}", object(running, "")),
        r#"export interface Fixtures extends Omit<Leases, "app"> {
    readonly app: { readonly app: string; readonly resources: Leases; readonly processes: Processes };
}"#
        .to_owned(),
    ];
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
    let declared = (!members.is_empty()).then(|| Binding { name: "local".to_owned(), value: local.clone(), .. });
    let leases = Binding { name: "leases".to_owned(), annotation: Some("Leases".to_owned()), value: object(members.into_iter(), ""), .. };
    let running = processes.iter().map(|(name, interface)| {
        let read = interface.map_or_else(|| "() => ({})".to_owned(), |interface| format!("(values) => read({app}, [\"\", {}], values)", fields_name(interface)));
        format!("{name}: {{ key: {name}, read: {read} }},", name = text(name.as_ref()))
    });
    let fixtures = Binding::exported(
        Some("What a test leases with `fixture` of the Zirbana SDK: a resource, several together, or `app` with its processes.".to_owned()),
        "fixtures".to_owned(),
        "Fixtures".to_owned(),
        format!(
            "{{
    ...leases,
    app: {{
        app: {app},
        resources: leases,
        processes: {},
    }},
}}",
            object(running, "        ")
        ),
    );
    (types, declared.into_iter().chain([leases, fixtures]).collect())
}
