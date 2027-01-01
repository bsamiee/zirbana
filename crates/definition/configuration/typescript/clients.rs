use core::iter;
use std::path::{Path, PathBuf};

use heck::{AsKebabCase, AsLowerCamelCase, AsUpperCamelCase};
use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::errors::grouped;
use zirbana_bindings::types;
use zirbana_bindings::typescript::{documentation, literal_key, text};
use zirbana_bindings::unique_names;

use super::{CONNECTIONS, SPELLING, exported, extension, join, object, titled};
use crate::access::{Access, Client, Library};
use crate::descriptions::Calls;
use crate::errors::RenderError;
use crate::openapi::{self, Argument, Case, Content, Description, Items, Key, Operation, Results, Status};
use crate::protobuf::Protos;
use crate::reader::Files;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const TYPES: &str = include_str!("calls.d.ts");

// --- [TYPES] ---------------------------------------------------------------------------

struct Method {
    name: String,
    signature: String,
    row: String,
    failures: Vec<(String, String)>,
}

struct Methods {
    client: openapi::Client,
    failure: String,
}

impl Methods {
    fn method(&mut self, name: String, operation: &Operation) -> Method {
        const ARGUMENTS: openapi::Spelling = openapi::Spelling { name: camel, body: "Blob | Uint8Array", field: "string", file: "Blob | Uint8Array", .. };
        let Operation { description, is_deprecated, results, failures, .. } = operation;
        let arguments = self.client.arguments(operation, &ARGUMENTS);
        let members = arguments.iter().map(|Argument { field: types::Field { key, is_required, annotation, .. }, .. }| {
            let (mark, absent) = if *is_required { ("", "") } else { ("?", " | undefined") };
            format!("readonly {}{mark}: {}{absent}", literal_key(key), SPELLING.annotation(annotation))
        });
        let members = members.format("; ");
        let input = match arguments.iter().map(|argument| argument.field.is_required).max() {
            None => String::new(),
            Some(true) => format!("input: {{ {members} }}, "),
            Some(false) => format!("input?: {{ {members} }}, "),
        };

        let stated = arguments.iter().filter_map(|Argument { field, .. }| Some(format!("@param input.{} - {}", field.key, field.description.as_deref()?)));
        let thrown = failures.iter().map(|Case { key, description, .. }| format!("@throws {{{}}} {key}, {description}", self.failure));
        let lines = iter::once(description.clone()).chain(stated).chain(thrown).chain(is_deprecated.then(|| "@deprecated".to_owned())).join("\n");
        let signature = format!("{}    readonly {}: ({input}options?: zirbana.CallOptions) => {};\n", documentation("    ", Some(&lines)), literal_key(&name), self.results(results));

        let row = format!("{}: {},", literal_key(&name), operation.table(&arguments));
        let failures = iter::zip(statuses(failures), failures).filter_map(|(status, case)| Some((status?, self.received(case, "undefined")))).collect();
        Method { name, signature, row, failures }
    }

    fn received(&self, case: &Case, absent: &str) -> String { case.content.as_ref().map_or_else(|| absent.to_owned(), |content| self.annotation(content)) }
    fn annotation(&self, content: &Content) -> String { SPELLING.annotation(&self.client.value(content, "Uint8Array<ArrayBuffer>")) }

    fn results(&self, results: &Results) -> String {
        match results {
            Results::One(case) => format!("Promise<{}>", self.received(case, "void")),
            Results::Several(cases) => {
                let cases = iter::zip(statuses(cases), cases).filter_map(|(status, case)| Some(format!("zirbana.Answer<{}, {}>", status?, self.received(case, "undefined"))));
                format!("Promise<{}>", cases.format(" | "))
            }
            Results::Stream { items: Items::Lines(schema), .. } => format!("AsyncIterable<{}>", SPELLING.annotation(self.client.annotation(schema))),
            Results::Stream { items: Items::Events(content), .. } => format!("AsyncIterable<zirbana.ServerSentEvent<string, {}>>", self.annotation(content)),
            Results::Stream { items: Items::Cases(cases), .. } => {
                let events = cases.iter().map(|case| match &case.key {
                    Key::Event(name) => format!("zirbana.ServerSentEvent<{}, {}>", text(name), self.received(case, "undefined")),
                    Key::Status(_) | Key::OtherEvent | Key::UnrecognizedEvent => format!("zirbana.UnrecognizedEvent<{}>", self.received(case, "undefined")),
                });
                format!("AsyncIterable<{}>", events.format(" | "))
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

pub(super) fn render(file: &Path, access: &Access<'_>, clients: &[Client<'_>]) -> Files {
    let modules = clients.iter().map(|client| {
        let (title, source) = match client.calls {
            Calls::OpenApi(description) => ("Client", http(access, client, description)),
            Calls::Grpc(protos) => ("Clients", grpc(access, client, protos)?),
        };
        Ok((folder(client, file).with_extension("ts"), titled(access, &format!("{title} for `{}`", client.process), &source)))
    });
    let stubs = clients
        .iter()
        .flat_map(|client| client.stubs.iter().map(|(path, text)| Ok((folder(client, file).join(path), format!("// {}\n{text}", access.heading(&format!("Stubs for `{}`", client.process)))))));
    iter::once(Ok((file.to_owned(), titled(access, "Calls", &runtime(access, clients))))).chain(modules).chain(stubs).collect()
}

fn folder(client: &Client<'_>, file: &Path) -> PathBuf { file.with_extension("").join(AsKebabCase(client.key.as_ref()).to_string()) }

fn runtime(access: &Access<'_>, clients: &[Client<'_>]) -> String {
    let (http, grpc) = (clients.iter().any(|client| matches!(client.calls, Calls::OpenApi(_))), clients.iter().any(|client| matches!(client.calls, Calls::Grpc(_))));
    let (process, types) = match access.library {
        Library::Embedded => ("./resources.js", TYPES.to_owned()),
        Library::Referenced => (CONNECTIONS, format!("import type {{ CallOptions, Failure }} from \"{CONNECTIONS}\";\nexport type * from \"{CONNECTIONS}\";")),
    };
    let address = format!("import {{ readFileSync }} from \"node:fs\";\nimport type {{ Process }} from \"{process}\";\n\n{}", include_str!("address.ts"));
    let http = http.then(|| [types, include_str!("clients.ts").to_owned()]);
    join(iter::once(address).chain(http.into_iter().flatten()).chain(grpc.then(|| include_str!("grpc.ts").to_owned())))
}

fn imports(access: &Access<'_>, client: &Client<'_>, values: &str) -> (String, String) {
    let (reader, extension) = (format!("get{}", AsUpperCamelCase(client.key.as_ref())), extension(access.features));
    let imports = format!("import {{ {values} }} from \"../clients.{extension}\";\nimport type * as zirbana from \"../clients.js\";\nimport {{ {reader} }} from \"../resources.{extension}\";");
    (reader, imports)
}

// --- [HTTP]

fn http(access: &Access<'_>, client: &Client<'_>, description: &Description) -> String {
    const GLOBALS: [&str; 7] = ["ArrayBuffer", "AsyncIterable", "Blob", "Promise", "ReadonlyArray", "Record", "Uint8Array"];
    let name = AsUpperCamelCase(client.key.as_ref()).to_string();
    let (interface, failure) = (format!("{name}Client"), format!("{name}Failure"));
    let mut methods = Methods { client: openapi::Client::new(description, iter::chain(GLOBALS, [interface.as_str(), failure.as_str()])), failure: failure.clone() };
    let names = unique_names(None, description.operations.iter().map(|operation| camel(&operation.name)));
    let calls = iter::zip(names, &description.operations).map(|(name, operation)| methods.method(name, operation)).collect_vec();

    let documented = grouped::<_, _, Vec<_>>(calls.iter().flat_map(|call| call.failures.iter().map(|failure| (failure, [text(&call.name)]))));
    let cases = documented.into_iter().map(|((status, body), names)| format!("\n    | zirbana.Failure<{}, {status}, {body}>", names.iter().format(" | "))).join("");
    let failures = (!cases.is_empty()).then(|| {
        let title = format!("Whether an error is a failure that `{}` documents.", client.process);
        let guard = exported(Some(&title), &format!("is{failure}"), &format!("(error: unknown) => error is {failure}"), "isDocumented(calls)");
        [format!("/** Failures that `{}` documents, told apart by operation and status. */\nexport type {failure} ={cases};", client.process), guard]
    });
    let heading = documentation("", Some(&description.heading(client.process)));
    let operations = format!("{heading}export interface {interface} {{\n{}}}", calls.iter().map(|call| &call.signature).join(""));

    let (reader, imports) = imports(access, client, if failures.is_some() { "createOperations, isDocumented" } else { "createOperations" });
    let create = exported(
        Some(&format!("Client of `{}`, at the address the app reads or at another one, such as what a test leased.", client.process)),
        &format!("{}Client", AsLowerCamelCase(client.key.as_ref())),
        &format!("(connection?: zirbana.Address, options?: zirbana.CallOptions) => {interface}"),
        &format!("(connection = {reader}(), options) => createOperations(connection, calls, options)"),
    );
    let table = format!("const calls: zirbana.Calls<{interface}> = {};", object(calls.into_iter().map(|call| call.row), ""));
    join([imports, SPELLING.declarations(&methods.client.types), operations, table, create].into_iter().chain(failures.into_iter().flatten()))
}

fn statuses(cases: &[Case]) -> Vec<Option<String>> {
    let stated = cases.iter().filter_map(|case| if let Key::Status(status) = case.key { Some(status) } else { None }).collect_vec();
    let status = |status: &Status| {
        let classes = match status {
            Status::Code(code) => return Some(code.as_str().to_owned()),
            Status::Class(class) => vec![*class],
            Status::Default => (3..=5).filter(|class| !stated.contains(&Status::Class(*class))).collect(),
        };
        let exact = stated.iter().filter_map(|other| if let Status::Code(code) = other { Some(code) } else { None });
        let exact = exact.filter(|code| classes.contains(&(code.as_u16() / 100))).map(StatusCode::as_str).join(" | ");
        let classes = Some(classes.iter().join(" | ")).filter(|classes| !classes.is_empty())?;
        Some(format!("zirbana.StatusCode<{}>", iter::chain([classes], Some(exact).filter(|exact| !exact.is_empty())).join(", ")))
    };
    stated.iter().map(status).collect()
}

fn camel(name: &str) -> String { AsLowerCamelCase(name).to_string() }

// --- [GRPC]

fn grpc(access: &Access<'_>, client: &Client<'_>, protos: &Protos) -> Result<String, NEVec<RenderError>> {
    const CONNECT: [&str; 3] = ["@bufbuild/protobuf", "@connectrpc/connect", "@connectrpc/connect-node"];
    let missing = CONNECT.into_iter().filter(|&package| !access.features.contains(package));
    let missing = missing.map(|package| RenderError::MissingDependency { process: client.process.clone(), dependency: format!("`{package}`") });
    NEVec::try_from_vec(missing.collect()).map_or(Ok(()), Err)?;

    let (read, imports) = imports(access, client, "createStub");
    let services = protos.services();
    let descriptions = unique_names(["createStub", "zirbana", read.as_str()], services.iter().map(|service| service.title.clone()));
    let clients = unique_names([read.as_str()], descriptions.iter().map(|name| format!("{}Client", AsLowerCamelCase(name))));
    let stubs = iter::zip(&services, &descriptions).map(|(service, name)| {
        let imported = if *name == service.name { name.clone() } else { format!("{} as {name}", service.name) };
        let file = service.file.strip_suffix(".proto").unwrap_or(&service.file);
        format!("import {{ {imported} }} from \"./{}/{file}_pb.{}\";", AsKebabCase(client.key.as_ref()), extension(access.features))
    });
    let bindings = iter::zip(&services, &descriptions).zip(clients).map(|((service, name), binding)| {
        exported(
            Some(&format!("Client of `{}`, at the address the app reads or at another one, such as what a test leased.", service.address)),
            &binding,
            &format!("(connection?: zirbana.Address, options?: zirbana.TransportOptions) => zirbana.Client<typeof {name}>"),
            &format!("(connection = {read}(), options) => createStub({name}, connection, options)"),
        )
    });
    Ok(join(iter::once(format!("{imports}\n{}", stubs.format("\n"))).chain(bindings)))
}
