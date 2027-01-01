use core::iter;

use genco::lang::csharp;
use genco::quote;
use heck::{AsLowerCamelCase, AsUpperCamelCase};
use itertools::Itertools;
use validated::Validated;
use zirbana::names::DOTNET_MEMBERS;
use zirbana_bindings::csharp::{Annotation, JSON, Spelling, documentation, identifier, literal};
use zirbana_bindings::types::Type;
use zirbana_bindings::{pascal, unique_names};

use super::{CLIENTS, constant, file, namespace, serialized, template};
use crate::access::{self, Access};
use crate::descriptions::Calls;
use crate::errors::RenderError;
use crate::openapi::{self, Case, Client, Content, Description, Encoding, Key, Location, Operation, Parameter, Status, Stream};
use crate::reader::Files;

// --- [TYPES] ---------------------------------------------------------------------------

struct Api {
    client: Client,
    unions: Vec<csharp::Tokens>,
}

impl Api {
    const STREAM: &str = "System.IO.Stream";

    // --- [CALLS]

    fn render(mut self, access: &Access<'_>, name: &str, access::Client { key, process, .. }: &access::Client<'_>, description: &Description) -> csharp::Tokens {
        let (client, json) = (&format!("{name}Client"), &format!("{name}Json"));
        let names = unique_names([], description.operations.iter().map(|operation| pascal(&operation.name)));
        let methods = iter::zip(&names, &description.operations).map(|(name, operation)| self.method(name, operation)).collect_vec();
        let resource = constant(key);
        quote! {
            namespace $(namespace(access)).$(name)Api;
            $['\n']
            using System;
            using System.Collections.Generic;
            using System.Linq;
            using System.Net;
            using System.Net.Http;
            using System.Net.ServerSentEvents;
            using System.Text.Json;
            using System.Text.Json.Serialization;
            using System.Text.Json.Serialization.Metadata;
            using System.Threading;
            using System.Threading.Tasks;
            $['\n']
            $(documentation("summary", &format!("{} A test can override each operation.", description.heading(process))))
            public class $client : ApiClientBase
            {
                $(documentation("summary", "Calls the process that the app reads, on connections of its own."))
                public $client() : this(Resources.$resource.Read()) { }
                $['\n']
                $(documentation("summary", "Calls a process that a test fixture reads, or one at another address, on connections of its own."))
                public $client(IProcessConnection connection) : base(connection, $json.Default) { }
                $['\n']
                $(documentation("summary", "Calls the `BaseAddress` of a client that the app owns, such as one of `IHttpClientFactory`."))
                public $client(HttpClient http) : base(http, $json.Default) { }
                $(for method in methods => $['\n']$method)
            }
            $(for union in self.unions => $['\n']$union)
            $['\n']
            $(serialized(&self.client.types, json, &[JSON, "string", "IReadOnlyList<string>"]))
        }
    }

    fn method(&mut self, name: &str, operation: &Operation) -> csharp::Tokens {
        const ARGUMENTS: openapi::Spelling = openapi::Spelling {
            taken: &["cancellationToken", "configure"],
            name: |word| identifier(AsLowerCamelCase(word).to_string()),
            bytes: |location| match location {
                Location::Form => "string",
                Location::Multipart => "FilePart",
                Location::Path | Location::Query | Location::Header | Location::Cookie | Location::Body => Api::STREAM,
            },
        };
        let Operation { description, is_deprecated, method, path, required_form, failures, .. } = operation;
        let arguments = self.client.arguments(operation, &ARGUMENTS);
        let failure = (!failures.is_empty()).then(|| self.union(&format!("{name}Failure"), &format!("Failures that the description of `{name}Async` states."), failures));
        let (returns, reading) = self.reading(name, operation);

        let form = required_form.map(|form| format!(".{}()", AsUpperCamelCase(form.into_str())));
        let steps = arguments.iter().map(step).chain(form).chain(operation.accept().map(|media_types| format!(".Accept({})", literal(&media_types))));
        let steps = steps.chain(failure.iter().map(|failure| format!(".OnFailure({failure}.Read)"))).chain([reading]);
        let expression = iter::once(format!("Request({}, {})", literal(method.as_str()), literal(path))).chain(steps).collect::<String>();

        let described = arguments.iter().filter_map(|(key, _, parameter)| Some(documentation(&format!("param name=\"{}\"", key.trim_start_matches('@')), parameter.description.as_deref()?)));
        let refused = failure.iter().map(|failure| format!("/// <exception cref=\"ApiException{{TFailure}}\">Holds a <see cref=\"{failure}\"/>.</exception>"));
        let lines = iter::once(documentation("summary", description)).chain(described).chain(refused);
        let declared = arguments.iter().sorted_by_key(|(.., parameter)| !parameter.is_required).map(|(key, annotation, parameter)| {
            let annotation = self.annotation(annotation);
            if parameter.is_required { format!("{annotation} {key}") } else { format!("{}? {key} = null", annotation.name) }
        });
        let signature = declared.chain(["Action<HttpRequestMessage>? configure = null", "CancellationToken cancellationToken = default"].map(str::to_owned)).join(", ");
        quote! {
            $(for line in lines => $line$['\r'])
            $(if *is_deprecated => [System.Obsolete])
            public virtual $returns $(name)Async($signature) =>
                $expression;
        }
    }

    // --- [ANSWERS]

    fn reading(&mut self, name: &str, Operation { stream, results, .. }: &Operation) -> (String, String) {
        const TASK: &str = "System.Threading.Tasks.Task";
        const OPTIONS: &str = "configure, cancellationToken";
        let success = match (stream, results.as_slice()) {
            (Some(Stream { status: Status::Code(code), .. }), _) | (None, [Case { key: Key::Status(Status::Code(code)), .. }]) => format!(".Success({})", code.as_str()),
            _ => String::new(),
        };
        let (annotation, read) = match results.as_slice() {
            [Case { content: None, .. }] => return (TASK.to_owned(), format!("{success}.SendAsync({OPTIONS})")),
            [Case { content: Some(Content::Bytes), .. }] => return (format!("Task<{}>", Self::STREAM), format!("{success}.OpenAsync({OPTIONS})")),
            [Case { content: Some(content), .. }] => {
                let (annotation, read) = self.content(content);
                (annotation, format!("static answer => answer.{read}"))
            }
            cases => {
                let kind = if stream.is_some() { "Event" } else { "Result" };
                let union = self.union(&format!("{name}{kind}"), &format!("{kind}s that the description of `{name}Async` states."), cases);
                (union.clone(), format!("{union}.Read"))
            }
        };
        match (stream, results.as_slice()) {
            (None, _) => (format!("Task<{annotation}>"), format!("{success}.ReadAsync({read}, {OPTIONS})")),
            (Some(Stream { media_type, .. }), [Case { key: Key::Line, .. }]) =>
                (format!("IAsyncEnumerable<{annotation}>"), format!("{success}.LinesAsync({}, {read}, {OPTIONS})", literal(media_type))),
            (Some(Stream { media_type, .. }), _) => (format!("IAsyncEnumerable<SseItem<{annotation}>>"), format!("{success}.EventsAsync({}, {read}, {OPTIONS})", literal(media_type))),
        }
    }

    fn union(&mut self, name: &str, summary: &str, cases: &[Case]) -> String {
        let name = self.client.name(name);
        let (subject, member) = if cases.iter().any(|case| matches!(case.key, Key::Status(_))) { ("(int)answer.Status", "Body") } else { ("answer.Name", "Data") };
        let words = cases.iter().map(|case| case.key.name()).map(|word| if self.client.types.declarations.contains_key(&word) { format!("{word}Case") } else { word });
        let names = unique_names(DOTNET_MEMBERS.iter().copied().chain([name.as_str(), "Body", "Data", "Name", "Read", "Status"]), words);
        let cases = iter::zip(names, cases).map(|(case, Case { key, description, content, .. })| {
            let (pattern, told) = match key {
                Key::Status(Status::Code(code)) => (code.as_str().to_owned(), None),
                Key::Status(Status::Class(class)) => (format!(">= {class}00 and < {}00", class + 1), Some(("HttpStatusCode Status", "answer.Status"))),
                Key::Status(Status::Default) => ("_".to_owned(), Some(("HttpStatusCode Status", "answer.Status"))),
                Key::Event(word) => (literal(word), None),
                Key::Line | Key::OtherEvent | Key::UnrecognizedEvent => ("_".to_owned(), Some(("string Name", "answer.Name"))),
            };
            let content = content.as_ref().map(|content| self.content(content)).map(|(annotation, read)| (format!("{annotation} {member}"), format!("answer.{read}")));
            let (members, values): (Vec<_>, Vec<_>) = told.map(|(member, value)| (member.to_owned(), value.to_owned())).into_iter().chain(content).unzip();
            let declared = (documentation("summary", description), format!("public sealed record {case}({}) : {name};", members.join(", ")));
            (declared, (pattern, format!("new {case}({})", values.join(", "))))
        });
        let (declared, arms): (Vec<_>, Vec<_>) = cases.unzip();
        let undocumented = arms.iter().all(|(pattern, _)| pattern != "_").then(|| ("_".to_owned(), "throw answer.Undocumented()".to_owned()));
        let arms = arms.into_iter().chain(undocumented).map(|(pattern, value)| format!("{pattern} => {value},"));
        let (own, read) = (name.as_str(), format!("{name} Read(ApiAnswer answer) => {subject}"));
        self.unions.push(quote! {
            $(documentation("summary", summary))
            public abstract record $own
            {
                private $own() { }
                $['\n']
                $(for (description, case) in declared => $description$['\r']$case$['\n'])
                internal static $read switch
                {
                    $(for arm in arms => $arm$['\r'])
                };
            }
        });
        name
    }

    fn content(&self, content: &Content) -> (String, String) {
        let annotation = self.annotation(&self.client.answer(content, "byte[]"));
        let read = match content {
            Content::Json(_) => json(&annotation),
            Content::Text | Content::Bytes => AsUpperCamelCase(content.into_str()).to_string(),
        };
        (annotation.to_string(), read)
    }

    fn annotation(&self, annotation: &Type) -> Annotation { Spelling::new(&self.client.types, "").annotation(annotation) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(access: &Access<'_>, clients: &[access::Client<'_>]) -> Files {
    const RESERVED: [&str; 13] = [
        "ApiAnswer",
        "ApiClientBase",
        "ApiException",
        "ApiStyle",
        "CancellationToken",
        "FilePart",
        "HttpClient",
        "HttpRequestMessage",
        "HttpStatusCode",
        "IProcessConnection",
        JSON,
        "Resources",
        "System",
    ];
    let own = |name: &str, heading: &str, body: &csharp::Tokens| access.beside(name, file(&access.heading(heading), body));
    let described = clients.iter().filter_map(|client| if let Calls::OpenApi(description) = client.calls { Some((client, description)) } else { None });
    let apis = described.map(|(client, description)| {
        let name = AsUpperCamelCase(client.key.as_ref()).to_string();
        let reserved = RESERVED.map(str::to_owned).into_iter().chain(["Api", "Client", "Json"].map(|part| format!("{name}{part}")));
        let api = Api { client: Client::new(description, reserved), unions: Vec::new() };
        own(&format!("{name}Api.g.cs"), &format!("Client `{}`", client.key), &api.render(access, &name, client, description))
    });
    let apis = apis.collect_vec();
    let runtime = apis.first().map(|_| own(CLIENTS, "Clients", &quote!($(template(include_str!("Clients.cs"), access)))));
    let channels = clients.iter().find(|client| matches!(client.calls, Calls::Grpc(_)));
    let channels = channels.map(|_| own("Channels.g.cs", "Channels", &quote!($(template(include_str!("Channels.cs"), access)))));

    let stubs = clients.iter().flat_map(|client| client.stubs.iter().map(move |(file, text)| (file, (client, text)))).into_group_map();
    let stubs = stubs.into_iter().sorted_by(|(file, _), (other, _)| file.cmp(other)).filter_map(|(file, stated)| {
        let conflict = stated.iter().tuple_windows().find(|((_, text), (_, other))| text != other);
        let conflict = conflict.map(|((client, _), (other, _))| RenderError::Redefined { file: file.clone(), process: client.process.clone(), other: other.process.clone() });
        let text = stated.first().map(|(_, text)| access.beside(file, format!("// <auto-generated/>\n// {}\n{text}", access.heading("gRPC client"))));
        conflict.map(Err).or(text.map(Ok))
    });
    let stubs = stubs.collect::<Validated<Vec<_>, _>>().ok()?;
    Ok(runtime.into_iter().chain(channels).chain(apis).chain(stubs).collect())
}

fn json(annotation: &Annotation) -> String { format!("Json<{annotation}>({})", if annotation.is_nullable { "isNullable: true" } else { "" }) }

fn step((value, _, Parameter { name, location, is_required, encoding, media_type, .. }): &(String, Type, &Parameter)) -> String {
    let media_type = media_type.as_deref().map_or_default(|media_type| format!(", {}", literal(media_type)));
    match (location, encoding) {
        (Location::Body, Encoding::Json(_)) if !is_required => format!(".Json({value}{media_type}, isOmitted: {value} is null)"),
        (Location::Body, Encoding::Json(_)) => format!(".Json({value}{media_type})"),
        (Location::Body, Encoding::Bytes { .. }) => format!(".Bytes({value}{media_type})"),
        (Location::Body, _) => format!(".Text({value}{media_type})"),
        (Location::Multipart, Encoding::Bytes { is_repeated: true }) => format!(".Files({}, {value}{media_type})", literal(name)),
        (Location::Multipart, Encoding::Bytes { is_repeated: false }) => format!(".Files({}, [{value}]{media_type})", literal(name)),
        (location, encoding) => format!(".{}({}, {value}, ApiStyle.{}{media_type})", AsUpperCamelCase(location.into_str()), literal(name), AsUpperCamelCase(encoding.into_str())),
    }
}
