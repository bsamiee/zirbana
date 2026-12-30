use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use http::Method;
use itertools::Itertools;
use nonempty_collections::NEVec;
use strum::VariantArray;
use zirbana::resource::message::Scalar;
use zirbana_resources::Module;

use super::messages::{annotated, declarations, documentation};
use super::{file, identifier};
use crate::access::{Access, Client, Library};
use crate::descriptions::Calls;
use crate::errors::RenderError;
use crate::messages::{self, Type};
use crate::names::{pascal, unique_name, unique_names};
use crate::openapi::{
    self, Answer, AnswerContent, Body, Description, Encoding, Event, EventData, Field, FieldContent, Location, Operation, Parameter, PathPart, Payload, RequestContent, Results, Status, StreamContent,
};
use crate::protobuf::ProtoError;
use crate::writer::Files;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RELEASES: [(&str, [u64; 2]); 5] = [("prost", [0, 14]), ("prost-types", [0, 14]), ("reqwest", [0, 13]), ("tonic", [0, 14]), ("tonic-prost", [0, 14])];

const LIBRARY: Dependency = Dependency { name: "zirbana-resources", features: &["clients"] };

const WELL_KNOWN_TYPES: Dependency = Dependency { name: "prost-types", features: &[] };

const RESERVED: [&str; 11] = ["Box", "Client", "Err", "None", "Ok", "Option", "Result", "Self", "Some", "String", "Vec"];

const SUCCESSES: &str = "200..=299";

const FAILURES: &str = "300..=599";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DEPENDENCIES]

#[derive(Debug, Clone, Copy)]
struct Dependency {
    name: &'static str,
    features: &'static [&'static str],
}

impl Dependency {
    fn is_met(&self, features: &BTreeSet<String>) -> bool {
        let Self { name, features: accepted } = self;
        if accepted.is_empty() { features.contains(*name) } else { accepted.iter().any(|feature| features.contains(&format!("{name}/{feature}"))) }
    }
}

impl fmt::Display for Dependency {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "`{}`", self.name)?;
        RELEASES.iter().filter(|(name, _)| *name == self.name).try_for_each(|(_, release)| write!(formatter, " {}", release.iter().format(".")))?;
        self.features.first().map_or(Ok(()), |feature| write!(formatter, " with its feature `{feature}`"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display, strum::IntoStaticStr, strum::VariantArray)]
#[strum(serialize_all = "snake_case", const_into_str)]
enum Runtime {
    Authority,
    Grpc,
    Http,
    Items,
    Uploads,
}

impl Runtime {
    const fn source(self) -> &'static str {
        match self {
            Self::Authority => include_str!("clients/authority.rs"),
            Self::Grpc => include_str!("clients/grpc.rs"),
            Self::Http => include_str!("clients/http.rs"),
            Self::Items => include_str!("clients/items.rs"),
            Self::Uploads => include_str!("clients/uploads.rs"),
        }
    }

    const fn dependencies(self) -> &'static [Dependency] {
        match self {
            Self::Authority => &[],
            Self::Grpc => &[
                Dependency { name: "prost", features: &["derive", "default"] },
                Dependency { name: "tonic", features: &["channel", "transport", "default"] },
                Dependency { name: "tonic", features: &["codegen", "default"] },
                Dependency { name: "tonic", features: &["tls-ring", "tls-aws-lc"] },
                Dependency { name: "tonic", features: &["tls-native-roots", "tls-webpki-roots"] },
                Dependency { name: "tonic-prost", features: &[] },
            ],
            Self::Http => &[
                Dependency {
                    name: "reqwest",
                    features: &["rustls", "default", "default-tls", "native-tls", "native-tls-no-alpn", "native-tls-vendored", "native-tls-vendored-no-alpn", "rustls-no-provider"],
                },
                Dependency { name: "serde", features: &["derive"] },
                Dependency { name: "serde_json", features: &[] },
            ],
            Self::Items => &[Dependency { name: "futures-core", features: &[] }],
            Self::Uploads => &[Dependency { name: "reqwest", features: &["multipart"] }],
        }
    }

    const fn content(self) -> &'static str {
        match self {
            Self::Authority => "Certificate authorities of clients",
            Self::Grpc => "Endpoints of gRPC clients",
            Self::Http => "Requests and answers of clients",
            Self::Items => "Streamed answers of clients",
            Self::Uploads => "Uploads of clients",
        }
    }
}

// --- [MODULES]

struct ClientModule {
    name: String,
    runtimes: BTreeSet<Runtime>,
    text: String,
}

impl ClientModule {
    fn new(name: String, client: &Client<'_>, access: &Access<'_>) -> Result<Self, NEVec<RenderError>> {
        let process = client.process;
        let (runtimes, others, text) = match client.calls {
            Calls::OpenApi(description) => {
                let lacks = description.omissions.iter().filter(|omission| omission.operation.is_some()).map(|omission| vec![line(&omission.to_string())]);
                let (runtimes, text) = OpenApi::new(description).render(&paragraphs("", iter::chain([vec![format!("Client of `{process}`.")]], lacks)));
                (runtimes, (access.library == Library::Referenced).then_some(LIBRARY), text)
            }
            Calls::Grpc(protos) => {
                let modules = protos.modules().map_err(|error| NEVec::new(RenderError::Stubs { process: process.clone(), reason: reason(&error) }))?;
                let uses_well_known_types = modules.values().any(|text| text.contains("::prost_types::"));
                (BTreeSet::from([Runtime::Authority, Runtime::Grpc]), uses_well_known_types.then_some(WELL_KNOWN_TYPES), nested(&modules))
            }
        };
        let needed = runtimes.iter().flat_map(|runtime| runtime.dependencies()).copied().chain(others);
        let missing = needed.filter(|dependency| !dependency.is_met(access.features)).map(|dependency| RenderError::MissingDependency { process: process.clone(), dependency: dependency.to_string() });
        NEVec::try_from_vec(missing.collect()).map_or(Ok(Self { name, runtimes, text }), Err)
    }
}

// --- [CALLS]

struct Argument<'api> {
    name: String,
    annotation: String,
    description: Option<&'api str>,
}

#[derive(Default)]
struct Call<'api> {
    arguments: Vec<Argument<'api>>,
    steps: Vec<String>,
}

struct Case<'api> {
    answer: &'api Answer,
    contents: Vec<(String, String)>,
}

struct OpenApi<'api> {
    client: openapi::Client<'api>,
    taken: BTreeSet<String>,
    runtimes: BTreeSet<Runtime>,
    types: Vec<String>,
}

impl<'api> OpenApi<'api> {
    fn new(description: &'api Description) -> Self {
        let mut taken = RESERVED.map(str::to_owned).into();
        let client = openapi::Client::new(description, "", &mut taken);
        Self { client, taken, runtimes: BTreeSet::from([Runtime::Authority, Runtime::Http]), types: Vec::new() }
    }

    fn render(mut self, documentation: &str) -> (BTreeSet<Runtime>, String) {
        let operations = self.client.operations;
        let names = unique_names(["new", "with_headers", "with_http"], operations.iter().map(|operation| identifier(&operation.name)));
        let methods = iter::zip(operations, names).map(|(operation, name)| self.method(operation, &name)).collect_vec();
        let declared = declarations(&self.client.types, []);
        let types = self.types.iter().cloned().chain([declared]).filter(|text| !text.is_empty()).join("\n");
        let text = format!(
            "use super::http;

{documentation}#[derive(Debug, Clone)]
pub struct Client(http::Connection);

impl Client {{
    pub fn new(process: &super::Process) -> std::io::Result<Self> {{ http::Connection::new(process).map(Self) }}

    /// Client over your own `reqwest::Client`, which decides about trust, redirects and time limits.
    pub fn with_http(http: reqwest::Client, process: &super::Process) -> Self {{ Self(http::Connection::with_http(http, process)) }}

    /// This client with headers for each of its calls, such as `Authorization`.
    pub fn with_headers(&self, headers: reqwest::header::HeaderMap) -> Self {{ Self(self.0.with_headers(headers)) }}

{}}}

{types}",
            methods.join("\n")
        );
        (self.runtimes, text)
    }

    fn method(&mut self, operation: &'api Operation, name: &str) -> String {
        let title = pascal(&operation.name);
        let (placed, named): (Vec<_>, Vec<_>) = operation.parameters.iter().partition(|parameter| parameter.location == Location::Path);
        let calls = [self.placed(&operation.path, &placed), self.named(name, &title, &named), operation.body.as_ref().map_or_default(|body| self.body(name, &title, body))];
        let (result, results) = self.results(name, &title, &operation.results);
        let failure = self.failures(name, &title, &operation.failures);

        let described = calls.iter().flat_map(|call| &call.arguments).filter_map(|argument| Some(format!("- `{}`: {}", argument.name, line(argument.description?))));
        let docs = paragraphs("    ", [operation.description.as_deref().map(line).into_iter().collect(), described.collect_vec()]);
        let deprecated = if operation.is_deprecated { "    #[deprecated]\n" } else { "" };
        let arguments = iter::once("&self".to_owned()).chain(calls.iter().flat_map(|call| &call.arguments).map(|argument| format!("{}: {}", argument.name, argument.annotation))).join(", ");
        let returned = iter::once(result.as_str()).chain(failure.iter().map(|(name, _)| name.as_str())).join(", ");

        let path = operation.path.iter().map(|part| match part {
            PathPart::Text(text) => text.clone(),
            PathPart::Argument(argument) => format!("{{{argument}}}"),
        });
        let request = format!(".request({}, {:?})", method(&operation.method), path.collect::<String>());
        let accept = operation.accepted().map(|accepted| format!(".accept({accepted:?})"));
        let send = format!(".send::<{}>()", failure.as_ref().map_or("!", |(name, _)| name.as_str()));
        let steps = iter::once(request).chain(calls.into_iter().flat_map(|call| call.steps)).chain(accept).chain([send]).map(|step| format!("\n            {step}")).join("");
        let arms = results.into_iter().chain(failure.into_iter().flat_map(|(_, arms)| arms)).map(|(pattern, value)| format!("            {pattern} => {value},\n")).join("");
        format!(
            "{docs}{deprecated}    pub async fn {name}({arguments}) -> super::Result<{returned}> {{
        let reply = self.0{steps}
            .await?;
        match reply.status().as_u16() {{
{arms}            _ => Err(reply.unexpected().await),
        }}
    }}
"
        )
    }

    // --- [PARAMETERS]

    fn placed(&self, path: &[PathPart], parameters: &[&'api Parameter]) -> Call<'api> {
        let places = path.iter().filter_map(|part| if let PathPart::Argument(argument) = part { Some(argument) } else { None });
        let ordered = places.unique().filter_map(|argument| parameters.iter().find(|parameter| parameter.argument == *argument)).collect_vec();
        let names = unique_names(["body", "form", "parameters"], ordered.iter().map(|parameter| identifier(&parameter.argument)));
        let steps = iter::zip(&ordered, &names).map(|(Parameter { argument, encoding, .. }, name)| step(Location::Path, argument, *encoding, name)).collect();
        let arguments = iter::zip(&ordered, names).map(|(parameter, name)| {
            let annotation = self.borrowed(self.client.sent(&parameter.schema), "&");
            Argument { name, annotation, description: parameter.description.as_deref() }
        });
        Call { arguments: arguments.collect(), steps }
    }

    fn named(&mut self, operation: &str, title: &str, parameters: &[&'api Parameter]) -> Call<'api> {
        let members = unique_names([], parameters.iter().map(|parameter| identifier(&parameter.argument)));
        let fields = iter::zip(parameters, &members).map(|(parameter, member)| {
            let annotation = self.client.sent(&parameter.schema);
            let annotation = match self.resolved(annotation) {
                _ if parameter.is_required => self.borrowed(annotation, "&'a "),
                value => self.optional(value, parameter.encoding != Encoding::Json),
            };
            (parameter.description.as_deref(), member.as_str(), annotation)
        });
        let fields = fields.collect_vec();
        let steps = iter::zip(parameters, &members).map(|(Parameter { location, encoding, name, .. }, member)| step(*location, name, *encoding, &format!("parameters.{member}"))).collect_vec();
        let is_optional = parameters.iter().all(|parameter| !parameter.is_required);
        let arguments = (!fields.is_empty()).then(|| {
            let (declaration, annotation) = structure(&unique_name(&mut self.taken, title), &format!("Parameters of `{operation}`."), &fields, true, is_optional);
            self.types.push(declaration);
            Argument { name: "parameters".to_owned(), annotation, description: None }
        });
        Call { arguments: arguments.into_iter().collect(), steps }
    }

    // --- [BODIES]

    fn body(&mut self, operation: &str, title: &str, Body { description, is_required, payload: Payload { media_type, content } }: &'api Body) -> Call<'api> {
        let (name, annotation, step) = match content {
            RequestContent::Json(schema) => ("body", self.borrowed(self.client.sent(schema), "&"), format!(".json({media_type:?}, &body)")),
            RequestContent::Text if media_type.contains(';') => ("body", "&str".to_owned(), format!(".body({media_type:?}, body.to_owned())")),
            RequestContent::Text => ("body", "&str".to_owned(), format!(".body({:?}, body.to_owned())", format!("{media_type}; charset=utf-8"))),
            RequestContent::Bytes => ("body", "reqwest::Body".to_owned(), format!(".body({media_type:?}, body)")),
            RequestContent::Form(fields) => {
                let (annotation, members) = self.form(operation, title, fields, ["&'a [u8]", "&'a [&'a [u8]]"]);
                let steps = iter::zip(fields, members).map(|(field, member)| {
                    let (step, values) = values(field, &member);
                    format!(".{step}({:?}, {values})", field.name)
                });
                ("form", annotation, format!(".form(|fields| fields{})", steps.format("?")))
            }
            RequestContent::Multipart(fields) => {
                self.runtimes.insert(Runtime::Uploads);
                let (annotation, members) = self.form(operation, title, fields, ["reqwest::multipart::Part", "Vec<reqwest::multipart::Part>"]);
                let steps = iter::zip(fields, members).map(|(field, member)| {
                    let (step, values) = values(field, &member);
                    let media_type = field.media_type.as_deref().or(matches!(field.content, FieldContent::Json(_)).then_some("application/json"));
                    format!(".{step}({:?}, {media_type:?}, {values})", field.name)
                });
                ("form", annotation, format!(".multipart(|upload| upload{})", steps.format("?")))
            }
        };
        let (annotation, step) = if *is_required { (annotation, format!("{step}?")) } else { (format!("Option<{annotation}>"), format!(".optional({name}, |request, {name}| request{step})?")) };
        Call { arguments: vec![Argument { name: name.to_owned(), annotation, description: description.as_deref() }], steps: vec![step] }
    }

    fn form(&mut self, operation: &str, title: &str, fields: &[Field], [content, contents]: [&str; 2]) -> (String, Vec<String>) {
        let members = unique_names([], fields.iter().map(|field| identifier(&field.name)));
        let annotations = fields.iter().map(|Field { is_required, is_repeated, content: form, .. }| match form {
            FieldContent::Text(schema) | FieldContent::Json(schema) => {
                let annotation = self.client.sent(schema);
                match self.resolved(annotation) {
                    _ if *is_repeated => format!("&'a [{}]", annotated(annotation)),
                    _ if *is_required => self.borrowed(annotation, "&'a "),
                    value => self.optional(value, false),
                }
            }
            FieldContent::Bytes if *is_repeated => contents.to_owned(),
            FieldContent::Bytes if *is_required => content.to_owned(),
            FieldContent::Bytes => format!("Option<{content}>"),
        });
        let described = iter::zip(iter::zip(fields, &members), annotations).map(|((field, member), annotation)| (field.description.as_deref(), member.as_str(), annotation)).collect_vec();
        let is_copied = content.starts_with('&') || fields.iter().all(|field| field.content != FieldContent::Bytes);
        let is_optional = fields.iter().all(|field| !field.is_required || field.is_repeated);
        let (declaration, annotation) = structure(&unique_name(&mut self.taken, &format!("{title}Form")), &format!("Form that `{operation}` sends."), &described, is_copied, is_optional);
        self.types.push(declaration);
        (annotation, members)
    }

    // --- [ANNOTATIONS]

    fn resolved<'types>(&'types self, annotation: &'types Type) -> &'types Type {
        match annotation {
            Type::Named(name) if !self.client.types.is_recursive(name) => self.client.types.target(name).map_or(annotation, |target| self.resolved(target)),
            annotation => annotation,
        }
    }

    fn borrowed(&self, annotation: &Type, reference: &str) -> String {
        match self.resolved(annotation) {
            Type::Scalar(Scalar::String) => format!("{reference}str"),
            annotation @ (Type::Scalar(_) | Type::Constants(_) | Type::Word { .. }) => annotated(annotation),
            Type::Nullable(value) => format!("Option<{}>", self.borrowed(value, reference)),
            Type::List(item) => format!("{reference}[{}]", annotated(item)),
            Type::Named(name) if self.is_copied(name) => name.clone(),
            annotation @ (Type::Any | Type::Map { .. } | Type::Tuple { .. } | Type::Named(_)) => format!("{reference}{}", annotated(annotation)),
        }
    }

    fn optional(&self, value: &Type, is_absent_when_empty: bool) -> String {
        match value {
            Type::Nullable(value) => self.optional(self.resolved(value), is_absent_when_empty),
            Type::List(_) if is_absent_when_empty => self.borrowed(value, "&'a "),
            value => format!("Option<{}>", self.borrowed(value, "&'a ")),
        }
    }

    fn is_copied(&self, name: &str) -> bool { self.client.types.declarations.get(name).is_some_and(|declaration| matches!(declaration.body, messages::Body::Words { is_open: false, .. })) }

    // --- [ANSWERS]

    fn results(&mut self, operation: &str, title: &str, results: &'api Results) -> (String, Vec<(String, String)>) {
        let (status, annotation, value) = match results {
            Results::Whole(answers) if answers.len().get() == 1 => {
                let Answer { status, payload, .. } = answers.first();
                let (annotation, value) = match payload.as_ref().map(|payload| &payload.content) {
                    Some(AnswerContent::Json(schema)) => (annotated(self.client.received(schema)), "reply.json().await"),
                    Some(AnswerContent::Text) => ("String".to_owned(), "reply.text().await"),
                    Some(AnswerContent::Bytes) => ("reqwest::Response".to_owned(), "Ok(reply.into_response())"),
                    None => ("()".to_owned(), "Ok(())"),
                };
                (*status, annotation, value.to_owned())
            }
            Results::Whole(answers) => {
                let cases = answers.iter().map(|answer| {
                    let status = (!matches!(answer.status, Status::Code(_))).then(|| ("reqwest::StatusCode".to_owned(), "reply.status()".to_owned()));
                    Case { answer, contents: status.into_iter().chain(self.content(answer)).collect() }
                });
                let cases = cases.collect_vec();
                let (name, cases) = self.answers(&format!("{title}Answer"), &format!("Answers of `{operation}`."), cases);
                return (name, cases.into_iter().map(|(status, case)| (pattern(status, SUCCESSES), format!("Ok({case})"))).collect());
            }
            Results::Stream { status, payload: Payload { media_type, content } } => {
                self.runtimes.insert(Runtime::Items);
                let (item, read) = match content {
                    StreamContent::Lines(schema) => (annotated(self.client.received(schema)), format!("lines({media_type:?})")),
                    StreamContent::Events(events) => {
                        let (data, read) = self.events(operation, title, events);
                        (format!("super::Event<{data}>"), format!("events({read})"))
                    }
                };
                (*status, format!("super::Items<{item}>"), format!("reply.{read}.await"))
            }
        };
        (annotation, vec![(pattern(status, SUCCESSES), value)])
    }

    fn failures(&mut self, operation: &str, title: &str, failures: &'api [Answer]) -> Option<(String, Vec<(String, String)>)> {
        let cases = failures.iter().map(|answer| Case { answer, contents: self.content(answer).into_iter().collect() }).collect_vec();
        (!cases.is_empty()).then(|| {
            let (name, cases) = self.answers(&format!("{title}Error"), &format!("Failures that the description of `{operation}` names."), cases);
            let arms = cases.into_iter().map(|(status, case)| (pattern(status, FAILURES), format!("Err(super::CallError::Documented(reply.status(), {case}))")));
            (name, arms.collect())
        })
    }

    fn content(&self, answer: &Answer) -> Option<(String, String)> {
        let (annotation, read) = match &answer.payload.as_ref()?.content {
            AnswerContent::Json(schema) => (annotated(self.client.received(schema)), "json"),
            AnswerContent::Text => ("String".to_owned(), "text"),
            AnswerContent::Bytes => ("Vec<u8>".to_owned(), "bytes"),
        };
        Some((annotation, format!("reply.{read}().await?")))
    }

    fn answers(&mut self, name: &str, title: &str, cases: Vec<Case<'_>>) -> (String, Vec<(Status, String)>) {
        let name = unique_name(&mut self.taken, name);
        let cases = cases.into_iter().sorted_by_key(|case| case.answer.status).collect_vec();
        let variants = unique_names(["Self"], cases.iter().map(|case| pascal(&case.answer.status.name())));
        let declared = iter::zip(&cases, &variants).map(|(Case { answer, contents }, variant)| {
            let description = answer.description.as_deref().map(line).filter(|text| !text.is_empty());
            format!("{}    {variant}{},\n", documentation("    ", description.as_deref()), parenthesized(contents.iter().map(|(annotation, _)| annotation)))
        });
        self.types.push(format!("/// {title}\n#[derive(Debug, Clone, PartialEq)]\npub enum {name} {{\n{}}}\n", declared.format("")));
        let read =
            iter::zip(&cases, &variants).map(|(Case { answer, contents }, variant)| (answer.status, format!("{name}::{variant}{}", parenthesized(contents.iter().map(|(_, value)| value))))).collect();
        (name, read)
    }

    // --- [EVENTS]

    fn events(&mut self, operation: &str, title: &str, events: &NEVec<Event>) -> (String, String) {
        let annotation = |data: &EventData| if let EventData::Json(schema) = data { annotated(self.client.received(schema)) } else { "String".to_owned() };
        let events = events.iter().collect_vec();
        if let [Event { name: None, data }] = events.as_slice() {
            let read = if *data == EventData::Text { "Ok(data.to_owned())" } else { "serde_json::from_str(data)" };
            return (annotation(data), format!("|_, data| {read}"));
        }
        let (named, unnamed): (Vec<_>, Vec<_>) = events.into_iter().partition(|event| event.name.is_some());
        let (other, other_data) = unnamed.first().map_or(("Unrecognized", &EventData::Text), |event| ("Message", &event.data));
        let variants = unique_names(["Self", other], named.iter().map(|event| pascal(event.name.as_deref().unwrap_or_default())));
        let cases = iter::zip(named, variants).map(|(event, variant)| (format!("{:?}", event.name.as_deref().unwrap_or_default()), variant, &event.data));
        let cases = cases.chain([("_".to_owned(), other.to_owned(), other_data)]).collect_vec();
        let declared = cases.iter().map(|(_, variant, data)| format!("    {variant}({}),\n", annotation(data))).join("");
        let mut read = cases.iter().map(|(pattern, variant, data)| match data {
            EventData::Json(_) => format!("            {pattern} => serde_json::from_str(data).map(Self::{variant}),\n"),
            EventData::Text => format!("            {pattern} => Ok(Self::{variant}(data.to_owned())),\n"),
        });
        let read = read.join("");
        let name = unique_name(&mut self.taken, &format!("{title}Event"));
        self.types.push(format!(
            "/// Events of `{operation}` by their name.
#[derive(Debug, Clone, PartialEq)]
pub enum {name} {{
{declared}}}

impl {name} {{
    fn read(event: &str, data: &str) -> serde_json::Result<Self> {{
        match event {{
{read}        }}
    }}
}}
"
        ));
        let read = format!("{name}::read");
        (name, read)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(path: &Path, access: &Access<'_>) -> Files {
    let names = unique_names(Runtime::VARIANTS.iter().map(Runtime::into_str), access.clients.iter().map(|client| identifier(client.key.as_ref())));
    let (modules, refused): (Vec<_>, Vec<_>) = iter::zip(names, &access.clients).map(|(name, client)| ClientModule::new(name, client, access)).partition_result();
    NEVec::try_from_vec(refused.into_iter().flatten().collect()).map_or(Ok(()), Err)?;

    let runtimes = modules.iter().flat_map(|module| &module.runtimes).copied().collect::<BTreeSet<_>>();
    let folder = path.with_extension("");
    let beside = |module: &str| folder.join(module.trim_start_matches("r#")).with_extension("rs");
    let runtime = runtimes.iter().map(|runtime| (beside(runtime.into_str()), file(access, runtime.content(), runtime.source())));
    let clients = modules.iter().map(|module| (beside(&module.name), file(access, "Client", &module.text)));
    let entry = (path.to_owned(), file(access, "Clients", &entry(&runtimes, &modules, access.library)));
    Ok(iter::once(entry).chain(runtime).chain(clients).collect::<Vec<(PathBuf, String)>>())
}

fn entry(runtimes: &BTreeSet<Runtime>, modules: &[ClientModule], library: Library) -> String {
    let internal = runtimes.iter().map(|runtime| if *runtime == Runtime::Grpc { format!("pub mod {runtime};\n") } else { format!("mod {runtime};\n") });
    let modules = internal.chain(modules.iter().map(|module| format!("pub mod {};\n", module.name))).join("");
    let items = if runtimes.contains(&Runtime::Items) { "pub use items::Items;\n" } else { "" };
    let shared = match library {
        _ if !runtimes.contains(&Runtime::Http) => String::new(),
        Library::Embedded => format!("\n{}", Module::Clients.source()),
        Library::Referenced => "pub use zirbana_resources::clients::{Answer, CallError, Cause, Event, Result};\n".to_owned(),
    };
    format!("{modules}\nuse super::Process;\n{items}{shared}")
}

// --- [GRPC]

fn nested(modules: &BTreeMap<Vec<String>, String>) -> String {
    let own = modules.get::<[String]>(&[]).into_iter().cloned();
    let below = modules.iter().filter_map(|(path, text)| path.split_first().map(|(first, rest)| (first, (rest.to_vec(), text.clone())))).into_grouping_map().collect::<BTreeMap<_, _>>();
    let below = below.into_iter().sorted_by(|(name, _), (other, _)| name.cmp(other)).map(|(name, modules)| format!("pub mod {name} {{\n{}}}\n", nested(&modules)));
    own.chain(below).join("\n")
}

fn reason(error: &ProtoError) -> String { iter::successors(Some(error as &dyn core::error::Error), |error| error.source()).join(": ") }

// --- [REQUESTS]

fn method(method: &Method) -> String {
    const CONSTANTS: [Method; 9] = [Method::GET, Method::POST, Method::PUT, Method::DELETE, Method::HEAD, Method::OPTIONS, Method::CONNECT, Method::PATCH, Method::TRACE];
    if CONSTANTS.contains(method) { format!("reqwest::Method::{method}") } else { format!("reqwest::Method::from_bytes(b{:?}).map_err(super::Cause::from)?", method.as_str()) }
}

fn step(location: Location, name: &str, encoding: Encoding, value: &str) -> String {
    let location = match location {
        Location::Path => "path",
        Location::Query => "query",
        Location::Header => "header",
        Location::Cookie => "cookie",
    };
    let (style, value) = match encoding {
        Encoding::Delimited => ("Delimited", format!("&{value}")),
        Encoding::Exploded => ("Exploded", format!("&{value}")),
        Encoding::Verbatim => ("Verbatim", format!("&{value}")),
        Encoding::Json => ("Delimited", format!("&http::Json(&{value})")),
    };
    format!(".{location}({name:?}, http::Style::{style}, {value})?")
}

fn values(Field { content, is_required, is_repeated, .. }: &Field, member: &str) -> (&'static str, String) {
    match (content, is_repeated) {
        (FieldContent::Text(_), true) => ("field", format!("form.{member}")),
        (FieldContent::Text(_), false) => ("field", format!("[&form.{member}]")),
        (FieldContent::Json(_), true) => ("field", format!("form.{member}.iter().map(http::Json)")),
        (FieldContent::Json(_), false) => ("field", format!("[http::Json(&form.{member})]")),
        (FieldContent::Bytes, false) if *is_required => ("file", format!("[form.{member}]")),
        (FieldContent::Bytes, _) => ("file", format!("form.{member}")),
    }
}

// --- [DECLARATIONS]

fn structure(name: &str, title: &str, fields: &[(Option<&str>, &str, String)], is_copied: bool, is_optional: bool) -> (String, String) {
    let is_borrowing = fields.iter().any(|(.., annotation)| annotation.contains("&'a "));
    let traits = iter::once("Debug").chain(is_copied.then_some(["Clone", "Copy"]).into_iter().flatten()).chain(is_optional.then_some("Default"));
    let members = fields.iter().map(|(description, member, annotation)| format!("{}    pub {member}: {annotation},\n", documentation("    ", description.map(line).as_deref())));
    let declaration = format!("/// {title}\n#[derive({})]\npub struct {name}{} {{\n{}}}\n", traits.format(", "), if is_borrowing { "<'a>" } else { "" }, members.format(""));
    (declaration, if is_borrowing { format!("{name}<'_>") } else { name.to_owned() })
}

fn parenthesized<'part>(mut parts: impl Iterator<Item = &'part String>) -> String {
    let parts = parts.join(", ");
    if parts.is_empty() { parts } else { format!("({parts})") }
}

fn pattern(status: Status, others: &str) -> String {
    match status {
        Status::Code(code) => code.as_str().to_owned(),
        Status::Class(class) => format!("{class}00..={class}99"),
        Status::Default => others.to_owned(),
    }
}

// --- [TEXT]

fn paragraphs(indentation: &str, paragraphs: impl IntoIterator<Item = Vec<String>>) -> String {
    let stated = paragraphs.into_iter().map(|lines| lines.iter().filter(|line| !line.is_empty()).map(|line| documentation(indentation, Some(line))).collect::<String>());
    stated.filter(|text| !text.is_empty()).join(&format!("{indentation}///\n"))
}

fn line(text: &str) -> String { text.split_whitespace().join(" ") }
