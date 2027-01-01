use core::iter;
use std::path::{Path, PathBuf};

use genco::lang::python;
use genco::quote;
use genco::tokens::register;
use itertools::Itertools;
use serde_json::Value;
use validated::Validated;
use zirbana::reference::ProcessReference;
use zirbana::resource::message::Scalar;
use zirbana_bindings::pascal;
use zirbana_bindings::python::{blocks, documentation, identifier, union};
use zirbana_bindings::types::{Shape, Type};

use super::{SPELLING, document, module, raw_text};
use crate::access::{Access, Client, Library};
use crate::descriptions::Calls;
use crate::errors::RenderError;
use crate::openapi::{self, Case, Content, Description, Encoding, Key, Location, Operation, Parameter};
use crate::protobuf::{Protos, Service};
use crate::reader::Files;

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

struct Classes<'api> {
    keyword: &'static str,
    base: &'static str,
    cases: Vec<(String, &'api Case)>,
}

struct Method<'api> {
    operation: &'api Operation,
    constant: String,
    arguments: Vec<(String, Type, &'api Parameter)>,
    classes: [Classes<'api>; 2],
}

impl<'api> Method<'api> {
    fn new(operation: &'api Operation, client: &mut openapi::Client) -> Self {
        const ARGUMENTS: openapi::Spelling = openapi::Spelling { name: argument, bytes, .. };
        let Operation { stream, results, failures, .. } = operation;
        let arguments = client.arguments(operation, &ARGUMENTS);
        let (keyword, base, end) = if stream.is_some() { ("events", "Event", "Event") } else { ("results", "Answer", "") };
        let several = if results.len() > 1 { results.as_slice() } else { &[] };
        let classes = [(keyword, base, end, several), ("failures", "AnswerError", "Error", failures.as_slice())].map(|(keyword, base, end, cases)| {
            let cases = cases.iter().filter(|case| case.key.label().is_some());
            let cases = cases.map(|case| (client.name(&format!("{}{}{end}", pascal(&operation.name), case.key.name().trim_end_matches(end))), case));
            Classes { keyword, base, cases: cases.collect() }
        });
        Self { operation, constant: format!("_{}", operation.name.to_uppercase()), arguments, classes }
    }

    fn documentation(&self) -> python::Tokens {
        let arguments = self.arguments.iter().filter_map(|(key, _, parameter)| Some(format!("    {key}: {}", parameter.description.as_deref()?)));
        let [_, failures] = &self.classes;
        let raised = failures.cases.iter().map(|(class, case)| format!("    {class}: {}", case.description));
        let sections = [("Args", arguments.collect_vec()), ("Raises", raised.collect_vec())].into_iter().filter(|(_, entries)| !entries.is_empty());
        documentation(&iter::once(self.operation.description.clone()).chain(sections.map(|(title, entries)| format!("{title}:\n{}", entries.join("\n")))).join("\n\n"))
    }
}

struct Module<'client> {
    http: python::Import,
    library: python::Import,
    client: &'client openapi::Client,
}

impl Module<'_> {
    fn call(&self, method @ Method { operation, constant, arguments, classes }: &Method<'_>) -> python::Tokens {
        let classes = classes.iter().filter(|classes| !classes.cases.is_empty());
        let classes = classes.map(|Classes { keyword, cases, .. }| {
            let rows = cases.iter().filter_map(|(class, case)| Some(format!("{}: {class}", literal(&case.key.label()?))));
            format!(", {keyword}={{{}}}", rows.format(", "))
        });
        quote!($constant = $(&self.http).Operation[$(self.result(method))]($(raw_text(&operation.table(arguments).to_string()))$(classes.collect::<String>())))
    }

    fn method(&self, method: &Method<'_>, caller: Caller) -> python::Tokens {
        let Method { operation: Operation { name, is_deprecated, method: verb, path, stream, .. }, constant, arguments, .. } = method;
        let (result, generator) = (self.result(method), |name: &str| python::import("collections.abc", name));
        let (definition, call, returned): (_, _, python::Tokens) = match (caller, stream) {
            (Caller::Blocking, None) => ("def", "self._send", result),
            (Caller::Awaited, None) => ("async def", "await self._send", result),
            (Caller::Blocking, Some(_)) => ("def", "self._follow", quote!($(generator("Generator"))[$result])),
            (Caller::Awaited, Some(_)) => ("def", "self._follow", quote!($(generator("AsyncGenerator"))[$result])),
        };
        let (declared, passed): (Vec<_>, Vec<_>) = arguments.iter().map(|argument| self.argument(argument)).unzip();
        let declared = iter::zip(arguments, declared).sorted_by_key(|((.., parameter), _)| !parameter.is_required).map(|(_, declaration)| declaration).collect_vec();
        let receiver = if declared.is_empty() { "self" } else { "self, *, " };
        let deprecated = is_deprecated.then(|| -> python::Tokens {
            let text = literal(&format!("`{verb} {path}` is deprecated"));
            quote!(@$(python::import("warnings", "deprecated"))($text)$['\r'])
        });
        quote! {
            $deprecated$definition $(member(name))($receiver$(for parameter in declared join (, ) => $parameter)) -> $returned:
                $(method.documentation())
                return $call($(iter::chain([constant], &passed).join(", ")))
        }
    }

    fn argument(&self, (key, annotation, parameter): &(String, Type, &Parameter)) -> (python::Tokens, String) {
        let accepted = if matches!(parameter.encoding, Encoding::Json(_)) { SPELLING.annotation(annotation) } else { accepted(annotation) };
        let takes_null = matches!(self.client.types.resolved(annotation).0, Shape::Any | Shape::Nullable(_) | Shape::Scalar(Scalar::Null));
        let http = &self.http;
        let passed = format!("{key}={key}");
        match (parameter.location, takes_null) {
            _ if parameter.is_required => (quote!($key: $accepted), passed),
            (Location::Body, true) => (quote!($key: $accepted | $http.Omitted = $http.OMITTED), passed),
            (Location::Body, false) => (quote!($key: $accepted | None = None), format!("{key}=_http.OMITTED if {key} is None else {key}")),
            (_, true) => (quote!($key: $accepted = None), passed),
            (_, false) => (quote!($key: $accepted | None = None), passed),
        }
    }

    fn classes(&self, method: &Method<'_>) -> Vec<python::Tokens> {
        let classes = method.classes.iter().flat_map(|Classes { base, cases, .. }| cases.iter().map(move |(class, case)| (base, class, case)));
        let classes = classes.map(|(base, class, Case { description, content, .. })| {
            quote! {
                class $class($(&self.library).$(*base)[$(self.held(content.as_ref()))]):
                    $(documentation(description))
            }
        });
        classes.collect()
    }

    fn result(&self, Method { operation, classes: [own, _], .. }: &Method<'_>) -> python::Tokens {
        let library = &self.library;
        let others = operation.results.iter().filter_map(|Case { key, content, .. }| -> Option<python::Tokens> {
            let held = self.held(content.as_ref());
            match key {
                Key::Status(_) | Key::Line | Key::Event(_) => own.cases.is_empty().then_some(held),
                Key::OtherEvent => Some(quote!($library.Event[$held])),
                Key::UnrecognizedEvent => Some(quote!($library.UnrecognizedEvent)),
            }
        });
        union(own.cases.iter().map(|(class, _)| -> python::Tokens { quote!($class) }).chain(others))
    }

    fn held(&self, content: Option<&Content>) -> python::Tokens { content.map_or_else(|| quote!(None), |content| SPELLING.annotation(&self.client.answer(content, "bytes"))) }
}

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LIBRARY: &str = "Written by `cargo xtask generate` from `crates/definition/configuration/python/clients.py`. Change that file in place of this one.";
pub(super) const TYPES: &str = include_str!("clients.py");

const HTTP: Runtime = Runtime { distribution: "httpx2", module: "_http", source: include_str!("clients/_http.py") };
const GRPC: Runtime = Runtime { distribution: "connectrpc", module: "_grpc", source: include_str!("clients/_grpc.py") };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

pub(super) fn render(access: &Access<'_>, clients: &[Client<'_>]) -> Files {
    let written = clients.iter().map(|client| files(access, client)).collect::<Validated<Vec<_>, _>>().ok()?;
    let (library, types) = match access.library {
        Library::Embedded => (".", TYPES),
        Library::Referenced => ("zirbana.clients", ""),
    };
    let runtimes = clients.iter().map(|client| Runtime::new(client.calls)).unique_by(|runtime| runtime.module).map(|Runtime { module, source, .. }| {
        let source = source.replace("from zirbana.clients import", &format!("from {library} import"));
        access.beside(format!("clients/{module}.py"), document(&access.heading("Runtime of the clients"), &source))
    });
    Ok(iter::once(access.beside("clients/__init__.py", document(&access.heading("Types of the clients"), types))).chain(runtimes).chain(written.concat()).collect())
}

fn files(access: &Access<'_>, client: &Client<'_>) -> Result<Vec<(PathBuf, String)>, RenderError> {
    let Client { key, process, calls, stubs } = client;
    let distribution = Runtime::new(calls).distribution;
    access.reader.features.contains(distribution).ok_or_else(|| RenderError::MissingDependency { process: (*process).clone(), dependency: format!("`{distribution}`") })?;
    let (name, heading) = (identifier(key.as_ref()), format!("Client for `{process}`"));
    match calls {
        Calls::OpenApi(description) => Ok(vec![access.beside(format!("clients/{name}.py"), module(access, &heading, &operations(access.library, key.as_ref(), process, description)))]),
        Calls::Grpc(protos) => {
            let folder = Path::new("clients").join(&name);
            let services = services(&name, process, protos, stubs)?;
            let types = access.heading(&format!("gRPC types for `{process}`"));
            let stubs = stubs.iter().filter(|(path, _)| path != Path::new("__init__.py")).map(|(path, text)| access.beside(folder.join(path), format!("# {types}\n\n{text}")));
            Ok(iter::chain([access.beside(folder.join("__init__.py"), module(access, &heading, &services))], stubs).collect())
        }
    }
}

// --- [OPENAPI]

fn operations(library: Library, key: &str, process: &ProcessReference, description: &Description) -> python::Tokens {
    const RESERVED: [&str; 10] = ["AsyncGenerator", "False", "Generator", "Literal", "Mapping", "None", "NotRequired", "Sequence", "True", "TypedDict"];
    let name = pascal(key);
    let [blocking, awaited] = &[format!("{name}Client"), format!("Async{name}Client")];
    let mut client = openapi::Client::new(description, iter::chain(RESERVED, [blocking.as_str(), awaited.as_str()]));
    let methods = &description.operations.iter().map(|operation| Method::new(operation, &mut client)).collect_vec();
    let library = match library {
        Library::Embedded => python::import("..", "clients"),
        Library::Referenced => python::import("zirbana", "clients"),
    };
    let uploads = methods.iter().flat_map(|method| &method.arguments).any(|(.., parameter)| matches!(parameter.encoding, Encoding::Bytes { .. })).then(|| register(library.clone()));
    let module = &Module { http: python::import(".", HTTP.module), library, client: &client };
    let (http, default) = (&module.http, &python::import("..", format!("get_{}", identifier(key))));
    let class = |caller: Caller| -> python::Tokens {
        let (class, base, manner) = match caller {
            Caller::Blocking => (blocking, "Client", "block until the answer is there"),
            Caller::Awaited => (awaited, "AsyncClient", "are awaited"),
        };
        quote! {
            class $class($http.$base):
                $(documentation(&format!("Client whose calls {manner}.\n\n{}", description.heading(process))))
                $['\n']
                @$(python::import("typing", "override"))
                def _default(self) -> $http.Connection:
                    return $default()
                $['\n']
                $(for method in methods join ($['\n']) => $(module.method(method, caller)))
        }
    };
    let classes = SPELLING.declarations(&client.types).chain(methods.iter().flat_map(|method| module.classes(method)));
    let classes = blocks(classes.chain(methods.iter().map(|method| module.call(method))).chain([Caller::Blocking, Caller::Awaited].map(class)));
    quote!($uploads$classes)
}

// --- [ARGUMENTS]

const fn bytes(location: Location) -> &'static str {
    match location {
        Location::Form => "bytes",
        Location::Multipart => "clients.File",
        Location::Path | Location::Query | Location::Header | Location::Cookie | Location::Body => "clients.Upload",
    }
}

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
    match identifier(name) {
        name if name == "self" => "self_".to_owned(),
        name => name,
    }
}

fn member(name: &str) -> String {
    const TAKEN: [&str; 14] = ["aclose", "bool", "bytes", "clients", "close", "deprecated", "dict", "float", "http", "int", "list", "object", "str", "with_options"];
    let name = identifier(name);
    if TAKEN.contains(&name.as_str()) { format!("{name}_") } else { name }
}

fn literal(text: &str) -> String { Value::from(text).to_string() }

// --- [GRPC]

fn services(key: &str, process: &ProcessReference, protos: &Protos, stubs: &[(PathBuf, String)]) -> Result<python::Tokens, RenderError> {
    let (grpc, default) = (&python::import("..", GRPC.module), &python::import("...", format!("get_{key}")));
    let callers = protos.services().into_iter().map(|Service { file, name, address, title }| {
        let (folders, module) = stub(&file);
        let file = folders.iter().chain([&module]).collect::<PathBuf>().with_extension("py");
        let absent = || RenderError::Stubs { process: process.clone(), reason: format!("`protoc-gen-connectrpc` wrote no `{}` for `{address}`", file.display()) };
        stubs.iter().any(|(path, _)| *path == file).ok_or_else(absent)?;
        let import = python::import(format!(".{}", folders.join(".")), module.clone());
        let stub = &if folders.is_empty() { import } else { import.with_alias(folders.iter().chain([&module]).join("_")) };
        let class = public(&name);
        let caller = |base: &str, manner: &str| -> python::Tokens {
            quote! {
                class $(format!("{title}{base}"))($grpc.$base, $stub.$(format!("{class}{base}"))):
                    $(documentation(&format!("Client for the service `{address}` of `{process}` whose calls {manner}.")))
                    $['\n']
                    @$(python::import("typing", "override"))
                    def _default(self) -> $grpc.Connection:
                        return $default()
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
    let (folders, name) = file.rsplit_once('/').map_or((None, file), |(folders, name)| (Some(folders), name));
    (folders.into_iter().flat_map(|folders| folders.split('/')).map(module).collect(), format!("{}_connect", module(name)))
}

fn public(name: &str) -> String {
    let word = name.trim_end_matches('_');
    let name = if identifier(word) == format!("{word}_") { format!("{name}_") } else { name.to_owned() };
    if name.starts_with('_') || name.starts_with("pb_") { format!("pb_{name}") } else { name }
}
