use core::iter;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use heck::{AsKebabCase, AsLowerCamelCase, AsUpperCamelCase};
use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::errors::grouped;
use zirbana::resource::message::Reference;

use super::messages::{annotated, declarations};
use super::{Binding, CONNECTIONS, Import, Module, Runtime, SOURCE_IMPORTS, app_heading, documentation, literal_key, object, text};
use crate::access::{Access, Client, Library};
use crate::descriptions::Calls;
use crate::errors::RenderError;
use crate::names::{unique_name, unique_names};
use crate::openapi::{self, Answer, AnswerContent, Body, Description, Encoding, EventData, FieldContent, Location, Operation, PathPart, RequestContent, Results, Status, StreamContent};
use crate::protobuf::Protos;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const TYPES: &str = include_str!("calls.d.ts");

const ADDRESS: &str = r#"Pick<Process, "authority" | "url">"#;
const TRANSPORT: &str = r#"Omit<GrpcTransportOptions, "baseUrl">"#;

const BYTES: &str = "Blob | Uint8Array";

const CONNECT: &str = "@connectrpc/connect";
const CONNECT_NODE: &str = "@connectrpc/connect-node";
const PROTOBUF: &str = "@bufbuild/protobuf";

// --- [TYPES] ---------------------------------------------------------------------------

struct Content {
    annotation: String,
    kind: &'static str,
}

impl Content {
    fn new(annotation: impl Into<String>, kind: &'static str) -> Self { Self { annotation: annotation.into(), kind } }
}

struct Method {
    name: String,
    signature: String,
    row: String,
    failures: Vec<(String, String)>,
}

struct Methods<'api> {
    client: openapi::Client<'api>,
    failure: String,
    taken: BTreeSet<String>,
    shared: BTreeSet<&'static str>,
    forms: Vec<String>,
}

impl Methods<'_> {
    fn shared(&mut self, name: &'static str) -> &'static str {
        self.shared.insert(name);
        name
    }

    fn method(&mut self, name: String, operation: &Operation) -> Method {
        let Operation { description, is_deprecated, method, path, parameters, body, results, failures, .. } = operation;
        let arguments = unique_names(body.as_ref().map(|_| "body"), parameters.iter().map(|parameter| camel(&parameter.argument)));
        let arguments = iter::zip(arguments, parameters).collect_vec();
        let sent = body.as_ref().map(|body| self.body(&name, body));
        let inputs = arguments.iter().map(|(argument, parameter)| (argument.as_str(), parameter.is_required, self.sent(&parameter.schema), parameter.description.as_deref()));
        let inputs = inputs.chain(iter::zip(body, &sent).map(|(body, (annotation, _))| ("body", body.is_required, annotation.clone(), body.description.as_deref()))).collect_vec();
        let absent = |is_required: bool| if is_required { "" } else { " | undefined" };
        let members = inputs.iter().map(|(input, is_required, annotation, _)| format!("readonly {}{}: {annotation}{}", literal_key(input), optional(*is_required), absent(*is_required))).join("; ");
        let input = if inputs.is_empty() { String::new() } else { format!("input{}: {{ {members} }}, ", optional(inputs.iter().any(|(_, is_required, ..)| *is_required))) };
        let (returned, read) = self.results(results);

        let described = |description: Option<&str>| description.map(|text| text.split_whitespace().join(" ")).filter(|text| !text.is_empty());
        let stated = inputs.iter().filter_map(|(input, .., description)| Some(format!("@param input.{input} - {}", described(*description)?)));
        let thrown = failures.iter().map(|Answer { status, description, .. }| {
            let description = described(description.as_deref()).map_or_default(|text| format!(", {text}"));
            format!("@throws {{{}}} {}{description}", self.failure, status_key(*status))
        });
        let lines = description.iter().flat_map(|description| description.lines().map(|line| line.trim_end().to_owned()));
        let lines = lines.chain(stated).chain(thrown).chain(is_deprecated.then(|| "@deprecated".to_owned()));
        let signature = format!("{}    readonly {}: ({input}options?: CallOptions) => {returned};\n", comment("    ", lines), literal_key(&name));

        let template = path.iter().map(|part| match part {
            PathPart::Text(text) => text.clone(),
            PathPart::Argument(argument) => arguments.iter().find(|(_, parameter)| parameter.argument == *argument).map_or_default(|(name, _)| format!("{{{name}}}")),
        });
        let placed = arguments.iter().map(|(argument, parameter)| {
            let place = [location(parameter.location), &parameter.name, encoding(parameter.encoding)];
            format!("{}: [{}]", literal_key(argument), place.into_iter().map(text).join(", "))
        });
        let documented = failures.iter().map(|answer| (answer.status, self.answer(answer))).collect_vec();
        let row = [
            Some(format!("method: {}, path: {}", text(method.as_str()), text(&template.collect::<String>()))),
            table("parameters", placed),
            sent.map(|(_, row)| format!("body: {row}")),
            operation.accepted().map(|accepted| format!("accept: {}", text(&accepted))),
            Some(read),
            table("failures", documented.iter().map(|(status, content)| answer_row(*status, &text(content.kind)))),
        ];
        let row = format!("{}: {{ {} }},", literal_key(&name), row.into_iter().flatten().join(", "));

        let statuses = documented.iter().map(|(status, _)| *status).collect_vec();
        let failures = documented.into_iter().filter_map(|(status, content)| Some((self.status(status, &statuses)?, content.annotation))).collect();
        Method { name, signature, row, failures }
    }

    // --- [REQUESTS]

    fn sent(&self, reference: &Reference) -> String { annotated(self.client.sent(reference)) }

    fn body(&mut self, operation: &str, Body { payload, .. }: &Body) -> (String, String) {
        let row = |kind: &str, media_type: &str| format!("[{}, {}]", text(kind), text(media_type));
        let (kind, bytes, fields) = match &payload.content {
            RequestContent::Json(reference) => return (self.sent(reference), row("json", &payload.media_type)),
            RequestContent::Text if payload.media_type.contains(';') => return ("string".to_owned(), row("text", &payload.media_type)),
            RequestContent::Text => return ("string".to_owned(), row("text", &format!("{}; charset=utf-8", payload.media_type))),
            RequestContent::Bytes => return (BYTES.to_owned(), row("bytes", &payload.media_type)),
            RequestContent::Form(fields) => ("form", ("string", "text"), fields),
            RequestContent::Multipart(fields) => ("multipart", (BYTES, "bytes"), fields),
        };
        let fields = fields.iter().map(|field| {
            let content = match &field.content {
                FieldContent::Text(reference) => Content::new(self.sent(reference), "text"),
                FieldContent::Json(reference) => Content::new(self.sent(reference), "json"),
                FieldContent::Bytes => Content::new(bytes.0, bytes.1),
            };
            let annotation = if field.is_repeated { format!("ReadonlyArray<{}>", content.annotation) } else { content.annotation };
            let member = format!("{}    readonly {}{}: {annotation};\n", documentation("    ", field.description.as_deref()), literal_key(&field.name), optional(field.is_required));
            let row = [text(content.kind), field.is_repeated.to_string()].into_iter().chain(field.media_type.as_deref().map(text));
            (member, format!("{}: [{}]", literal_key(&field.name), row.format(", ")))
        });
        let (members, rows): (String, Vec<_>) = fields.unzip();
        let name = unique_name(&mut self.taken, &format!("{}Body", AsUpperCamelCase(operation)));
        self.forms.push(format!("export interface {name} {{\n{members}}}"));
        (name, format!("[{}, {}, {{ {} }}]", text(kind), text(&payload.media_type), rows.join(", ")))
    }

    // --- [ANSWERS]

    fn received(&self, reference: &Reference) -> String { annotated(self.client.received(reference)) }

    fn answer(&self, answer: &Answer) -> Content {
        match answer.payload.as_ref().map(|payload| &payload.content) {
            Some(AnswerContent::Json(reference)) => Content::new(self.received(reference), "json"),
            Some(AnswerContent::Text) => Content::new("string", "text"),
            Some(AnswerContent::Bytes) => Content::new("Uint8Array<ArrayBuffer>", "bytes"),
            None => Content::new("undefined", "none"),
        }
    }

    fn results(&mut self, results: &Results) -> (String, String) {
        let (status, payload) = match results {
            Results::Whole(documented) => {
                let answers = documented.iter().map(|answer| (answer.status, self.answer(answer))).collect_vec();
                let row = format!("results: {{ {} }}", answers.iter().map(|(status, content)| answer_row(*status, &text(content.kind))).join(", "));
                if let [(_, content)] = answers.as_slice() {
                    let returned = documented.first().payload.as_ref().map_or("void", |_| content.annotation.as_str());
                    return (format!("Promise<{returned}>"), row);
                }
                let statuses = answers.iter().map(|(status, _)| *status).collect_vec();
                let answer = self.shared("Answer");
                let cases = answers.into_iter().filter_map(|(status, content)| Some(format!("{answer}<{}, {}>", self.status(status, &statuses)?, content.annotation)));
                return (format!("Promise<{}>", cases.collect_vec().join(" | ")), row);
            }
            Results::Stream { status, payload } => (*status, payload),
        };
        let read = |events: Option<String>| format!("stream: {{ {} }}", answer_row(status, &format!("[{}]", iter::chain([text(&payload.media_type)], events).join(", "))));
        match &payload.content {
            StreamContent::Lines(reference) => (format!("AsyncIterable<{}>", self.received(reference)), read(None)),
            StreamContent::Events(events) => {
                let events = events.iter().map(|event| (event.name.as_deref(), self.event(&event.data))).collect_vec();
                if let [(None, content)] = events.as_slice() {
                    return (format!("AsyncIterable<{}<string, {}>>", self.shared("ServerSentEvent"), content.annotation), read(Some(text(content.kind))));
                }
                let (listed, other) = (self.shared("ServerSentEvent"), self.shared("UnrecognizedEvent"));
                let rows = events.iter().map(|(name, content)| format!("{}: {}", literal_key(name.unwrap_or_default()), text(content.kind))).join(", ");
                let named = events.iter().filter_map(|(name, content)| Some(format!("{listed}<{}, {}>", text((*name)?), content.annotation)));
                let unnamed = events.iter().find(|(name, _)| name.is_none()).map_or_else(|| other.to_owned(), |(_, content)| format!("{other}<{}>", content.annotation));
                (format!("AsyncIterable<{}>", named.chain([unnamed]).join(" | ")), read(Some(format!("{{ {rows} }}"))))
            }
        }
    }

    fn event(&self, data: &EventData) -> Content {
        match data {
            EventData::Json(reference) => Content::new(self.received(reference), "json"),
            EventData::Text => Content::new("string", "text"),
        }
    }

    fn status(&mut self, status: Status, documented: &[Status]) -> Option<String> {
        let classes = match status {
            Status::Code(code) => return Some(code.as_str().to_owned()),
            Status::Class(class) => vec![class],
            Status::Default => (3..=5).filter(|class| !documented.contains(&Status::Class(*class))).collect(),
        };
        let exact = documented.iter().filter_map(|other| if let Status::Code(code) = other { Some(code) } else { None });
        let exact = exact.filter(|code| classes.contains(&(code.as_u16() / 100))).map(StatusCode::as_str).join(" | ");
        let classes = Some(classes.iter().join(" | ")).filter(|classes| !classes.is_empty())?;
        let whole = format!("{}<{classes}>", self.shared("StatusCode"));
        Some(if exact.is_empty() { whole } else { format!("Exclude<{whole}, {exact}>") })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

pub(super) fn modules(access: &Access<'_>, file: &Path) -> Result<Vec<(PathBuf, Module)>, NEVec<RenderError>> {
    let clients = access.clients.iter().map(|client| {
        let module = match client.calls {
            Calls::OpenApi(description) => http(access, client, description, extension(access, file)),
            Calls::Grpc(protos) => grpc(access, client, protos, extension(access, file))?,
        };
        Ok((folder(client, file).with_extension(file.extension().unwrap_or_default()), module))
    });
    iter::once(Ok((file.to_owned(), runtime(access)))).chain(clients).collect()
}

pub(super) fn stubs(access: &Access<'_>, file: &Path) -> impl Iterator<Item = (PathBuf, String)> {
    access.clients.iter().flat_map(move |client| {
        let folder = folder(client, file);
        client.stubs.iter().map(move |(path, text)| (folder.join(path), format!("// {}\n{text}", access.heading(&format!("Stubs for `{}`", client.process)))))
    })
}

fn folder(client: &Client<'_>, file: &Path) -> PathBuf { file.with_extension("").join(AsKebabCase(client.key.as_ref()).to_string()) }

fn extension(access: &Access<'_>, file: &Path) -> &'static str {
    match file.extension() {
        Some(extension) if extension == "ts" && access.features.contains(SOURCE_IMPORTS) => "ts",
        Some(_) | None => "js",
    }
}

fn reading(access: &Access<'_>, client: &Client<'_>, extension: &str) -> [Import; 2] {
    let types = match access.library {
        Library::Embedded => "../resources.js",
        Library::Referenced => CONNECTIONS,
    };
    [Import::values([format!("get{}", AsUpperCamelCase(client.key.as_ref()))], &format!("../resources.{extension}")), Import::types(["Process"], types)]
}

// --- [RUNTIME]

fn runtime(access: &Access<'_>) -> Module {
    let is_called = |is_described: fn(&Calls) -> bool| access.clients.iter().any(|client| is_described(client.calls));
    let (http, grpc) = (is_called(|calls| matches!(calls, Calls::OpenApi(_))), is_called(|calls| matches!(calls, Calls::Grpc(_))));
    let (types, connections) = match access.library {
        Library::Embedded => (Some(TYPES.to_owned()), "./resources.js"),
        Library::Referenced => (None, CONNECTIONS),
    };
    let shared = types.is_none().then(|| Import::types(["CallOptions", "Failure"], CONNECTIONS)).filter(|_| http);
    let http = http.then(|| Module {
        imports: vec![
            Import::values(["readFileSync"], "node:fs"),
            Import::types(["IncomingMessage"], "node:http"),
            Import::values(["request"], "node:https"),
            Import::types(["RequestOptions"], "node:https"),
            Import::values(["pipeline"], "node:stream"),
        ],
        runtimes: vec![Runtime { types: include_str!("clients.d.ts"), code: include_str!("clients.js"), annotation: "Http" }],
        types: types.into_iter().collect(),
        bindings: vec![
            Binding::asserted(
                "Operations of a process by the table of its calls.",
                "createOperations",
                format!("<Operations>(connection: {ADDRESS}, calls: Calls<Operations>, options?: CallOptions) => Operations"),
                "http.client",
            ),
            Binding::asserted("Whether an error is an answer of a called process, documented or not.", "isFailure", "(error: unknown) => error is Failure".to_owned(), "http.isFailure"),
            Binding::asserted(
                "Tells the documented failures of a client from every other error.",
                "isDocumented",
                "<Documented extends Failure>(calls: object) => (error: unknown) => error is Documented".to_owned(),
                "http.isDocumented",
            ),
        ],
        ..
    });
    let grpc = grpc.then(|| Module {
        imports: vec![
            Import::types(["DescService"], PROTOBUF),
            Import::values(["createClient"], CONNECT),
            Import::types(["Client"], CONNECT),
            Import::values(["createGrpcTransport"], CONNECT_NODE),
            Import::types(["GrpcTransportOptions"], CONNECT_NODE),
            Import::values(["readFileSync"], "node:fs"),
        ],
        bindings: vec![Binding::exported(
            Some("Client of a gRPC service by its generated description. `options` are those of the transport of Connect.".to_owned()),
            "createStub".to_owned(),
            format!("<Service extends DescService>(service: Service, connection: {ADDRESS}, options?: {TRANSPORT}) => Client<Service>"),
            r#"(service, { authority, url }, options) => {
    const trust = authority !== null && url.startsWith("https:") ? { ca: readFileSync(authority) } : {};
    const nodeOptions = { ...trust, ...options?.nodeOptions };
    return createClient(service, createGrpcTransport({ ...options, baseUrl: url, nodeOptions }));
}"#
            .to_owned(),
        )],
        ..
    });
    let module = Module { heading: app_heading(access, "Calls"), imports: iter::chain(shared, [Import::types(["Process"], connections)]).collect(), .. };
    iter::chain(http, grpc).fold(module, Module::with)
}

// --- [HTTP]

fn http(access: &Access<'_>, client: &Client<'_>, description: &Description, extension: &str) -> Module {
    const RESERVED: &[&str] = &[
        "Answer",
        "ArrayBuffer",
        "AsyncIterable",
        "Blob",
        "CallOptions",
        "Calls",
        "Exclude",
        "Failure",
        "Pick",
        "Process",
        "Promise",
        "ReadonlyArray",
        "ServerSentEvent",
        "StatusCode",
        "Uint8Array",
        "UnrecognizedEvent",
    ];
    let name = AsUpperCamelCase(client.key.as_ref()).to_string();
    let (interface, failure) = (format!("{name}Client"), format!("{name}Failure"));
    let mut taken = RESERVED.iter().copied().chain([interface.as_str(), failure.as_str()]).map(str::to_owned).collect();
    let lowered = openapi::Client::new(description, "", &mut taken);
    let mut methods = Methods { client: lowered, failure: failure.clone(), taken, shared: BTreeSet::from(["CallOptions"]), forms: Vec::new() };
    let names = unique_names(None, description.operations.iter().map(|operation| camel(&operation.name)));
    let calls = iter::zip(names, &description.operations).map(|(name, operation)| methods.method(name, operation)).collect_vec();

    let documented = grouped::<_, _, Vec<_>>(calls.iter().flat_map(|call| call.failures.iter().map(|failure| (failure, [text(&call.name)]))));
    let cases = documented.into_iter().map(|((status, body), names)| format!("\n    | {}<{}, {status}, {body}>", methods.shared("Failure"), names.iter().format(" | "))).join("");
    let failures = (!cases.is_empty()).then(|| format!("/** Failures that `{}` documents, told apart by operation and status. */\nexport type {failure} ={cases};", client.process));
    let lacks = description.omissions.iter().filter(|omission| omission.operation.is_some()).map(ToString::to_string);
    let heading = comment("", iter::chain([format!("Operations of `{}`.", client.process)], lacks));
    let operations = format!("{heading}export interface {interface} {{\n{}}}", calls.iter().map(|call| &call.signature).join(""));

    let runtime = &format!("../clients.{extension}");
    let shared = if access.library == Library::Embedded { "../clients.js" } else { CONNECTIONS };
    let [reader, connection] = reading(access, client, extension);
    let guard = failures.is_some().then(|| {
        let imported = Import::values(["isDocumented"], runtime);
        let documentation = format!("Whether an error is a failure that `{}` documents.", client.process);
        (imported, Binding::exported(Some(documentation), format!("is{failure}"), format!("(error: unknown) => error is {failure}"), "isDocumented(calls)".to_owned()))
    });
    let (guarding, guard) = guard.unzip();
    let create = Binding::exported(
        Some(format!("Client of `{}`, at the address the app reads or at another one, such as what a test leased.", client.process)),
        format!("{}Client", AsLowerCamelCase(client.key.as_ref())),
        format!("(connection?: {ADDRESS}, options?: CallOptions) => {interface}"),
        format!("(connection = {}(), options) => createOperations(connection, calls, options)", reader.names.concat()),
    );
    let table = Binding { name: "calls".to_owned(), annotation: Some(format!("Calls<{interface}>")), value: object(calls.into_iter().map(|call| call.row), ""), .. };
    let Methods { client: lowered, shared: used, forms, .. } = methods;
    let imports = iter::chain(guarding, [Import::values(["createOperations"], runtime), reader, Import::types(["Calls"], "../clients.js"), Import::types(used, shared), connection]);
    Module {
        heading: app_heading(access, &format!("Client for `{}`", client.process)),
        imports: imports.collect(),
        types: iter::once(declarations(&lowered.types)).chain(forms).chain([operations]).chain(failures).collect(),
        bindings: [table, create].into_iter().chain(guard).collect(),
        ..
    }
}

// --- [GRPC]

fn grpc(access: &Access<'_>, client: &Client<'_>, protos: &Protos, extension: &str) -> Result<Module, NEVec<RenderError>> {
    const RESERVED: [&str; 6] = ["Client", "GrpcTransportOptions", "Omit", "Pick", "Process", "createStub"];
    let missing = [PROTOBUF, CONNECT, CONNECT_NODE].into_iter().filter(|&package| !access.features.contains(package));
    let missing = missing.map(|package| RenderError::MissingDependency { process: client.process.clone(), dependency: format!("`{package}`") });
    NEVec::try_from_vec(missing.collect()).map_or(Ok(()), Err)?;

    let [reader, connection] = reading(access, client, extension);
    let read = reader.names.concat();
    let services = protos.services().collect_vec();
    let descriptions = services.iter().map(|service| match services.iter().filter(|other| other.name == service.name).count() {
        1 => service.name.clone(),
        _ => AsUpperCamelCase(format!("{}_{}", service.package.replace('.', "_"), service.name)).to_string(),
    });
    let descriptions = unique_names(RESERVED.into_iter().chain([read.as_str()]), descriptions);
    let clients = unique_names([read.as_str()], descriptions.iter().map(|name| format!("{}Client", AsLowerCamelCase(name))));
    let stubs = iter::zip(&services, &descriptions).map(|(service, name)| {
        let imported = if *name == service.name { name.clone() } else { format!("{} as {name}", service.name) };
        Import::values([imported], &format!("./{}/{}_pb.{extension}", AsKebabCase(client.key.as_ref()), service.file.strip_suffix(".proto").unwrap_or(&service.file)))
    });
    let bindings = iter::zip(&services, &descriptions).zip(clients).map(|((service, name), binding)| {
        let address = iter::chain(Some(&service.package).filter(|package| !package.is_empty()), [&service.name]).join(".");
        Binding::exported(
            Some(format!("Client of `{address}`, at the address the app reads or at another one, such as what a test leased.")),
            binding,
            format!("(connection?: {ADDRESS}, options?: {TRANSPORT}) => Client<typeof {name}>"),
            format!("(connection = {read}(), options) => createStub({name}, connection, options)"),
        )
    });
    let imports = [Import::types(["Client"], CONNECT), Import::types(["GrpcTransportOptions"], CONNECT_NODE), Import::values(["createStub"], &format!("../clients.{extension}"))];
    Ok(Module {
        heading: app_heading(access, &format!("Clients for `{}`", client.process)),
        imports: imports.into_iter().chain(stubs).chain([reader, connection]).collect(),
        bindings: bindings.collect(),
        ..
    })
}

// --- [ROWS]

const fn location(location: Location) -> &'static str {
    match location {
        Location::Path => "path",
        Location::Query => "query",
        Location::Header => "header",
        Location::Cookie => "cookie",
    }
}

const fn encoding(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Delimited => "delimited",
        Encoding::Exploded => "exploded",
        Encoding::Verbatim => "verbatim",
        Encoding::Json => "json",
    }
}

fn status_key(status: Status) -> String {
    match status {
        Status::Code(code) => code.as_str().to_owned(),
        Status::Class(class) => format!("{class}XX"),
        Status::Default => "default".to_owned(),
    }
}

fn answer_row(status: Status, content: &str) -> String {
    let key = status_key(status);
    format!("{}: {content}", if let Status::Class(_) = status { text(&key) } else { key })
}

fn table(name: &str, mut rows: impl Iterator<Item = String>) -> Option<String> { Some(rows.join(", ")).filter(|rows| !rows.is_empty()).map(|rows| format!("{name}: {{ {rows} }}")) }

// --- [TEXT]

fn camel(name: &str) -> String { AsLowerCamelCase(name).to_string() }

const fn optional(is_required: bool) -> &'static str { if is_required { "" } else { "?" } }

fn comment(indentation: &str, lines: impl IntoIterator<Item = String>) -> String {
    match lines.into_iter().collect_vec().as_slice() {
        [] => String::new(),
        [only] => documentation(indentation, Some(only)),
        lines => {
            let lines = lines.iter().map(|line| format!("{indentation} * {}", line.replace("*/", r"*\/")));
            format!("{indentation}/**\n{}{indentation} */\n", lines.map(|line| [line.trim_end(), "\n"].concat()).collect::<String>())
        }
    }
}
