use core::iter;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use heck::{AsKebabCase, AsLowerCamelCase, AsUpperCamelCase};
use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::errors::grouped;
use zirbana::resource::message::Reference;
use zirbana_bindings::typescript::{documentation, literal_key, text};
use zirbana_bindings::{unique_name, unique_names};

use super::{CONNECTIONS, Module, SOURCE_IMPORTS, SPELLING, exported, join, object};
use crate::access::{Access, Client, Library};
use crate::descriptions::Calls;
use crate::errors::RenderError;
use crate::openapi::{self, Answer, Content, Description, Events, Field, FieldContent, Operation, Payload, RequestContent, Results, Status, StreamContent};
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
        let Operation { description, is_deprecated, parameters, body, results, failures, .. } = operation;
        let arguments = unique_names(body.as_ref().map(|_| "body"), parameters.iter().map(|parameter| camel(&parameter.argument)));
        let sent = body.as_ref().map(|body| ("body", body.is_required, self.body(&name, &body.payload.content), body.description.as_deref()));
        let inputs = iter::zip(&arguments, parameters).map(|(argument, parameter)| (argument.as_str(), parameter.is_required, self.sent(&parameter.schema), parameter.description.as_deref()));
        let inputs = inputs.chain(sent).collect_vec();
        let absent = |is_required: bool| if is_required { "" } else { " | undefined" };
        let members = inputs.iter().map(|(input, is_required, annotation, _)| format!("readonly {}{}: {annotation}{}", literal_key(input), optional(*is_required), absent(*is_required))).join("; ");
        let input = if inputs.is_empty() { String::new() } else { format!("input{}: {{ {members} }}, ", optional(inputs.iter().any(|(_, is_required, ..)| *is_required))) };
        let returned = self.results(results);

        let described = |description: Option<&str>| description.map(|text| text.split_whitespace().join(" ")).filter(|text| !text.is_empty());
        let stated = inputs.iter().filter_map(|(input, .., description)| Some(format!("@param input.{input} - {}", described(*description)?)));
        let thrown = failures.iter().map(|Answer { status, description, .. }| {
            let description = described(description.as_deref()).map_or_default(|text| format!(", {text}"));
            format!("@throws {{{}}} {status}{description}", self.failure)
        });
        let lines = description.iter().flat_map(|description| description.lines().map(|line| line.trim_end().to_owned()));
        let lines = lines.chain(stated).chain(thrown).chain(is_deprecated.then(|| "@deprecated".to_owned()));
        let signature = format!("{}    readonly {}: ({input}options?: CallOptions) => {returned};\n", comment("    ", lines), literal_key(&name));

        let row = format!("{}: {},", literal_key(&name), operation.table(arguments.iter().map(String::as_str)));
        let statuses = failures.iter().map(|answer| answer.status).collect_vec();
        let failures = failures.iter().filter_map(|answer| Some((self.status(answer.status, &statuses)?, self.answer(answer)))).collect();
        Method { name, signature, row, failures }
    }

    // --- [REQUESTS]

    fn sent(&self, reference: &Reference) -> String { SPELLING.annotation(self.client.sent(reference)) }

    fn body(&mut self, operation: &str, content: &RequestContent) -> String {
        let (bytes, fields) = match content {
            RequestContent::Json(reference) => return self.sent(reference),
            RequestContent::Text => return "string".to_owned(),
            RequestContent::Bytes => return BYTES.to_owned(),
            RequestContent::Form(fields) => ("string", fields),
            RequestContent::Multipart(fields) => (BYTES, fields),
        };
        let members = fields.iter().map(|Field { name, description, is_required, is_repeated, content, .. }| {
            let annotation = match content {
                FieldContent::Text(reference) | FieldContent::Json(reference) => self.sent(reference),
                FieldContent::Bytes => bytes.to_owned(),
            };
            let annotation = if *is_repeated { format!("ReadonlyArray<{annotation}>") } else { annotation };
            format!("{}    readonly {}{}: {annotation};\n", documentation("    ", description.as_deref()), literal_key(name), optional(*is_required))
        });
        let members = members.collect::<String>();
        let name = unique_name(&mut self.taken, &format!("{}Body", AsUpperCamelCase(operation)));
        self.forms.push(format!("export interface {name} {{\n{members}}}"));
        name
    }

    // --- [ANSWERS]

    fn received(&self, reference: &Reference) -> String { SPELLING.annotation(self.client.received(reference)) }

    fn answer(&self, answer: &Answer) -> String { answer.payload.as_ref().map_or_else(|| "undefined".to_owned(), |payload| self.content(&payload.content)) }

    fn content(&self, content: &Content) -> String {
        match content {
            Content::Json(reference) => self.received(reference),
            Content::Text => "string".to_owned(),
            Content::Bytes => "Uint8Array<ArrayBuffer>".to_owned(),
        }
    }

    fn results(&mut self, results: &Results) -> String {
        match results {
            Results::Whole(answers) if answers.len().get() == 1 => format!("Promise<{}>", answers.first().payload.as_ref().map_or_else(|| "void".to_owned(), |payload| self.content(&payload.content))),
            Results::Whole(answers) => {
                let (name, statuses) = (self.shared("Answer"), answers.iter().map(|answer| answer.status).collect_vec());
                let mut cases = answers.iter().filter_map(|answer| Some(format!("{name}<{}, {}>", self.status(answer.status, &statuses)?, self.answer(answer))));
                format!("Promise<{}>", cases.join(" | "))
            }
            Results::Stream { payload: Payload { content: StreamContent::Lines(reference), .. }, .. } => format!("AsyncIterable<{}>", self.received(reference)),
            Results::Stream { payload: Payload { content: StreamContent::Events(Events { named, others }), .. }, .. } => {
                let listed = named.iter().map(|(name, data)| (text(name), data)).chain(others.iter().filter(|_| named.is_empty()).map(|data| ("string".to_owned(), data)));
                let listed = listed.map(|(name, data)| format!("{}<{name}, {}>", self.shared("ServerSentEvent"), self.content(data))).collect_vec();
                let other = (!named.is_empty()).then(|| format!("{}{}", self.shared("UnrecognizedEvent"), others.as_ref().map_or_default(|data| format!("<{}>", self.content(data)))));
                format!("AsyncIterable<{}>", listed.into_iter().chain(other).join(" | "))
            }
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

pub(super) fn modules(access: &Access<'_>, file: &Path) -> Result<Vec<Module>, NEVec<RenderError>> {
    let clients = access.clients.iter().map(|client| {
        let (title, source) = match client.calls {
            Calls::OpenApi(description) => ("Client", http(access, client, description)),
            Calls::Grpc(protos) => ("Clients", grpc(access, client, protos)?),
        };
        Ok(Module { file: folder(client, file).with_extension("ts"), title: format!("{title} for `{}`", client.process), source })
    });
    iter::once(Ok(Module { file: file.to_owned(), title: "Calls".to_owned(), source: runtime(access) })).chain(clients).collect()
}

pub(super) fn stubs(access: &Access<'_>, file: &Path) -> impl Iterator<Item = (PathBuf, String)> {
    access.clients.iter().flat_map(move |client| {
        let folder = folder(client, file);
        client.stubs.iter().map(move |(path, text)| (folder.join(path), format!("// {}\n{text}", access.heading(&format!("Stubs for `{}`", client.process)))))
    })
}

fn folder(client: &Client<'_>, file: &Path) -> PathBuf { file.with_extension("").join(AsKebabCase(client.key.as_ref()).to_string()) }

fn extension(access: &Access<'_>) -> &'static str { if access.features.contains(SOURCE_IMPORTS) { "ts" } else { "js" } }

fn reading(access: &Access<'_>, client: &Client<'_>) -> (String, String) {
    let types = match access.library {
        Library::Embedded => "../resources.js",
        Library::Referenced => CONNECTIONS,
    };
    let reader = format!("get{}", AsUpperCamelCase(client.key.as_ref()));
    let imports = format!("import {{ {reader} }} from \"../resources.{}\";\nimport type {{ Process }} from \"{types}\";", extension(access));
    (reader, imports)
}

// --- [RUNTIME]

fn runtime(access: &Access<'_>) -> String {
    let is_called = |is_described: fn(&Calls) -> bool| access.clients.iter().any(|client| is_described(client.calls));
    let (http, grpc) = (is_called(|calls| matches!(calls, Calls::OpenApi(_))), is_called(|calls| matches!(calls, Calls::Grpc(_))));
    let (types, process) = match access.library {
        Library::Embedded => (TYPES.to_owned(), "./resources.js"),
        Library::Referenced => (format!("import type {{ CallOptions, Failure }} from \"{CONNECTIONS}\";"), CONNECTIONS),
    };
    let shared = format!("import {{ readFileSync }} from \"node:fs\";\nimport type {{ Process }} from \"{process}\";");
    join(iter::chain([shared], http.then_some(types)).chain(http.then(|| include_str!("clients.ts").to_owned())).chain(grpc.then(|| include_str!("grpc.ts").to_owned())))
}

// --- [HTTP]

fn http(access: &Access<'_>, client: &Client<'_>, description: &Description) -> String {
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

    let shared = if access.library == Library::Embedded { "../clients.js" } else { CONNECTIONS };
    let ((reader, reading), extension) = (reading(access, client), extension(access));
    let guard = failures.is_some().then(|| {
        let documentation = format!("Whether an error is a failure that `{}` documents.", client.process);
        exported(Some(&documentation), &format!("is{failure}"), &format!("(error: unknown) => error is {failure}"), "isDocumented(calls)")
    });
    let create = exported(
        Some(&format!("Client of `{}`, at the address the app reads or at another one, such as what a test leased.", client.process)),
        &format!("{}Client", AsLowerCamelCase(client.key.as_ref())),
        &format!("(connection?: {ADDRESS}, options?: CallOptions) => {interface}"),
        &format!("(connection = {reader}(), options) => createOperations(connection, calls, options)"),
    );
    let table = format!("const calls: Calls<{interface}> = {};", object(calls.into_iter().map(|call| call.row), ""));
    let Methods { client: lowered, shared: used, forms, .. } = methods;
    let values = guard.iter().map(|_| "isDocumented").chain(["createOperations"]).join(", ");
    let imports =
        format!("import {{ {values} }} from \"../clients.{extension}\";\nimport type {{ Calls }} from \"../clients.js\";\nimport type {{ {} }} from \"{shared}\";\n{reading}", used.iter().join(", "));
    join([imports, SPELLING.declarations(&lowered.types)].into_iter().chain(forms).chain([operations]).chain(failures).chain([table, create]).chain(guard))
}

// --- [GRPC]

fn grpc(access: &Access<'_>, client: &Client<'_>, protos: &Protos) -> Result<String, NEVec<RenderError>> {
    const RESERVED: [&str; 6] = ["Client", "GrpcTransportOptions", "Omit", "Pick", "Process", "createStub"];
    let missing = [PROTOBUF, CONNECT, CONNECT_NODE].into_iter().filter(|&package| !access.features.contains(package));
    let missing = missing.map(|package| RenderError::MissingDependency { process: client.process.clone(), dependency: format!("`{package}`") });
    NEVec::try_from_vec(missing.collect()).map_or(Ok(()), Err)?;

    let ((read, reading), extension) = (reading(access, client), extension(access));
    let services = protos.services().collect_vec();
    let descriptions = services.iter().map(|service| match services.iter().filter(|other| other.name == service.name).count() {
        1 => service.name.clone(),
        _ => AsUpperCamelCase(format!("{}_{}", service.package.replace('.', "_"), service.name)).to_string(),
    });
    let descriptions = unique_names(RESERVED.into_iter().chain([read.as_str()]), descriptions);
    let clients = unique_names([read.as_str()], descriptions.iter().map(|name| format!("{}Client", AsLowerCamelCase(name))));
    let stubs = iter::zip(&services, &descriptions).map(|(service, name)| {
        let imported = if *name == service.name { name.clone() } else { format!("{} as {name}", service.name) };
        format!("import {{ {imported} }} from \"./{}/{}_pb.{extension}\";", AsKebabCase(client.key.as_ref()), service.file.strip_suffix(".proto").unwrap_or(&service.file))
    });
    let imports = format!(
        "import type {{ Client }} from \"{CONNECT}\";\nimport type {{ GrpcTransportOptions }} from \"{CONNECT_NODE}\";\nimport {{ createStub }} from \"../clients.{extension}\";\n{}\n{reading}",
        stubs.format("\n")
    );
    let bindings = iter::zip(&services, &descriptions).zip(clients).map(|((service, name), binding)| {
        let address = iter::chain(Some(&service.package).filter(|package| !package.is_empty()), [&service.name]).join(".");
        exported(
            Some(&format!("Client of `{address}`, at the address the app reads or at another one, such as what a test leased.")),
            &binding,
            &format!("(connection?: {ADDRESS}, options?: {TRANSPORT}) => Client<typeof {name}>"),
            &format!("(connection = {read}(), options) => createStub({name}, connection, options)"),
        )
    });
    Ok(join(iter::chain([imports], bindings)))
}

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
