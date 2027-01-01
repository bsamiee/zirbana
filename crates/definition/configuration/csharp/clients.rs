use core::iter;
use std::path::Path;

use genco::lang::csharp;
use genco::quote;
use heck::{AsLowerCamelCase, AsUpperCamelCase};
use itertools::Itertools;
use validated::Validated;
use zirbana::names::DOTNET_MEMBERS;
use zirbana_bindings::csharp::{Annotation, JSON, Spelling, documentation, identifier, literal};
use zirbana_bindings::types::{self, Type};
use zirbana_bindings::{pascal, unique_names};

use super::{constant, file, namespace, serialized, template};
use crate::access::{self, Access};
use crate::descriptions::Calls;
use crate::errors::RenderError;
use crate::openapi::{self, Argument, Body, Case, Client, Content, Described, Description, Field, FormEncoding, Items, Key, Operation, Parameter, RequestContent, Results, Status};
use crate::reader::Files;

// --- [TYPES] ---------------------------------------------------------------------------

struct Subject {
    parameters: &'static str,
    key: &'static str,
    content: &'static str,
    member: &'static str,
}

struct Api {
    client: Client,
    unions: Vec<csharp::Tokens>,
}

impl Api {
    const STREAM: &str = "System.IO.Stream";

    const ANSWER: Subject = Subject { parameters: "ApiAnswer answer", key: "(int)answer.Status", content: "answer", member: "Body" };

    // --- [CALLS]

    fn render(mut self, access: &Access<'_>, name: &str, access::Client { key, process, .. }: &access::Client<'_>, description: &Description) -> csharp::Tokens {
        let (client, json) = (&format!("{name}Client"), &format!("{name}Json"));
        let names = unique_names([], description.operations.iter().map(|operation| pascal(&operation.name)));
        let methods = iter::zip(&names, &description.operations).map(|(name, operation)| self.method(name, operation)).collect_vec();
        let resource = access.entries.iter().find(|entry| entry.key == *key).map(constant);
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
            $(serialized(&self.client.types, json, &[JSON, "string"]))
        }
    }

    fn method(&mut self, name: &str, operation: &Operation) -> csharp::Tokens {
        const ARGUMENTS: openapi::Spelling = openapi::Spelling {
            taken: &["cancellationToken", "configure"],
            name: |word| identifier(AsLowerCamelCase(word).to_string()),
            body: Api::STREAM,
            field: "string",
            file: "FilePart",
            has_flat_forms: true,
            ..
        };
        let Operation { description, is_deprecated, method, path, body, accept, results, failures, .. } = operation;
        let arguments = self.client.arguments(operation, &ARGUMENTS);
        let failure = (!failures.is_empty()).then(|| self.union(&format!("{name}Failure"), &format!("Failures that the description of `{name}Async` states."), &Self::ANSWER, failures));
        let (returns, reading) = self.reading(name, results);

        let form = body.iter().filter_map(|body| if let Body { is_required: true, content: RequestContent::Form(encoding, _), .. } = body { Some(encoding.into_str()) } else { None });
        let form = form.map(|encoding| format!(".{}()", AsUpperCamelCase(encoding)));
        let steps = arguments.iter().map(step).chain(form).chain(accept.iter().map(|media_types| format!(".Accept({})", literal(media_types))));
        let steps = steps.chain(failure.iter().map(|failure| format!(".OnFailure({failure}.Read)"))).chain([reading]);
        let expression = iter::once(format!("Request({}, {})", literal(method.as_str()), literal(path))).chain(steps).collect::<String>();

        let described = arguments.iter().filter_map(|Argument { field, .. }| Some(documentation(&format!("param name=\"{}\"", field.key.trim_start_matches('@')), field.description.as_deref()?)));
        let refused = failure.iter().map(|failure| format!("/// <exception cref=\"ApiException{{TFailure}}\">Holds a <see cref=\"{failure}\"/>.</exception>"));
        let lines = iter::once(documentation("summary", description)).chain(described).chain(refused);
        let declared = arguments.iter().sorted_by_key(|argument| !argument.field.is_required).map(|Argument { field: types::Field { key, annotation, is_required, .. }, .. }| {
            let annotation = self.annotation(annotation);
            if *is_required { format!("{annotation} {key}") } else { format!("{}? {key} = null", annotation.name) }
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

    fn reading(&mut self, name: &str, results: &Results) -> (String, String) {
        const TASK: &str = "System.Threading.Tasks.Task";
        const OPTIONS: &str = "configure, cancellationToken";
        const EVENT: Subject = Subject { parameters: "string name, ApiContent data", key: "name", content: "data", member: "Data" };
        match results {
            Results::One(Case { key, content, .. }) => {
                let (returns, step) = match content {
                    None => (TASK.to_owned(), format!(".SendAsync({OPTIONS})")),
                    Some(Content::Bytes) => (format!("Task<{}>", Self::STREAM), format!(".OpenAsync({OPTIONS})")),
                    Some(content) => {
                        let (annotation, read) = self.content(content);
                        (format!("Task<{annotation}>"), format!(".ReadAsync(static answer => answer.{read}, {OPTIONS})"))
                    }
                };
                (returns, format!("{}{step}", success(key)))
            }
            Results::Several(cases) => {
                let union = self.union(&format!("{name}Result"), &format!("Results that the description of `{name}Async` states."), &Self::ANSWER, cases);
                (format!("Task<{union}>"), format!(".ReadAsync({union}.Read, {OPTIONS})"))
            }
            Results::Stream { key, media_type, items } => {
                let (item, step, read) = match items {
                    Items::Lines(schema) => {
                        let line = self.annotation(self.client.annotation(schema));
                        (line.to_string(), "LinesAsync", format!("static line => line.{}", json(&line)))
                    }
                    Items::Events(content) => {
                        let (annotation, read) = self.content(content);
                        (format!("SseItem<{annotation}>"), "EventsAsync", format!("static (_, data) => data.{read}"))
                    }
                    Items::Cases(cases) => {
                        let union = self.union(&format!("{name}Event"), &format!("Events that the description of `{name}Async` states."), &EVENT, cases);
                        (format!("SseItem<{union}>"), "EventsAsync", format!("{union}.Read"))
                    }
                };
                (format!("IAsyncEnumerable<{item}>"), format!("{}.{step}({}, {read}, {OPTIONS})", success(key), literal(media_type)))
            }
        }
    }

    fn union(&mut self, name: &str, summary: &str, Subject { parameters, key: subject, content: source, member }: &Subject, cases: &[Case]) -> String {
        let name = self.client.name(name);
        let words = cases.iter().map(Case::name).map(|word| if self.client.types.declarations.contains_key(&word) { format!("{word}Case") } else { word });
        let names = unique_names(DOTNET_MEMBERS.iter().copied().chain([name.as_str(), "Body", "Data", "Name", "Read", "Status"]), words);
        let cases = iter::zip(names, cases).map(|(case, Case { key, description, content })| {
            let (pattern, told) = match key {
                Key::Status(Status::Code(code)) => (code.as_str().to_owned(), None),
                Key::Status(Status::Class(class)) => (format!(">= {class}00 and < {}00", class + 1), Some(("HttpStatusCode Status", "answer.Status"))),
                Key::Status(Status::Default) => ("_".to_owned(), Some(("HttpStatusCode Status", "answer.Status"))),
                Key::Event(word) => (literal(word), None),
                Key::OtherEvent | Key::UnrecognizedEvent => ("_".to_owned(), Some(("string Name", "name"))),
            };
            let content = content.as_ref().map(|content| self.content(content)).map(|(annotation, read)| (format!("{annotation} {member}"), format!("{source}.{read}")));
            let (members, values): (Vec<_>, Vec<_>) = told.map(|(member, value)| (member.to_owned(), value.to_owned())).into_iter().chain(content).unzip();
            let declared = (documentation("summary", description), format!("public sealed record {case}({}) : {name};", members.join(", ")));
            (declared, (pattern, format!("new {case}({})", values.join(", "))))
        });
        let (declared, arms): (Vec<_>, Vec<_>) = cases.unzip();
        let undocumented = arms.iter().all(|(pattern, _)| pattern != "_").then(|| ("_".to_owned(), "throw answer.Undocumented()".to_owned()));
        let arms = arms.into_iter().chain(undocumented).map(|(pattern, value)| format!("{pattern} => {value},"));
        let (own, read) = (name.as_str(), format!("{name} Read({parameters}) => {subject}"));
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
        let annotation = self.annotation(&self.client.value(content, "byte[]"));
        let read = match content {
            Content::Json(_) => json(&annotation),
            Content::Text(_) | Content::Bytes => AsUpperCamelCase(content.into_str()).to_string(),
        };
        (annotation.to_string(), read)
    }

    fn annotation(&self, annotation: &Type) -> Annotation { Spelling::new(&self.client.types, "").annotation(annotation) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(path: &Path, access: &Access<'_>, clients: &[access::Client<'_>]) -> Files {
    const RESERVED: [&str; 14] = [
        "ApiAnswer",
        "ApiClientBase",
        "ApiContent",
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
    let own = |name: &str, heading: &str, body: &csharp::Tokens| (path.with_file_name(name), file(&access.heading(heading), body));
    let described = clients.iter().filter_map(|client| if let Calls::OpenApi(description) = client.calls { Some((client, description)) } else { None });
    let apis = described.map(|(client, description)| {
        let name = AsUpperCamelCase(client.key.as_ref()).to_string();
        let reserved = RESERVED.map(str::to_owned).into_iter().chain(["Api", "Client", "Json"].map(|part| format!("{name}{part}")));
        let api = Api { client: Client::new(description, reserved), unions: Vec::new() };
        own(&format!("{name}Api.g.cs"), &format!("Client `{}`", client.key), &api.render(access, &name, client, description))
    });
    let apis = apis.collect_vec();
    let runtime = apis.first().map(|_| (path.to_owned(), file(&access.heading("Clients"), &quote!($(template(include_str!("Clients.cs"), access))))));
    let channels = clients.iter().find(|client| matches!(client.calls, Calls::Grpc(_)));
    let channels = channels.map(|_| own("Channels.g.cs", "Channels", &quote!($(template(include_str!("Channels.cs"), access)))));

    let stubs = clients.iter().flat_map(|client| client.stubs.iter().map(move |(file, text)| (file, (client, text)))).into_group_map();
    let stubs = stubs.into_iter().sorted_by(|(file, _), (other, _)| file.cmp(other)).filter_map(|(file, stated)| {
        let conflict = stated.iter().tuple_windows().find(|((_, text), (_, other))| text != other);
        let conflict = conflict.map(|((client, _), (other, _))| RenderError::Redefined { file: file.clone(), process: client.process.clone(), other: other.process.clone() });
        let text = stated.first().map(|(_, text)| (path.with_file_name(file), format!("// <auto-generated/>\n// {}\n{text}", access.heading("gRPC client"))));
        conflict.map(Err).or(text.map(Ok))
    });
    let stubs = stubs.collect::<Validated<Vec<_>, _>>().ok()?;
    Ok(runtime.into_iter().chain(channels).chain(apis).chain(stubs).collect())
}

fn json(annotation: &Annotation) -> String { format!("Json<{annotation}>({})", if annotation.is_nullable { "isNullable: true" } else { "" }) }

fn step(Argument { field: types::Field { key: value, .. }, described }: &Argument<'_>) -> String {
    match described {
        Described::Parameter(Parameter { name, location, encoding, .. }) =>
            format!(".{}({}, {value}, ApiStyle.{})", AsUpperCamelCase(location.into_str()), literal(name), AsUpperCamelCase(encoding.into_str())),
        Described::Body(Body { is_required, media_type, content, .. }) => {
            let RequestContent::Whole(content) = content else { return String::new() };
            let omission = if *is_required || !matches!(content, Content::Json(_)) { String::new() } else { format!(", isOmitted: {value} is null") };
            format!(".{}({value}, {}{omission})", AsUpperCamelCase(content.into_str()), literal(media_type))
        }
        Described::Field(encoding, Field { name, is_repeated, media_type, content, .. }) => {
            let values = if *is_repeated { value.clone() } else { format!("[{value}]") };
            let style = if matches!(content, Content::Json(_)) { "ApiStyle.Json" } else { "ApiStyle.Delimited" };
            let media_type = media_type.as_deref().map_or_default(|media_type| format!(", {}", literal(media_type)));
            match (encoding, content) {
                (FormEncoding::Form, _) => format!(".Fields({}, {values}, {style})", literal(name)),
                (FormEncoding::Multipart, Content::Bytes) => format!(".Files({}, {values}{media_type})", literal(name)),
                (FormEncoding::Multipart, Content::Json(_) | Content::Text(_)) => format!(".Parts({}, {values}, {style}{media_type})", literal(name)),
            }
        }
    }
}

fn success(key: &Key) -> String { if let Key::Status(Status::Code(code)) = key { format!(".Success({})", code.as_str()) } else { String::new() } }
