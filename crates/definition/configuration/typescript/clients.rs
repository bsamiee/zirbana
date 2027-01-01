use core::iter;
use std::path::Path;

use heck::{AsKebabCase, AsLowerCamelCase, AsUpperCamelCase};
use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::errors::grouped;
use zirbana_bindings::typescript::{documentation, literal_key, text};
use zirbana_bindings::unique_names;

use super::{CONNECTIONS, SPELLING, exported, extension, join, object, titled};
use crate::access::{Access, Client, Library};
use crate::descriptions::Calls;
use crate::errors::RenderError;
use crate::openapi::{self, Case, Description, Key, Location, Operation, Status};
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
    fn method(&self, name: String, operation: &Operation) -> Method {
        const ARGUMENTS: openapi::Spelling = openapi::Spelling { name: camel, bytes: |location| if location == Location::Form { "string" } else { "Blob | Uint8Array" }, .. };
        let Operation { description, is_deprecated, parameters, failures, .. } = operation;
        let arguments = self.client.arguments(operation, &ARGUMENTS);
        let members = arguments.iter().map(|(argument, annotation, parameter)| {
            let (mark, absent) = if parameter.is_required { ("", "") } else { ("?", " | undefined") };
            format!("readonly {}{mark}: {}{absent}", literal_key(argument), SPELLING.annotation(annotation))
        });
        let members = members.format("; ");
        let input = match parameters.iter().map(|parameter| parameter.is_required).max() {
            None => String::new(),
            Some(true) => format!("input: {{ {members} }}, "),
            Some(false) => format!("input?: {{ {members} }}, "),
        };

        let stated = arguments.iter().filter_map(|(argument, _, parameter)| Some(format!("@param input.{argument} - {}", parameter.description.as_deref()?)));
        let thrown = failures.iter().filter_map(|Case { key, description, .. }| Some(format!("@throws {{{}}} {}, {description}", self.failure, key.label()?)));
        let lines = iter::once(description.clone()).chain(stated).chain(thrown).chain(is_deprecated.then(|| "@deprecated".to_owned())).join("\n");
        let signature = format!("{}    readonly {}: ({input}options?: zirbana.CallOptions) => {};\n", documentation("    ", Some(&lines)), literal_key(&name), self.results(operation));

        let row = format!("{}: {},", literal_key(&name), operation.table(&arguments));
        let failures = failures.iter().filter_map(|case| if let Key::Status(status) = case.key { Some((codes(status, failures)?, self.received(case, "undefined"))) } else { None }).collect();
        Method { name, signature, row, failures }
    }

    fn received(&self, Case { content, .. }: &Case, absent: &str) -> String {
        content.as_ref().map_or_else(|| absent.to_owned(), |content| SPELLING.annotation(&self.client.answer(content, "Uint8Array<ArrayBuffer>")))
    }

    fn results(&self, Operation { stream, results, .. }: &Operation) -> String {
        let is_alone = results.len() == 1;
        let answers = results.iter().filter_map(|case| {
            let content = self.received(case, if is_alone { "void" } else { "undefined" });
            Some(match &case.key {
                Key::Status(status) if !is_alone => format!("zirbana.Answer<{}, {content}>", codes(*status, results)?),
                Key::Status(_) | Key::Line => content,
                Key::Event(name) => format!("zirbana.ServerSentEvent<{}, {content}>", text(name)),
                Key::OtherEvent if is_alone => format!("zirbana.ServerSentEvent<string, {content}>"),
                Key::OtherEvent | Key::UnrecognizedEvent => format!("zirbana.UnrecognizedEvent<{content}>"),
            })
        });
        format!("{}<{}>", if stream.is_some() { "AsyncIterable" } else { "Promise" }, answers.format(" | "))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

pub(super) fn render(access: &Access<'_>, clients: &[Client<'_>]) -> Files {
    let modules = clients.iter().map(|client| {
        let (title, source) = match client.calls {
            Calls::OpenApi(description) => ("Client", http(access, client, description)),
            Calls::Grpc(protos) => ("Clients", grpc(access, client, protos)?),
        };
        Ok(access.beside(format!("clients/{}.ts", AsKebabCase(client.key.as_ref())), titled(access, &format!("{title} for `{}`", client.process), &source)))
    });
    let stubs = clients.iter().flat_map(|client| {
        let (folder, heading) = (format!("clients/{}", AsKebabCase(client.key.as_ref())), access.heading(&format!("Stubs for `{}`", client.process)));
        client.stubs.iter().map(move |(path, text)| Ok(access.beside(Path::new(&folder).join(path), format!("// {heading}\n{text}"))))
    });
    iter::once(Ok(access.beside("clients.ts", titled(access, "Calls", &runtime(access, clients))))).chain(modules).chain(stubs).collect()
}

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
    let (reader, extension) = (format!("get{}", AsUpperCamelCase(client.key.as_ref())), extension(&access.reader.features));
    let imports = format!("import {{ {values} }} from \"../clients.{extension}\";\nimport type * as zirbana from \"../clients.js\";\nimport {{ {reader} }} from \"../resources.{extension}\";");
    (reader, imports)
}

// --- [HTTP]

fn http(access: &Access<'_>, client: &Client<'_>, description: &Description) -> String {
    const GLOBALS: [&str; 7] = ["ArrayBuffer", "AsyncIterable", "Blob", "Promise", "ReadonlyArray", "Record", "Uint8Array"];
    let name = AsUpperCamelCase(client.key.as_ref()).to_string();
    let (interface, failure) = (format!("{name}Client"), format!("{name}Failure"));
    let methods = Methods { client: openapi::Client::new(description, iter::chain(GLOBALS, [interface.as_str(), failure.as_str()])), failure: failure.clone() };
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

fn codes(status: Status, cases: &[Case]) -> Option<String> {
    let classes = match status {
        Status::Code(code) => return Some(code.as_str().to_owned()),
        Status::Class(class) => vec![class],
        Status::Default => (3..=5).filter(|&class| cases.iter().all(|case| case.key != Key::Status(Status::Class(class)))).collect(),
    };
    let exact = cases.iter().filter_map(|case| if let Key::Status(Status::Code(code)) = &case.key { Some(code) } else { None });
    let exact = exact.filter(|code| classes.contains(&(code.as_u16() / 100))).map(StatusCode::as_str).join(" | ");
    let classes = Some(classes.iter().join(" | ")).filter(|classes| !classes.is_empty())?;
    Some(format!("zirbana.StatusCode<{}>", iter::chain([classes], Some(exact).filter(|exact| !exact.is_empty())).join(", ")))
}

fn camel(name: &str) -> String { AsLowerCamelCase(name).to_string() }

// --- [GRPC]

fn grpc(access: &Access<'_>, client: &Client<'_>, protos: &Protos) -> Result<String, NEVec<RenderError>> {
    const CONNECT: [&str; 3] = ["@bufbuild/protobuf", "@connectrpc/connect", "@connectrpc/connect-node"];
    let missing = CONNECT.into_iter().filter(|&package| !access.reader.features.contains(package));
    let missing = missing.map(|package| RenderError::MissingDependency { process: client.process.clone(), dependency: format!("`{package}`") });
    NEVec::try_from_vec(missing.collect()).map_or(Ok(()), Err)?;

    let (read, imports) = imports(access, client, "createStub");
    let services = protos.services();
    let descriptions = unique_names(["createStub", "zirbana", read.as_str()], services.iter().map(|service| service.title.clone()));
    let clients = unique_names([read.as_str()], descriptions.iter().map(|name| format!("{}Client", AsLowerCamelCase(name))));
    let stubs = iter::zip(&services, &descriptions).map(|(service, name)| {
        let imported = if *name == service.name { name.clone() } else { format!("{} as {name}", service.name) };
        format!("import {{ {imported} }} from \"./{}/{}_pb.{}\";", AsKebabCase(client.key.as_ref()), service.file, extension(&access.reader.features))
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
