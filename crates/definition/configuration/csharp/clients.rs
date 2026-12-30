use core::iter;
use std::collections::BTreeSet;
use std::path::Path;

use genco::lang::csharp;
use genco::quote;
use heck::{AsLowerCamelCase, AsUpperCamelCase};
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::names::{DOTNET_MEMBERS, Key, csharp_identifier};
use zirbana::reference::ProcessReference;
use zirbana::resource::message::Reference;

use super::messages::{Annotation, JSON, context, declarations, spelled};
use super::{documentation, file, literal, namespace, template};
use crate::access::Access;
use crate::descriptions::Calls;
use crate::errors::RenderError;
use crate::names::{pascal, unique_name, unique_names};
use crate::openapi::{
    Answer, AnswerContent, Body, Client, Description, Encoding, Event, EventData, Field, FieldContent, Location, Operation, Parameter, PathPart, Payload, RequestContent, Results, Status,
    StreamContent,
};
use crate::writer::Files;

// --- [VALUES] --------------------------------------------------------------------------

const RESERVED: [&str; 13] = [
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
    "System",
];

const TASK: &str = "System.Threading.Tasks.Task";

const STREAM: &str = "System.IO.Stream";

const OPTIONS: &str = "configure, cancellationToken";

// --- [TYPES] ---------------------------------------------------------------------------

struct Argument<'api> {
    name: String,
    annotation: Annotation,
    is_required: bool,
    description: Option<&'api str>,
}

impl Argument<'_> {
    fn declaration(&self) -> String {
        let Self { name, annotation, .. } = self;
        if self.is_required { format!("{annotation} {name}") } else { format!("{}? {name} = null", annotation.name) }
    }
}

enum Content {
    Json(Annotation),
    Text,
    Bytes,
}

impl Content {
    fn annotation(&self) -> String {
        match self {
            Self::Json(annotation) => annotation.to_string(),
            Self::Text => "string".to_owned(),
            Self::Bytes => "byte[]".to_owned(),
        }
    }

    fn reading(&self) -> String {
        match self {
            Self::Json(annotation) => format!("Json<{annotation}>({})", if annotation.is_nullable { "isNullable: true" } else { "" }),
            Self::Text => "Text".to_owned(),
            Self::Bytes => "Bytes".to_owned(),
        }
    }
}

// --- [UNIONS]

struct Member {
    annotation: String,
    name: &'static str,
    value: String,
}

struct Case<'api> {
    name: String,
    description: Option<&'api str>,
    pattern: Option<String>,
    members: Vec<Member>,
}

struct Union<'api> {
    name: String,
    summary: String,
    reading: &'static str,
    cases: Vec<Case<'api>>,
}

impl Union<'_> {
    fn render(&self) -> csharp::Tokens {
        let Self { name, summary, reading, cases } = self;
        let read = format!("{name} Read{reading}");
        let declared = cases.iter().map(|Case { name: case, description, members, .. }| {
            let members = members.iter().map(|Member { annotation, name, .. }| format!("{annotation} {name}")).join(", ");
            (description.map(|text| documentation("summary", text)), format!("public sealed record {case}({members}) : {name};"))
        });
        let arms = cases.iter().map(|Case { name, pattern, members, .. }| {
            let values = members.iter().map(|member| &member.value).join(", ");
            format!("{} => new {name}({values}),", pattern.as_deref().unwrap_or("_"))
        });
        let undocumented = cases.iter().all(|case| case.pattern.is_some()).then(|| "_ => throw answer.Undocumented(),".to_owned());
        quote! {
            $(documentation("summary", summary))
            public abstract record $name
            {
                private $name() { }
                $['\n']
                $(for (description, case) in declared => $(description)$['\r']$case$['\n'])
                internal static $read switch
                {
                    $(for arm in arms.chain(undocumented) => $arm$['\r'])
                };
            }
        }
    }
}

struct Reading<'api> {
    returns: String,
    steps: String,
    union: Option<Union<'api>>,
}

// --- [APIS]

struct Api<'app> {
    name: String,
    process: &'app ProcessReference,
    calls: Client<'app>,
    taken: BTreeSet<String>,
}

impl<'app> Api<'app> {
    fn new(key: &Key, process: &'app ProcessReference, description: &'app Description) -> Self {
        let name = AsUpperCamelCase(key.as_ref()).to_string();
        let own = ["Api", "Client", "Json"].map(|part| format!("{name}{part}"));
        let mut taken = RESERVED.map(str::to_owned).into_iter().chain(own).collect();
        let calls = Client::new(description, "", &mut taken);
        Self { name, process, calls, taken }
    }

    fn render(&self, access: &Access<'_>) -> csharp::Tokens {
        let Self { name, process: ProcessReference { app, process }, calls: Client { operations, types, .. }, taken } = self;
        let (client, json, mut taken) = (&format!("{name}Client"), &format!("{name}Json"), taken.clone());
        let names = unique_names([], operations.iter().map(|operation| pascal(&operation.name)));
        let (methods, unions): (Vec<_>, Vec<_>) = iter::zip(&names, *operations).map(|(name, operation)| self.method(&mut taken, name, operation)).unzip();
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
            $(documentation("summary", &format!("Operations of process `{process}` of app `{}`. A test can override each of them.", app.name())))
            public class $client : ApiClientBase
            {
                $(documentation("summary", &format!("Calls the process that `Resources.{name}` or a test fixture reads, on connections of its own.")))
                public $client(IProcessConnection connection) : base(connection, $json.Default) { }
                $['\n']
                $(documentation("summary", "Calls the `BaseAddress` of a client that the app owns, such as one of `IHttpClientFactory`."))
                public $client(HttpClient http) : base(http, $json.Default) { }
                $(for method in methods => $['\n']$method)
            }
            $(for union in unions.iter().flatten() => $['\n']$(union.render()))
            $['\n']
            $(declarations(types, json))
            $(context(types, json, &[JSON, "string"]))
        }
    }

    // --- [CALLS]

    fn method<'api>(&self, taken: &mut BTreeSet<String>, name: &str, operation: &'api Operation) -> (csharp::Tokens, Vec<Union<'api>>) {
        let Operation { description, is_deprecated, method, path, parameters, body, results, failures, .. } = operation;
        let arguments = self.arguments(operation);
        let (given, sent) = arguments.split_at(parameters.len());
        let failures = (!failures.is_empty()).then(|| {
            let summary = format!("Failures that the description of `{name}Async` states.");
            self.union(taken, &format!("{name}Failure"), summary, failures)
        });
        let Reading { returns, steps: reading, union } = self.reading(taken, name, results);

        let template = path.iter().map(|part| match part {
            PathPart::Text(text) => text.clone(),
            PathPart::Argument(argument) => format!("{{{argument}}}"),
        });
        let template = template.collect::<String>();
        let steps = iter::zip(parameters, given).map(|(parameter, argument)| parameter_step(parameter, argument));
        let steps = steps.chain(body.as_ref().map(|body| body_steps(body, sent)));
        let steps = steps.chain(operation.accepted().map(|media_types| format!(".Accept({})", literal(&media_types))));
        let steps = steps.chain(failures.as_ref().map(|failures| format!(".OnFailure({}.Read)", failures.name))).chain([reading]);
        let expression = iter::once(format!("Request({}, {})", literal(method.as_str()), literal(&template))).chain(steps).collect::<String>();

        let summary = description.as_deref().filter(|text| !text.trim().is_empty()).map_or_else(|| format!("Calls `{method} {template}`."), str::to_owned);
        let described = arguments.iter().filter_map(|argument| Some(documentation(&format!("param name=\"{}\"", argument.name.trim_start_matches('@')), argument.description?)));
        let refused = failures.as_ref().map(|failures| format!("/// <exception cref=\"ApiException{{TFailure}}\">Holds a <see cref=\"{}\"/>.</exception>", failures.name));
        let lines = iter::once(documentation("summary", &summary)).chain(described).chain(refused);
        let (required, optional): (Vec<_>, Vec<_>) = arguments.iter().partition(|argument| argument.is_required);
        let options = ["Action<HttpRequestMessage>? configure = null", "CancellationToken cancellationToken = default"].map(str::to_owned);
        let signature = iter::chain(required, optional).map(Argument::declaration).chain(options).join(", ");
        let method = quote! {
            $(for line in lines => $line$['\r'])
            $(if *is_deprecated => [System.Obsolete])
            public virtual $returns $(name)Async($signature) =>
                $expression;
        };
        (method, failures.into_iter().chain(union).collect())
    }

    fn arguments<'api>(&self, Operation { parameters, body, .. }: &'api Operation) -> Vec<Argument<'api>> {
        let given = parameters.iter().map(|parameter| (parameter.argument.as_str(), self.sent(&parameter.schema), parameter.is_required, parameter.description.as_deref()));
        let sent = body.iter().flat_map(|Body { description, is_required, payload }| {
            let whole = |annotation: Annotation| vec![("body", annotation, *is_required, description.as_deref())];
            let fields = |fields: &'api [Field], bytes: &str| {
                fields.iter().map(|field| (field.name.as_str(), self.field(field, bytes), *is_required && field.is_required, field.description.as_deref())).collect()
            };
            match &payload.content {
                RequestContent::Json(schema) => whole(self.sent(schema)),
                RequestContent::Text => whole(Annotation::new("string")),
                RequestContent::Bytes => whole(Annotation::new(STREAM)),
                RequestContent::Form(form) => fields(form, "string"),
                RequestContent::Multipart(form) => fields(form, "FilePart"),
            }
        });
        let stated = given.chain(sent).collect_vec();
        let names = unique_names(["cancellationToken", "configure"], stated.iter().map(|(word, ..)| AsLowerCamelCase(word).to_string()));
        let arguments = iter::zip(names, stated).map(|(name, (_, annotation, is_required, description))| Argument { name: csharp_identifier(name), annotation, is_required, description });
        arguments.collect()
    }

    // --- [ANSWERS]

    fn reading<'api>(&self, taken: &mut BTreeSet<String>, name: &str, results: &'api Results) -> Reading<'api> {
        match results {
            Results::Whole(answers) => match answers.iter().exactly_one() {
                Ok(Answer { status, payload, .. }) => {
                    let (returns, step) = match payload.as_ref().map(|payload| self.content(&payload.content)) {
                        None => (TASK.to_owned(), format!(".SendAsync({OPTIONS})")),
                        Some(Content::Bytes) => (format!("Task<{STREAM}>"), format!(".OpenAsync({OPTIONS})")),
                        Some(content) => (format!("Task<{}>", content.annotation()), format!(".ReadAsync(static answer => answer.{}, {OPTIONS})", content.reading())),
                    };
                    Reading { returns, steps: format!("{}{step}", success_step(*status)), union: None }
                }
                Err(_) => {
                    let union = self.union(taken, &format!("{name}Result"), format!("Results that the description of `{name}Async` states."), answers.iter());
                    Reading { returns: format!("Task<{}>", union.name), steps: format!(".ReadAsync({}.Read, {OPTIONS})", union.name), union: Some(union) }
                }
            },
            Results::Stream { status, payload: Payload { media_type, content } } => {
                let (item, step, read, union) = match content {
                    StreamContent::Lines(schema) => {
                        let line = Content::Json(self.received(schema));
                        (line.annotation(), "LinesAsync", format!("static line => line.{}", line.reading()), None)
                    }
                    StreamContent::Events(events) => match events.iter().exactly_one() {
                        Ok(Event { name: None, data }) => {
                            let data = self.data(data);
                            (format!("SseItem<{}>", data.annotation()), "EventsAsync", format!("static (_, data) => data.{}", data.reading()), None)
                        }
                        Ok(Event { name: Some(_), .. }) | Err(_) => {
                            let union = self.events(taken, name, events);
                            (format!("SseItem<{}>", union.name), "EventsAsync", format!("{}.Read", union.name), Some(union))
                        }
                    },
                };
                Reading { returns: format!("IAsyncEnumerable<{item}>"), steps: format!("{}.{step}({}, {read}, {OPTIONS})", success_step(*status), literal(media_type)), union }
            }
        }
    }

    fn union<'api>(&self, taken: &mut BTreeSet<String>, name: &str, summary: String, answers: impl IntoIterator<Item = &'api Answer>) -> Union<'api> {
        let name = unique_name(taken, name);
        let answers = answers.into_iter().sorted_by_key(|answer| answer.status).collect_vec();
        let names = self.case_names([name.as_str(), "Body", "Read", "Status"], answers.iter().map(|answer| answer.status.name()));
        let cases = iter::zip(names, answers).map(|(name, Answer { status, description, payload })| {
            let pattern = match status {
                Status::Code(code) => Some(code.as_str().to_owned()),
                Status::Class(class) => Some(format!(">= {class}00 and < {}00", class + 1)),
                Status::Default => None,
            };
            let status = (!matches!(status, Status::Code(_))).then(|| Member { annotation: "HttpStatusCode".to_owned(), name: "Status", value: "answer.Status".to_owned() });
            let body = payload.as_ref().map(|payload| {
                let content = self.content(&payload.content);
                Member { annotation: content.annotation(), name: "Body", value: format!("answer.{}", content.reading()) }
            });
            Case { name, description: description.as_deref().filter(|text| !text.trim().is_empty()), pattern, members: status.into_iter().chain(body).collect() }
        });
        Union { name, summary, reading: "(ApiAnswer answer) => (int)answer.Status", cases: cases.collect() }
    }

    fn events<'api>(&self, taken: &mut BTreeSet<String>, operation: &str, events: &'api NEVec<Event>) -> Union<'api> {
        const OTHERS: [&str; 2] = ["Default", "Unrecognized"];
        let name = unique_name(taken, &format!("{operation}Event"));
        let data = |data: &EventData| {
            let content = self.data(data);
            Member { annotation: content.annotation(), name: "Data", value: format!("data.{}", content.reading()) }
        };
        let named = events.iter().filter_map(|event| Some((event.name.as_deref()?, &event.data))).collect_vec();
        let names = self.case_names([name.as_str(), "Data", "Name", "Read"].into_iter().chain(OTHERS), named.iter().map(|(word, _)| pascal(word)));
        let cases = iter::zip(names, named).map(|(name, (word, content))| Case { name, description: None, pattern: Some(literal(word)), members: vec![data(content)] });

        let [default, unrecognized] = OTHERS;
        let (other, description, content) = match events.iter().find(|event| event.name.is_none()) {
            Some(event) => (default, "Event of any other name, whose data the description states.", &event.data),
            None => (unrecognized, "Event of a name that the description does not state.", &EventData::Text),
        };
        let members = vec![Member { annotation: "string".to_owned(), name: "Name", value: "name".to_owned() }, data(content)];
        let other = Case { name: other.to_owned(), description: Some(description), pattern: None, members };
        Union { name, summary: format!("Events that the description of `{operation}Async` states."), reading: "(string name, ApiContent data) => name", cases: cases.chain([other]).collect() }
    }

    fn content(&self, content: &AnswerContent) -> Content {
        match content {
            AnswerContent::Json(schema) => Content::Json(self.received(schema)),
            AnswerContent::Text => Content::Text,
            AnswerContent::Bytes => Content::Bytes,
        }
    }

    fn data(&self, data: &EventData) -> Content {
        match data {
            EventData::Json(schema) => Content::Json(self.received(schema)),
            EventData::Text => Content::Text,
        }
    }

    fn case_names<'word>(&self, taken: impl IntoIterator<Item = &'word str>, words: impl Iterator<Item = String>) -> Vec<String> {
        let words = words.map(|word| if self.calls.types.declarations.contains_key(&word) { format!("{word}Case") } else { word });
        unique_names(DOTNET_MEMBERS.iter().copied().chain(taken), words)
    }

    // --- [TYPES]

    fn field(&self, Field { is_repeated, content, .. }: &Field, bytes: &str) -> Annotation {
        let item = match content {
            FieldContent::Text(schema) | FieldContent::Json(schema) => self.sent(schema),
            FieldContent::Bytes => Annotation::new(bytes),
        };
        if *is_repeated { Annotation::new(&format!("IReadOnlyList<{item}>")) } else { item }
    }

    fn sent(&self, schema: &Reference) -> Annotation { spelled(&self.calls.types, self.calls.sent(schema)) }

    fn received(&self, schema: &Reference) -> Annotation { spelled(&self.calls.types, self.calls.received(schema)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(access: &Access<'_>, path: &Path) -> Files {
    let apis = access.clients.iter().filter_map(|client| if let Calls::OpenApi(description) = client.calls { Some((client.key, Api::new(client.key, client.process, description))) } else { None });
    let apis = apis.map(|(key, api)| (path.with_file_name(format!("{}Api.g.cs", api.name)), file(&access.heading(&format!("Client `{key}`")), &api.render(access)))).collect_vec();
    let runtime = (!apis.is_empty()).then(|| (path.to_owned(), file(&access.heading("Clients"), &quote!($(template(include_str!("Clients.cs"), access))))));
    let channels = access.clients.iter().any(|client| matches!(client.calls, Calls::Grpc(_)));
    let channels = channels.then(|| (path.with_file_name("Channels.g.cs"), file(&access.heading("Channels"), &quote!($(template(include_str!("Channels.cs"), access))))));

    let stubs = access.clients.iter().flat_map(|client| client.stubs.iter().map(move |(file, text)| (file, (client, text)))).into_group_map();
    let (stubs, redefined): (Vec<_>, Vec<_>) = stubs
        .into_iter()
        .sorted_by(|(file, _), (other, _)| file.cmp(other))
        .map(|(file, stated)| {
            let conflict = stated.iter().tuple_windows().find(|((_, text), (_, other))| text != other);
            conflict.map_or_else(
                || Ok((path.with_file_name(file), format!("// <auto-generated/>\n// {}\n{}", access.heading("gRPC client"), stated.iter().map(|(_, text)| text.as_str()).next().unwrap_or_default()))),
                |((client, _), (other, _))| Err(RenderError::Redefined { file: file.clone(), process: client.process.clone(), other: other.process.clone() }),
            )
        })
        .partition_result();
    NEVec::try_from_vec(redefined).map_or_else(|| Ok(runtime.into_iter().chain(channels).chain(apis).chain(stubs).collect()), Err)
}

// --- [STEPS]

fn parameter_step(Parameter { argument, name, location, encoding, .. }: &Parameter, Argument { name: value, .. }: &Argument<'_>) -> String {
    let (step, name, usual) = match location {
        Location::Path => ("Path", argument, Encoding::Delimited),
        Location::Query => ("Query", name, Encoding::Exploded),
        Location::Header => ("Header", name, Encoding::Delimited),
        Location::Cookie => ("Cookie", name, Encoding::Delimited),
    };
    let style = match encoding {
        Encoding::Delimited => "Delimited",
        Encoding::Exploded => "Exploded",
        Encoding::Verbatim => "Verbatim",
        Encoding::Json => "Json",
    };
    let style = (*encoding != usual).then(|| format!("ApiStyle.{style}"));
    format!(".{step}({})", [literal(name), value.clone()].into_iter().chain(style).join(", "))
}

fn body_steps(Body { is_required, payload: Payload { media_type, content }, .. }: &Body, sent: &[Argument<'_>]) -> String {
    let whole = |step: &str| sent.iter().map(|Argument { name, .. }| format!(".{step}({name}, {})", literal(media_type))).join("");
    let form = |start: &str, steps: Vec<String>| is_required.then(|| format!(".{start}()")).into_iter().chain(steps).collect();
    match content {
        RequestContent::Json(_) if !is_required => sent.iter().map(|Argument { name, .. }| format!(".Json({name}, {}, isOmitted: {name} is null)", literal(media_type))).join(""),
        RequestContent::Json(_) => whole("Json"),
        RequestContent::Text => whole("Text"),
        RequestContent::Bytes => whole("Bytes"),
        RequestContent::Form(fields) => form("Form", iter::zip(fields, sent).map(|(field, argument)| field_step("Field", field, argument)).collect()),
        RequestContent::Multipart(fields) => {
            let steps = iter::zip(fields, sent).map(|(field, argument)| field_step(if field.content == FieldContent::Bytes { "File" } else { "Part" }, field, argument));
            form("Multipart", steps.collect())
        }
    }
}

fn field_step(step: &str, Field { name, is_repeated, media_type, content, .. }: &Field, Argument { name: value, .. }: &Argument<'_>) -> String {
    let style = matches!(content, FieldContent::Json(_)).then(|| "ApiStyle.Json".to_owned());
    let media_type = media_type.as_deref().filter(|_| step != "Field").map(|media_type| format!("mediaType: {}", literal(media_type)));
    format!(".{step}{}({})", if *is_repeated { "s" } else { "" }, [literal(name), value.clone()].into_iter().chain(style).chain(media_type).join(", "))
}

fn success_step(status: Status) -> String { if let Status::Code(code) = status { format!(".Success({})", code.as_str()) } else { String::new() } }
