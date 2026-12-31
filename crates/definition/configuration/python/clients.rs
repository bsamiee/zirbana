use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use genco::lang::python;
use genco::quote;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_json::Value;
use zirbana::names::python_identifier;
use zirbana::reference::ProcessReference;
use zirbana::resource::message::Scalar;
use zirbana_bindings::python::{Member, blocks, documentation, typed_dict, union};
use zirbana_bindings::types::{Shape, Type};
use zirbana_bindings::{pascal, unique_name};

use super::{SPELLING, docstring, document, module, raw_text};
use crate::access::{Access, Client, Library};
use crate::descriptions::Calls;
use crate::errors::RenderError;
use crate::openapi::{self, Answer, Body, Content, Description, Encoding, Events, Field, FieldContent, Operation, Parameter, Payload, RequestContent, Results, StreamContent};
use crate::protobuf::Protos;
use crate::writer::Files;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LIBRARY: &str = "Written by `cargo xtask generate` from `crates/definition/configuration/python/clients.py`. Change that file in place of this one.";
pub(super) const TYPES: &str = include_str!("clients.py");

const HTTP: Runtime = Runtime { distribution: "httpx2", module: "_http", source: include_str!("clients/_http.py") };
const GRPC: Runtime = Runtime { distribution: "connectrpc", module: "_grpc", source: include_str!("clients/_grpc.py") };

// --- [TYPES] ---------------------------------------------------------------------------

struct Runtime {
    distribution: &'static str,
    module: &'static str,
    source: &'static str,
}

impl Runtime {
    const fn new(calls: &Calls) -> &'static Self {
        match calls {
            Calls::OpenApi(_) => &HTTP,
            Calls::Grpc(_) => &GRPC,
        }
    }
}

#[derive(Clone, Copy)]
enum Caller {
    Blocking,
    Awaited,
}

// --- [METHODS]

struct Method<'description> {
    operation: &'description Operation,
    constant: String,
    form: Option<String>,
    results: Vec<String>,
    events: BTreeMap<&'description str, String>,
    failures: Vec<String>,
}

impl<'description> Method<'description> {
    fn new(operation: &'description Operation, taken: &mut BTreeSet<String>) -> Self {
        let place = pascal(&operation.name);
        let mut class = |part: &str| unique_name(taken, &format!("{place}{part}"));
        let form = match operation.body.as_ref().map(|body| &body.payload.content) {
            Some(RequestContent::Form(_) | RequestContent::Multipart(_)) => Some(class("Form")),
            Some(RequestContent::Json(_) | RequestContent::Text | RequestContent::Bytes) | None => None,
        };
        let results = match &operation.results {
            Results::Whole(answers) if answers.len().get() > 1 => answers.into_iter().map(|answer| class(&answer.status.name())).collect(),
            Results::Whole(_) | Results::Stream { .. } => Vec::new(),
        };
        let events = events(&operation.results).into_iter().flat_map(|events| events.named.keys()).map(|name| (name.as_str(), class(&format!("{}Event", pascal(name))))).collect();
        let failures = operation.failures.iter().map(|answer| class(&format!("{}Error", answer.status.name().trim_end_matches("Error")))).collect();
        Self { operation, constant: format!("_{}", operation.name.to_uppercase()), form, results, events, failures }
    }

    fn documentation(&self) -> String {
        let Operation { description, method, path, parameters, body, failures, .. } = self.operation;
        let summary = description.as_deref().map(str::trim).filter(|text| !text.is_empty()).map_or_else(|| format!("Call `{method} {path}`."), str::to_owned);
        let described = parameters.iter().map(|parameter| (argument(&parameter.argument), &parameter.description)).chain(body.iter().map(|body| ("body".to_owned(), &body.description)));
        let described = described.filter_map(|(name, description)| Some((name, line(description.as_deref()?)))).filter(|(_, text)| !text.is_empty()).collect_vec();
        let raised = iter::zip(&self.failures, failures).map(|(class, answer)| (class.clone(), self.answer(answer))).collect_vec();
        let section = |title: &str, entries: Vec<(String, String)>| {
            let entries = entries.into_iter().map(|(name, text)| format!("    {name}: {text}")).collect_vec();
            (!entries.is_empty()).then(|| format!("{title}:\n{}", entries.join("\n")))
        };
        let text = iter::chain([summary], section("Args", described)).chain(section("Raises", raised)).join("\n\n");
        let indented = text.lines().map(|line| if line.trim().is_empty() { String::new() } else { format!("        {}", line.trim_end()) }).join("\n");
        let end = if text.contains('\n') { "\n        " } else { "" };
        documentation(&format!("{}{end}", indented.trim_start()))
    }

    fn answer(&self, answer: &Answer) -> String {
        answer.description.as_deref().map(line).filter(|text| !text.is_empty()).unwrap_or_else(|| format!("Answer {} of `{}`.", answer.status, self.operation.name))
    }
}

// --- [MODULES]

struct Module<'client> {
    http: python::Import,
    library: python::Import,
    client: &'client openapi::Client<'client>,
}

impl Module<'_> {
    // --- [CLASSES]

    fn classes(&self, method: &Method<'_>) -> Vec<python::Tokens> {
        let Operation { name, body, results, failures, .. } = method.operation;
        let form = method.form.as_ref().zip(body.as_ref()).map(|(class, body)| self.form(class, body));
        let answers = match results {
            Results::Whole(answers) => iter::zip(&method.results, answers).map(|(class, answer)| self.class(class, "Answer", &self.whole(answer), &method.answer(answer))).collect_vec(),
            Results::Stream { .. } => Vec::new(),
        };
        let events = iter::zip(&method.events, events(results).into_iter().flat_map(|events| events.named.values()));
        let events = events.map(|((event, class), data)| self.class(class, "Event", &self.content(Some(data)), &format!("Event `{event}` of `{name}`.")));
        let failures = iter::zip(&method.failures, failures).map(|(class, answer)| self.class(class, "AnswerError", &self.whole(answer), &method.answer(answer)));
        form.into_iter().chain(answers).chain(events).chain(failures).collect()
    }

    fn class(&self, name: &str, base: &str, held: &python::Tokens, description: &str) -> python::Tokens {
        let library = &self.library;
        quote! {
            class $name($library.$base[$held]):
                $(documentation(description))
        }
    }

    fn form(&self, name: &str, Body { description, payload, .. }: &Body) -> python::Tokens {
        let (fields, file): (&[Field], python::Tokens) = match &payload.content {
            RequestContent::Form(fields) => (fields, quote!(bytes)),
            RequestContent::Multipart(fields) => (fields, quote!($(&self.library).File)),
            RequestContent::Json(_) | RequestContent::Text | RequestContent::Bytes => (&[], quote!()),
        };
        let members = fields.iter().map(|Field { name, description, is_required, is_repeated, content, .. }| {
            let annotation = match content {
                FieldContent::Text(schema) | FieldContent::Json(schema) => SPELLING.annotation(self.client.sent(schema)),
                FieldContent::Bytes => file.clone(),
            };
            let annotation = if *is_repeated { quote!($(sequence())[$annotation]) } else { annotation };
            Member { key: name, description: description.as_deref(), is_required: *is_required, is_deprecated: false, annotation }
        });
        typed_dict(name, "", description.as_deref().map(line).filter(|text| !text.is_empty()).map(|text| documentation(&text)), &members.collect_vec(), &quote!())
    }

    // --- [CALLS]

    fn call(&self, method: &Method<'_>) -> python::Tokens {
        let Operation { parameters, results, failures, .. } = method.operation;
        let statuses = |answers: slice::Iter<'_, Answer>| answers.map(|answer| answer.status.to_string()).collect_vec();
        let whole = if let Results::Whole(answers) = results { statuses(answers.iter()) } else { Vec::new() };
        let classes = [
            ("results", iter::zip(whole, &method.results).collect_vec()),
            ("failures", iter::zip(statuses(failures.iter()), &method.failures).collect_vec()),
            ("events", method.events.iter().map(|(name, class)| ((*name).to_owned(), class)).collect_vec()),
        ];
        let classes = classes.into_iter().filter(|(_, classes)| !classes.is_empty());
        let classes = classes.map(|(keyword, classes)| format!(", {keyword}={{{}}}", classes.iter().map(|(key, class)| format!("{}: {class}", literal(key))).join(", "))).join("");
        let names = parameters.iter().map(|parameter| argument(&parameter.argument)).collect_vec();
        let table = method.operation.table(names.iter().map(String::as_str));
        quote!($(&method.constant) = $(&self.http).Operation[$(self.result(method))]($(raw_text(&table.to_string()))$classes))
    }

    // --- [METHODS]

    fn method(&self, method: &Method<'_>, caller: Caller) -> python::Tokens {
        let Operation { name, is_deprecated, method: verb, path, parameters, body, results, .. } = method.operation;
        let (result, generator) = (self.result(method), |name: &str| python::import("collections.abc", name));
        let (definition, call, returned): (_, _, python::Tokens) = match (caller, results) {
            (Caller::Blocking, Results::Whole(_)) => ("def", "self._send", result),
            (Caller::Awaited, Results::Whole(_)) => ("async def", "await self._send", result),
            (Caller::Blocking, Results::Stream { .. }) => ("def", "self._follow", quote!($(generator("Generator"))[$result])),
            (Caller::Awaited, Results::Stream { .. }) => ("def", "self._follow", quote!($(generator("AsyncGenerator"))[$result])),
        };
        let passed = parameters.iter().map(|parameter| argument(&parameter.argument)).map(|name| format!("{name}={name}"));
        let passed = passed.chain(body.iter().map(|body| if body.is_required || self.takes_null(body) { "body=body".to_owned() } else { "body=_http.OMITTED if body is None else body".to_owned() }));
        let passed = iter::chain([method.constant.clone()], passed).join(", ");
        let declared = parameters.iter().map(|parameter| (parameter.is_required, self.parameter(parameter)));
        let declared = declared.chain(body.iter().map(|body| (body.is_required, self.sent(method, body))));
        let declared = declared.sorted_by_key(|(is_required, _)| !is_required).map(|(_, parameter)| parameter).collect_vec();
        let receiver = if declared.is_empty() { "self" } else { "self, *, " };
        let deprecated = is_deprecated.then(|| -> python::Tokens {
            let text = literal(&format!("`{verb} {path}` is deprecated"));
            quote!(@$(python::import("warnings", "deprecated"))($text)$['\r'])
        });
        quote! {
            $deprecated$definition $(member(name))($receiver$(for parameter in declared join (, ) => $parameter)) -> $returned:
                $(method.documentation())
                return $call($passed)
        }
    }

    fn parameter(&self, Parameter { argument: name, is_required, encoding, schema, .. }: &Parameter) -> python::Tokens {
        let annotation = self.client.sent(schema);
        let accepted = if *encoding == Encoding::Json { SPELLING.annotation(annotation) } else { accepted(annotation) };
        let name = argument(name);
        match annotation {
            _ if *is_required => quote!($name: $accepted),
            Type(Shape::Any | Shape::Nullable(_)) => quote!($name: $accepted = None),
            _ => quote!($name: $accepted | None = None),
        }
    }

    fn sent(&self, method: &Method<'_>, body: &Body) -> python::Tokens {
        let http = &self.http;
        let accepted: python::Tokens = match &body.payload.content {
            RequestContent::Json(schema) => SPELLING.annotation(self.client.sent(schema)),
            RequestContent::Form(_) | RequestContent::Multipart(_) => quote!($(method.form.as_deref())),
            RequestContent::Text => quote!(str),
            RequestContent::Bytes => quote!($(&self.library).Upload),
        };
        match (body.is_required, self.takes_null(body)) {
            (true, _) => quote!(body: $accepted),
            (false, true) => quote!(body: $accepted | $http.Omitted = $http.OMITTED),
            (false, false) => quote!(body: $accepted | None = None),
        }
    }

    fn takes_null(&self, body: &Body) -> bool {
        let RequestContent::Json(schema) = &body.payload.content else { return false };
        matches!(self.client.types.resolved(self.client.sent(schema)).0, Shape::Any | Shape::Nullable(_) | Shape::Scalar(Scalar::Null))
    }

    // --- [ANSWERS]

    fn result(&self, method: &Method<'_>) -> python::Tokens {
        match &method.operation.results {
            Results::Whole(answers) if method.results.is_empty() => self.whole(answers.first()),
            Results::Whole(_) => union(method.results.iter().map(|class| quote!($class))),
            Results::Stream { payload: Payload { content: StreamContent::Lines(schema), .. }, .. } => SPELLING.annotation(self.client.received(schema)),
            Results::Stream { payload: Payload { content: StreamContent::Events(Events { others, .. }), .. }, .. } => {
                let library = &self.library;
                let others: python::Tokens = others.as_ref().map_or_else(|| quote!($library.UnrecognizedEvent), |data| quote!($library.Event[$(self.content(Some(data)))]));
                union(method.events.values().map(|class| -> python::Tokens { quote!($class) }).chain([others]))
            }
        }
    }

    fn whole(&self, answer: &Answer) -> python::Tokens { self.content(answer.payload.as_ref().map(|payload| &payload.content)) }

    fn content(&self, content: Option<&Content>) -> python::Tokens {
        match content {
            None => quote!(None),
            Some(Content::Json(schema)) => SPELLING.annotation(self.client.received(schema)),
            Some(Content::Text) => quote!(str),
            Some(Content::Bytes) => quote!(bytes),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(file: &Path, access: &Access<'_>) -> Files {
    let (clients, refused): (Vec<_>, Vec<_>) = access.clients.iter().map(|client| files(file, access, client)).partition_result();
    NEVec::try_from_vec(refused).map_or(Ok(()), Err)?;
    let (library, types) = match access.library {
        Library::Embedded => (".", TYPES),
        Library::Referenced => ("zirbana.clients", ""),
    };
    let runtimes = access.clients.iter().map(|client| Runtime::new(client.calls)).unique_by(|runtime| runtime.module).map(|Runtime { module, source, .. }| {
        let source = source.replace("from zirbana.clients import", &format!("from {library} import"));
        (file.with_file_name(module).with_extension("py"), document(&access.heading("Runtime of the clients"), &source))
    });
    Ok(iter::chain([(file.to_owned(), document(&access.heading("Types of the clients"), types))], runtimes).chain(clients.concat()).collect())
}

fn files(file: &Path, access: &Access<'_>, client: &Client<'_>) -> Result<Vec<(PathBuf, String)>, RenderError> {
    let Client { key, process, calls, stubs } = client;
    let distribution = Runtime::new(calls).distribution;
    access.features.contains(distribution).ok_or_else(|| RenderError::MissingDependency { process: (*process).clone(), dependency: format!("`{distribution}`") })?;
    let (name, heading) = (python_identifier(key.as_ref()), format!("Client for `{process}`"));
    match calls {
        Calls::OpenApi(description) => Ok(vec![(file.with_file_name(&name).with_extension("py"), module(access, &heading, &operations(access.library, key.as_ref(), process, description)))]),
        Calls::Grpc(protos) => {
            let folder = file.with_file_name(&name);
            let services = services(&name, process, protos, stubs)?;
            let types = access.heading(&format!("gRPC types for `{process}`"));
            let stubs = stubs.iter().filter(|(path, _)| path != Path::new("__init__.py")).map(|(path, text)| (folder.join(path), format!("# {types}\n\n{text}")));
            Ok(iter::chain([(folder.join("__init__.py"), module(access, &heading, &services))], stubs).collect())
        }
    }
}

// --- [OPENAPI]

fn operations(library: Library, key: &str, process: &ProcessReference, description: &Description) -> python::Tokens {
    const RESERVED: [&str; 10] = ["AsyncGenerator", "False", "Generator", "Literal", "Mapping", "None", "NotRequired", "Sequence", "True", "TypedDict"];
    let name = pascal(key);
    let [blocking, awaited] = &[format!("{name}Client"), format!("Async{name}Client")];
    let mut taken = RESERVED.map(str::to_owned).into_iter().chain([blocking.clone(), awaited.clone()]).collect::<BTreeSet<_>>();
    let client = &openapi::Client::new(description, "", &mut taken);
    let methods = &client.operations.iter().map(|operation| Method::new(operation, &mut taken)).collect_vec();
    let library = match library {
        Library::Embedded => python::import("..", "clients"),
        Library::Referenced => python::import("zirbana", "clients"),
    };
    let module = &Module { http: python::import(".", HTTP.module), library, client };
    let (http, default) = (&module.http, &python::import("..", format!("get_{}", python_identifier(key))));
    let class = |caller: Caller| -> python::Tokens {
        let (class, base, manner) = match caller {
            Caller::Blocking => (blocking, "Client", "block until the answer is there"),
            Caller::Awaited => (awaited, "AsyncClient", "are awaited"),
        };
        quote! {
            class $class($http.$base, default=$default):
                $(docstring(&format!("Client for `{process}` whose calls {manner}.")))
                $['\n']
                $(for method in methods join ($['\n']) => $(module.method(method, caller)))
        }
    };
    let classes = SPELLING.declarations(&client.types).chain(methods.iter().flat_map(|method| module.classes(method)));
    blocks(classes.chain(methods.iter().map(|method| module.call(method))).chain([Caller::Blocking, Caller::Awaited].map(class)))
}

const fn events(results: &Results) -> Option<&Events> { if let Results::Stream { payload, .. } = results { payload.content.events() } else { None } }

// --- [ARGUMENTS]

fn accepted(annotation: &Type) -> python::Tokens {
    match &annotation.0 {
        Shape::List { item, .. } => quote!($(sequence())[$(SPELLING.annotation(item))]),
        Shape::Tuple { items, .. } => quote!($(sequence())[$(union(items.iter().unique().map(|item| SPELLING.annotation(item))))]),
        Shape::Map { names, values } => quote!($(python::import("collections.abc", "Mapping"))[$(names.as_deref().unwrap_or("str")), $(SPELLING.annotation(values))]),
        Shape::Nullable(value) => quote!($(accepted(value)) | None),
        _ => SPELLING.annotation(annotation),
    }
}

fn sequence() -> python::Import { python::import("collections.abc", "Sequence") }

// --- [NAMES]

fn argument(name: &str) -> String {
    match python_identifier(name) {
        name if name == "self" => "self_".to_owned(),
        name => name,
    }
}

fn member(name: &str) -> String {
    const TAKEN: [&str; 14] = ["aclose", "bool", "bytes", "clients", "close", "deprecated", "dict", "float", "http", "int", "list", "object", "str", "with_options"];
    let name = python_identifier(name);
    if TAKEN.contains(&name.as_str()) { format!("{name}_") } else { name }
}

fn literal(text: &str) -> String { Value::from(text).to_string() }

fn line(text: &str) -> String { text.split_whitespace().join(" ") }

// --- [GRPC]

fn services(key: &str, process: &ProcessReference, protos: &Protos, stubs: &[(PathBuf, String)]) -> Result<python::Tokens, RenderError> {
    let services = protos.services().collect_vec();
    let repeated = services.iter().map(|service| service.name.as_str()).duplicates().collect::<BTreeSet<_>>();
    let (grpc, default) = (&python::import("..", GRPC.module), &python::import("...", format!("get_{key}")));
    let callers = services.iter().map(|service| {
        let address = [service.package.as_str(), service.name.as_str()].into_iter().filter(|part| !part.is_empty()).join(".");
        let (folders, module) = stub(&service.file);
        let file = folders.iter().chain([&module]).collect::<PathBuf>().with_extension("py");
        let absent = || RenderError::Stubs { process: process.clone(), reason: format!("`protoc-gen-connectrpc` wrote no `{}` for `{address}`", file.display()) };
        stubs.iter().any(|(path, _)| *path == file).ok_or_else(absent)?;
        let import = python::import(format!(".{}", folders.join(".")), module.clone());
        let stub = &if folders.is_empty() { import } else { import.with_alias(folders.iter().chain([&module]).join("_")) };
        let class = public(&service.name);
        let name = if repeated.contains(service.name.as_str()) { pascal(&address) } else { service.name.clone() };
        let caller = |base: &str, manner: &str| -> python::Tokens {
            quote! {
                class $(format!("{name}{base}"))($grpc.$base, $stub.$(format!("{class}{base}")), default=$default):
                    $(docstring(&format!("Client for the service `{address}` of `{process}` whose calls {manner}.")))
            }
        };
        Ok([caller("Client", "are awaited"), caller("ClientSync", "block until the answer is there")])
    });
    callers.collect::<Result<Vec<_>, _>>().map(|callers| blocks(callers.into_iter().flatten()))
}

fn stub(file: &str) -> (Vec<String>, String) {
    let module = |part: &str| {
        let word = part.replace(|letter: char| !letter.is_ascii_alphanumeric() && letter != '_', "_");
        let word = public(&if word.starts_with(|letter: char| letter.is_ascii_digit()) { format!("_{word}") } else { word });
        if word.trim_end_matches('_').ends_with("_pb") { format!("{word}_") } else { word }
    };
    let file = file.strip_suffix(".proto").unwrap_or(file);
    let (folders, name) = file.rsplit_once('/').map_or((None, file), |(folders, name)| (Some(folders), name));
    (folders.into_iter().flat_map(|folders| folders.split('/')).map(module).collect(), format!("{}_connect", module(name)))
}

fn public(name: &str) -> String {
    let word = name.trim_end_matches('_');
    let name = if python_identifier(word) == format!("{word}_") { format!("{name}_") } else { name.to_owned() };
    if name.starts_with('_') || name.starts_with("pb_") { format!("pb_{name}") } else { name }
}
