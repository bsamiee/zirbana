use core::iter;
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

use super::messages::{Member, annotated, declarations, documentation, typed_dict, union};
use super::{blocks, docstring, document, module};
use crate::access::{Access, Client, Library};
use crate::descriptions::Calls;
use crate::errors::RenderError;
use crate::messages::Type;
use crate::names::{pascal, unique_name};
use crate::openapi::{
    self, Answer, AnswerContent, Body, Description, Encoding, Event, EventData, Field, FieldContent, Location, Operation, Parameter, PathPart, Payload, RequestContent, Results, Status, StreamContent,
};
use crate::protobuf::Protos;
use crate::writer::Files;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LIBRARY: &str = "Written by `cargo xtask generate` from `crates/definition/configuration/python/clients.py`. Change that file in place of this one.";
pub(super) const TYPES: &str = include_str!("clients.py");

const HTTP: Runtime = Runtime { distribution: "httpx2", module: "_http", source: include_str!("clients/_http.py") };
const GRPC: Runtime = Runtime { distribution: "connectrpc", module: "_grpc", source: include_str!("clients/_grpc.py") };

const JSON: &str = "application/json";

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
        let names = events(&operation.results).filter_map(|event| event.name.as_deref()).collect::<BTreeSet<_>>();
        let events = names.into_iter().map(|name| (name, class(&format!("{}Event", pascal(name))))).collect();
        let failures = operation.failures.iter().map(|answer| class(&format!("{}Error", answer.status.name().trim_end_matches("Error")))).collect();
        Self { operation, constant: format!("_{}", operation.name.to_uppercase()), form, results, events, failures }
    }

    fn template(&self) -> String {
        let parts = self.operation.path.iter().map(|part| match part {
            PathPart::Text(text) => text.clone(),
            PathPart::Argument(name) => format!("{{{}}}", argument(name)),
        });
        parts.collect()
    }

    fn documentation(&self) -> String {
        let Operation { description, method, parameters, body, failures, .. } = self.operation;
        let summary = description.as_deref().map(str::trim).filter(|text| !text.is_empty()).map_or_else(|| format!("Call `{method} {}`.", self.template()), str::to_owned);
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
        answer.description.as_deref().map(line).filter(|text| !text.is_empty()).unwrap_or_else(|| format!("Answer {} of `{}`.", status(answer.status).trim_matches('"'), self.operation.name))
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
            Results::Whole(answers) => iter::zip(&method.results, answers).map(|(class, answer)| self.class(class, "Answer", &self.whole(answer).1, &method.answer(answer))).collect_vec(),
            Results::Stream { .. } => Vec::new(),
        };
        let events = events(results).filter_map(|Event { name: event, data }| {
            let event = event.as_deref()?;
            Some(self.class(method.events.get(event)?, "Event", &self.data(data).1, &format!("Event `{event}` of `{name}`.")))
        });
        let failures = iter::zip(&method.failures, failures).map(|(class, answer)| self.class(class, "AnswerError", &self.whole(answer).1, &method.answer(answer)));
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
                FieldContent::Text(schema) | FieldContent::Json(schema) => annotated(self.client.sent(schema)),
                FieldContent::Bytes => file.clone(),
            };
            let annotation = if *is_repeated { quote!($(sequence())[$annotation]) } else { annotation };
            Member { key: name, description: description.as_deref(), is_required: *is_required, is_deprecated: false, annotation }
        });
        typed_dict(name, description.as_deref().map(line).filter(|text| !text.is_empty()).map(|text| documentation(&text)), &members.collect_vec(), &quote!())
    }

    // --- [CALLS]

    fn call(&self, method: &Method<'_>) -> python::Tokens {
        let Operation { method: verb, parameters, body, results, failures, .. } = method.operation;
        let opening = |stated: Status, media_type: &str| format!("opening=({}, {})", status(stated), literal(media_type));
        let accept = match method.operation.accepted() {
            Some(accepted) if accepted == JSON => None,
            accepted => Some(format!("accept={}", accepted.map_or_else(|| "None".to_owned(), |accepted| literal(&accepted)))),
        };
        let (class, answers) = match results {
            Results::Whole(answers) => {
                let classes = method.results.iter().map(String::as_str).chain(iter::repeat("None"));
                let table = iter::zip(answers, classes).map(|(answer, class)| (status(answer.status), format!("(_http.{}, {class})", self.whole(answer).0)));
                ("Call", table_of("results", table).into_iter().collect_vec())
            }
            Results::Stream { status: stated, payload: Payload { media_type, content: StreamContent::Lines(_) } } => ("Lines", vec![opening(*stated, media_type)]),
            Results::Stream { status: stated, payload: Payload { media_type, content: StreamContent::Events(events) } } => {
                let named = events.into_iter().filter_map(|Event { name, data }| Some((literal(name.as_deref()?), format!("(_http.{}, {})", self.data(data).0, method.events.get(name.as_deref()?)?))));
                let others = events.into_iter().find(|event| event.name.is_none()).map(|event| format!("others=(_http.{}, clients.Event)", self.data(&event.data).0));
                ("Events", iter::chain([opening(*stated, media_type)], table_of("events", named)).chain(others).collect())
            }
        };
        let placed = parameters.iter().map(|parameter| (literal(&argument(&parameter.argument)), placed(parameter)));
        let body = body.as_ref().map(|body| format!("body=_http.Body.{}", self.body(body)));
        let failures = table_of("failures", iter::zip(&method.failures, failures).map(|(class, answer)| (status(answer.status), format!("(_http.{}, {class})", self.whole(answer).0))));
        let arguments = iter::chain([literal(verb.as_str()), literal(&method.template())], Some(entries(placed)).filter(|placed| placed != "{}"));
        let arguments = arguments.chain(body).chain(accept).chain(answers).chain(failures).join(", ");
        quote!($(&method.constant) = $(&self.http).$class[$(self.result(method))]($arguments))
    }

    fn body(&self, Body { is_required, payload: Payload { media_type, content }, .. }: &Body) -> String {
        match content {
            RequestContent::Json(schema) => {
                let stated = (media_type != JSON).then(|| literal(media_type));
                let absent = (!is_required && !self.takes_null(self.client.sent(schema))).then(|| "absent=None".to_owned());
                format!("json({})", stated.into_iter().chain(absent).join(", "))
            }
            RequestContent::Form(fields) => format!("form({})", entries(forms(fields))),
            RequestContent::Multipart(fields) => format!("multipart({})", entries(forms(fields))),
            RequestContent::Text => format!("text({})", literal(media_type.split(';').next().unwrap_or_default())),
            RequestContent::Bytes => format!("binary({})", literal(media_type)),
        }
    }

    // --- [METHODS]

    fn method(&self, method: &Method<'_>, caller: Caller) -> python::Tokens {
        let Operation { name, is_deprecated, method: verb, parameters, body, results, .. } = method.operation;
        let (result, generator) = (self.result(method), |name: &str| python::import("collections.abc", name));
        let (definition, call, returned): (_, _, python::Tokens) = match (caller, results) {
            (Caller::Blocking, Results::Whole(_)) => ("def", "self._send", result),
            (Caller::Awaited, Results::Whole(_)) => ("async def", "await self._send", result),
            (Caller::Blocking, Results::Stream { .. }) => ("def", "self._follow", quote!($(generator("Generator"))[$result])),
            (Caller::Awaited, Results::Stream { .. }) => ("def", "self._follow", quote!($(generator("AsyncGenerator"))[$result])),
        };
        let names = parameters.iter().map(|parameter| argument(&parameter.argument)).chain(body.iter().map(|_| "body".to_owned())).collect_vec();
        let passed = iter::chain([method.constant.clone()], names.iter().map(|name| format!("{name}={name}"))).join(", ");
        let declared = parameters.iter().map(|parameter| (parameter.is_required, self.parameter(parameter)));
        let declared = declared.chain(body.iter().map(|body| (body.is_required, self.content(method, body))));
        let declared = declared.sorted_by_key(|(is_required, _)| !is_required).map(|(_, parameter)| parameter).collect_vec();
        let receiver = if names.is_empty() { "self" } else { "self, *, " };
        let deprecated = is_deprecated.then(|| -> python::Tokens {
            let text = literal(&format!("`{verb} {}` is deprecated", method.template()));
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
        let accepted = if *encoding == Encoding::Json { annotated(annotation) } else { accepted(annotation) };
        let name = argument(name);
        match annotation {
            _ if *is_required => quote!($name: $accepted),
            Type::Any | Type::Nullable(_) => quote!($name: $accepted = None),
            _ => quote!($name: $accepted | None = None),
        }
    }

    fn content(&self, method: &Method<'_>, Body { is_required, payload, .. }: &Body) -> python::Tokens {
        let omitted = || -> python::Tokens { quote!($(&self.http).OMITTED) };
        let accepted: python::Tokens = match &payload.content {
            RequestContent::Json(schema) => match self.client.sent(schema) {
                Type::Any if !is_required => return quote!(body: object = $(omitted())),
                annotation if !is_required && self.takes_null(annotation) => return quote!(body: $(annotated(annotation)) | $(&self.http).Omitted = $(omitted())),
                annotation => annotated(annotation),
            },
            RequestContent::Form(_) | RequestContent::Multipart(_) => quote!($(method.form.as_deref())),
            RequestContent::Text => quote!(str),
            RequestContent::Bytes => quote!($(&self.library).Upload),
        };
        if *is_required { quote!(body: $accepted) } else { quote!(body: $accepted | None = None) }
    }

    fn takes_null(&self, annotation: &Type) -> bool {
        let types = &self.client.types;
        match annotation {
            Type::Any | Type::Nullable(_) | Type::Scalar(Scalar::Null) => true,
            Type::Named(name) => types.target(name).is_some_and(|target| !types.is_recursive(name) && self.takes_null(target)),
            Type::Scalar(_) | Type::Constants(_) | Type::Word { .. } | Type::List(_) | Type::Map { .. } | Type::Tuple { .. } => false,
        }
    }

    // --- [ANSWERS]

    fn result(&self, method: &Method<'_>) -> python::Tokens {
        match &method.operation.results {
            Results::Whole(answers) if method.results.is_empty() => self.whole(answers.first()).1,
            Results::Whole(_) => union(method.results.iter().map(|class| quote!($class))),
            Results::Stream { payload: Payload { content: StreamContent::Lines(schema), .. }, .. } => annotated(self.client.received(schema)),
            Results::Stream { payload: Payload { content: StreamContent::Events(events), .. }, .. } => {
                let library = &self.library;
                let others = events.into_iter().find(|event| event.name.is_none()).map(|event| self.data(&event.data).1);
                let others: python::Tokens = others.map_or_else(|| quote!($library.UnrecognizedEvent), |data| quote!($library.Event[$data]));
                union(method.events.values().map(|class| -> python::Tokens { quote!($class) }).chain([others]))
            }
        }
    }

    fn whole(&self, answer: &Answer) -> (&'static str, python::Tokens) {
        match answer.payload.as_ref().map(|payload| &payload.content) {
            None => ("NOTHING", quote!(None)),
            Some(AnswerContent::Json(schema)) => ("JSON", annotated(self.client.received(schema))),
            Some(AnswerContent::Text) => ("TEXT", quote!(str)),
            Some(AnswerContent::Bytes) => ("BYTES", quote!(bytes)),
        }
    }

    fn data(&self, data: &EventData) -> (&'static str, python::Tokens) {
        match data {
            EventData::Json(schema) => ("JSON", annotated(self.client.received(schema))),
            EventData::Text => ("TEXT", quote!(str)),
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
    let classes = declarations(&client.types).chain(methods.iter().flat_map(|method| module.classes(method)));
    blocks(classes.chain(methods.iter().map(|method| module.call(method))).chain([Caller::Blocking, Caller::Awaited].map(class)))
}

fn events(results: &Results) -> impl Iterator<Item = &Event> {
    let events = if let Results::Stream { payload: Payload { content: StreamContent::Events(events), .. }, .. } = results { Some(events) } else { None };
    events.into_iter().flatten()
}

// --- [ARGUMENTS]

fn accepted(annotation: &Type) -> python::Tokens {
    match annotation {
        Type::List(item) => quote!($(sequence())[$(annotated(item))]),
        Type::Tuple { items, .. } => quote!($(sequence())[$(union(items.iter().unique().map(annotated)))]),
        Type::Map { names, values } => quote!($(python::import("collections.abc", "Mapping"))[$(names.as_deref().unwrap_or("str")), $(annotated(values))]),
        Type::Nullable(value) => quote!($(accepted(value)) | None),
        Type::Any | Type::Scalar(_) | Type::Constants(_) | Type::Word { .. } | Type::Named(_) => annotated(annotation),
    }
}

fn sequence() -> python::Import { python::import("collections.abc", "Sequence") }

fn placed(Parameter { argument: own, name, location, encoding, .. }: &Parameter) -> String {
    let (place, name, usual) = match location {
        Location::Path => ("Path", argument(own), Encoding::Delimited),
        Location::Query => ("Query", name.clone(), Encoding::Exploded),
        Location::Header => ("Header", name.clone(), Encoding::Delimited),
        Location::Cookie => ("Cookie", name.clone(), Encoding::Delimited),
    };
    let style = match encoding {
        Encoding::Delimited => "DELIMITED",
        Encoding::Exploded => "EXPLODED",
        Encoding::Verbatim => "VERBATIM",
        Encoding::Json => "JSON",
    };
    let style = (*encoding != usual).then(|| format!("_http.Style.{style}"));
    format!("_http.{place}({})", iter::chain([literal(&name)], style).join(", "))
}

fn forms(fields: &[Field]) -> impl Iterator<Item = (String, String)> {
    fields.iter().filter_map(|Field { name, media_type, content, is_repeated, .. }| {
        let form = match content {
            FieldContent::Text(_) if media_type.is_none() && !is_repeated => return None,
            FieldContent::Text(_) => "TEXT",
            FieldContent::Json(_) => "JSON",
            FieldContent::Bytes => "BYTES",
        };
        let stated = iter::chain([format!("_http.{form}")], media_type.as_deref().map(literal)).chain(is_repeated.then(|| "is_repeated=True".to_owned()));
        Some((literal(name), format!("_http.Field({})", stated.collect_vec().join(", "))))
    })
}

fn table_of(keyword: &str, rows: impl IntoIterator<Item = (String, String)>) -> Option<String> { Some(entries(rows)).filter(|table| table != "{}").map(|table| format!("{keyword}={table}")) }

fn entries(rows: impl IntoIterator<Item = (String, String)>) -> String { format!("{{{}}}", rows.into_iter().map(|(key, value)| format!("{key}: {value}")).join(", ")) }

fn status(status: Status) -> String {
    match status {
        Status::Code(code) => code.as_str().to_owned(),
        Status::Class(class) => format!("\"{class}XX\""),
        Status::Default => "\"default\"".to_owned(),
    }
}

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
