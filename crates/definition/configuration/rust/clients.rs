use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use heck::AsUpperCamelCase;
use itertools::Itertools;
use validated::Validated;
use zirbana::resource::message::Scalar;
use zirbana_bindings::rust::{self, declarations, documentation, identifier};
use zirbana_bindings::types::{self, Shape, Type};
use zirbana_bindings::{pascal, unique_names};

use super::{constant, file};
use crate::access::{Access, Client, Library};
use crate::descriptions::Calls;
use crate::errors::RenderError;
use crate::openapi::{self, Body, Case, Content, Description, Encoding, Field, FormEncoding, Items, Key, Location, Operation, Parameter, RequestContent, Results, Status};
use crate::reader::Files;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Runtime {
    module: &'static str,
    source: &'static str,
    dependencies: &'static [Dependency],
}

struct ClientModule {
    name: String,
    runtimes: BTreeSet<Runtime>,
    text: String,
}

impl ClientModule {
    fn new(name: String, client: &Client<'_>, access: &Access<'_>) -> Validated<Self, RenderError> {
        const LIBRARY: Dependency = Dependency { name: "zirbana-resources", features: &["clients"] };
        const WELL_KNOWN_TYPES: Dependency = Dependency { name: "prost-types", features: &[] };
        let process = client.process;
        let resource = access.entries.iter().find(|entry| entry.key == client.key).map_or_default(constant);
        let (runtimes, others, text) = match client.calls {
            Calls::OpenApi(description) => {
                let (runtimes, text) = OpenApi::new(description).render(&description.operations, &documentation("", Some(&description.heading(process))), &resource);
                (runtimes, (access.library == Library::Referenced).then_some(LIBRARY), text)
            }
            Calls::Grpc(protos) => {
                let modules = match protos.modules() {
                    Ok(modules) => modules,
                    Err(error) => return Validated::fail(RenderError::Stubs { process: process.clone(), reason: error.to_string() }),
                };
                let uses_well_known_types = modules.values().any(|text| text.contains("::prost_types::"));
                let text = format!(
                    "/// Channel to the process that the app reads, which connects with the first call.
pub fn connect() -> std::io::Result<tonic::transport::Channel> {{
    let process = super::super::{resource}.read().map_err(std::io::Error::other)?;
    super::grpc::endpoint(&process).map(|endpoint| endpoint.connect_lazy())
}}

{}",
                    nested(&modules)
                );
                (BTreeSet::from([AUTHORITY, GRPC]), uses_well_known_types.then_some(WELL_KNOWN_TYPES), text)
            }
        };
        let needed = runtimes.iter().flat_map(|runtime| runtime.dependencies).copied().chain(others);
        let missing = needed.filter(|dependency| !dependency.is_met(access.features));
        let missing = missing.map(|dependency| Err(RenderError::MissingDependency { process: process.clone(), dependency: dependency.to_string() }));
        missing.collect::<Validated<(), _>>().map(|()| Self { name, runtimes, text })
    }
}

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

struct Statuses {
    others: &'static str,
    held: Option<(&'static str, &'static str)>,
}

struct OpenApi {
    client: openapi::Client,
    runtimes: BTreeSet<Runtime>,
    types: Vec<String>,
}

impl OpenApi {
    fn new(description: &Description) -> Self {
        const RESERVED: [&str; 11] = ["Box", "Client", "Err", "None", "Ok", "Option", "Result", "Self", "Some", "String", "Vec"];
        Self { client: openapi::Client::new(description, RESERVED), runtimes: BTreeSet::from([AUTHORITY, HTTP]), types: Vec::new() }
    }

    // --- [CALLS]

    fn render(mut self, operations: &[Operation], documentation: &str, resource: &str) -> (BTreeSet<Runtime>, String) {
        let names = unique_names(["from_environment", "new", "with_headers", "with_http"], operations.iter().map(|operation| identifier(&operation.name)));
        let methods = iter::zip(operations, names).map(|(operation, name)| self.method(operation, &name)).collect_vec();
        let declared = declarations(&self.client.types, []);
        let types = self.types.iter().chain([&declared]).filter(|text| !text.is_empty()).join("\n");
        let text = format!(
            "use super::http;

{documentation}#[derive(Debug, Clone)]
pub struct Client(http::Connection);

impl Client {{
    /// Client of the process that the app reads.
    pub fn from_environment() -> std::io::Result<Self> {{ Self::new(&super::super::{resource}.read().map_err(std::io::Error::other)?) }}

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

    fn method(&mut self, operation: &Operation, name: &str) -> String {
        const FAILURES: Statuses = Statuses { others: "300..=599", held: None };
        let title = pascal(&operation.name);
        let (placed, named): (Vec<_>, Vec<_>) = operation.parameters.iter().partition(|parameter| parameter.location == Location::Path);
        let named = if named.is_empty() { Call::default() } else { self.named(name, &title, &named) };
        let calls = [self.placed(&operation.path, placed), named, operation.body.as_ref().map_or_default(|body| self.body(name, &title, body))];
        let (result, results) = self.results(name, &title, &operation.results);
        let failure = (!operation.failures.is_empty()).then(|| self.choice(&format!("{title}Error"), &format!("Failures that the description of `{name}` names."), &FAILURES, &operation.failures));

        let described = calls.iter().flat_map(|call| &call.arguments).filter_map(|argument| Some(format!("\n- `{}`: {}", argument.name, argument.description?))).join("");
        let docs = documentation("    ", Some(&format!("{}\n{described}", operation.description.split_whitespace().join(" "))));
        let deprecated = if operation.is_deprecated { "    #[deprecated]\n" } else { "" };
        let arguments = iter::once("&self".to_owned()).chain(calls.iter().flat_map(|call| &call.arguments).map(|argument| format!("{}: {}", argument.name, argument.annotation))).join(", ");
        let returned = iter::once(result.as_str()).chain(failure.iter().map(|(name, _)| name.as_str())).join(", ");

        let request = format!(".request({:?}, {:?})?", operation.method.as_str(), operation.path);
        let accept = operation.accept.iter().map(|accept| format!(".accept({accept:?})"));
        let send = format!(".send::<{}>()", failure.as_ref().map_or("!", |(name, _)| name.as_str()));
        let steps = iter::once(request).chain(calls.into_iter().flat_map(|call| call.steps)).chain(accept).chain([send]).map(|step| format!("\n            {step}")).join("");
        let refusals = failure.into_iter().flat_map(|(_, arms)| arms).map(|(pattern, case)| (pattern, format!("Err(super::CallError::Documented(reply.response.status(), {case}))")));
        let arms = results.into_iter().chain(refusals).map(|(pattern, value)| format!("            {pattern} => {value},\n")).join("");
        format!(
            "{docs}{deprecated}    pub async fn {name}({arguments}) -> super::Result<{returned}> {{
        let reply = self.0{steps}
            .await?;
        match reply.response.status().as_u16() {{
{arms}            _ => Err(reply.unexpected().await),
        }}
    }}
"
        )
    }

    // --- [PARAMETERS]

    fn placed<'api>(&self, path: &str, parameters: Vec<&'api Parameter>) -> Call<'api> {
        let ordered = parameters.into_iter().sorted_by_key(|parameter| path.find(&format!("{{{}}}", parameter.name))).collect_vec();
        let names = unique_names(["body", "form", "parameters"], ordered.iter().map(|parameter| identifier(&parameter.argument)));
        let steps = iter::zip(&ordered, &names).map(|(parameter, name)| step(parameter, name)).collect();
        let arguments = iter::zip(&ordered, names).map(|(parameter, name)| {
            let annotation = self.borrowed(self.client.annotation(&parameter.schema), "&");
            Argument { name, annotation, description: parameter.description.as_deref() }
        });
        Call { arguments: arguments.collect(), steps }
    }

    fn named<'api>(&mut self, operation: &str, title: &str, parameters: &[&'api Parameter]) -> Call<'api> {
        let fields = parameters.iter().map(|Parameter { argument, description, is_required, encoding, schema, .. }| {
            let annotation = self.client.annotation(schema);
            let annotation = if *is_required { self.borrowed(annotation, "&'a ") } else { self.optional(annotation, *encoding != Encoding::Json) };
            (argument.as_str(), description.as_deref(), annotation)
        });
        let fields = fields.collect_vec();
        let is_optional = parameters.iter().all(|parameter| !parameter.is_required);
        let (annotation, members) = self.structure(title, &format!("Parameters of `{operation}`."), &fields, true, is_optional);
        let steps = iter::zip(parameters, members).map(|(parameter, member)| step(parameter, &format!("parameters.{member}")));
        Call { arguments: vec![Argument { name: "parameters".to_owned(), annotation, description: None }], steps: steps.collect() }
    }

    // --- [BODIES]

    fn body<'api>(&mut self, operation: &str, title: &str, Body { description, is_required, media_type, content }: &'api Body) -> Call<'api> {
        let (name, annotation, step) = match content {
            RequestContent::Whole(Content::Json(schema)) => ("body", self.borrowed(self.client.annotation(schema), "&"), format!(".json({media_type:?}, &body)")),
            RequestContent::Whole(Content::Text(_)) => ("body", "&str".to_owned(), format!(".body({media_type:?}, body.to_owned())")),
            RequestContent::Whole(Content::Bytes) => ("body", "reqwest::Body".to_owned(), format!(".body({media_type:?}, body)")),
            RequestContent::Form(encoding, fields) => {
                let (annotation, members) = self.form(operation, title, *encoding, fields);
                let rows = iter::zip(fields, members).map(|(field, member)| match encoding {
                    FormEncoding::Form => format!("({:?}, {})", field.name, values(field, &member, ["String::into_bytes", "http::contents"])),
                    FormEncoding::Multipart => format!("({:?}, {:?}, {})", field.name, field.media_type, values(field, &member, ["reqwest::multipart::Part::text", "Vec::from_iter"])),
                });
                ("form", annotation, format!(".{}([{}])", encoding.into_str(), rows.format(", ")))
            }
        };
        let (annotation, step) = if *is_required { (annotation, format!("{step}?")) } else { (format!("Option<{annotation}>"), format!(".optional({name}, |request, {name}| request{step})?")) };
        Call { arguments: vec![Argument { name: name.to_owned(), annotation, description: description.as_deref() }], steps: vec![step] }
    }

    fn form(&mut self, operation: &str, title: &str, encoding: FormEncoding, fields: &[Field]) -> (String, Vec<String>) {
        let (bytes, contents, is_copied) = match encoding {
            FormEncoding::Form => ("&'a [u8]", "&'a [&'a [u8]]", true),
            FormEncoding::Multipart => {
                self.runtimes.insert(UPLOADS);
                ("reqwest::multipart::Part", "Vec<reqwest::multipart::Part>", fields.iter().all(|field| field.content != Content::Bytes))
            }
        };
        let described = fields.iter().map(|Field { name, description, content, is_required, is_repeated, .. }| {
            let annotation = match content {
                Content::Json(schema) | Content::Text(schema) if *is_repeated => format!("&'a [{}]", rust::annotation(self.client.annotation(schema))),
                Content::Json(schema) | Content::Text(schema) if *is_required => self.borrowed(self.client.annotation(schema), "&'a "),
                Content::Json(schema) | Content::Text(schema) => self.optional(self.client.annotation(schema), false),
                Content::Bytes if *is_repeated => contents.to_owned(),
                Content::Bytes if *is_required => bytes.to_owned(),
                Content::Bytes => format!("Option<{bytes}>"),
            };
            (name.as_str(), description.as_deref(), annotation)
        });
        let described = described.collect_vec();
        let is_optional = fields.iter().all(|field| !field.is_required || field.is_repeated);
        self.structure(&format!("{title}Form"), &format!("Form that `{operation}` sends."), &described, is_copied, is_optional)
    }

    fn structure(&mut self, name: &str, title: &str, fields: &[(&str, Option<&str>, String)], is_copied: bool, is_optional: bool) -> (String, Vec<String>) {
        let name = self.client.name(name);
        let members = unique_names([], fields.iter().map(|(key, ..)| identifier(key)));
        let is_borrowing = fields.iter().any(|(.., annotation)| annotation.contains("&'a "));
        let traits = iter::once("Debug").chain(is_copied.then_some(["Clone", "Copy"]).into_iter().flatten()).chain(is_optional.then_some("Default"));
        let declared = iter::zip(fields, &members).map(|((_, description, annotation), member)| format!("{}    pub {member}: {annotation},\n", documentation("    ", *description)));
        let lifetime = if is_borrowing { "<'a>" } else { "" };
        self.types.push(format!("/// {title}\n#[derive({})]\npub struct {name}{lifetime} {{\n{}}}\n", traits.format(", "), declared.format("")));
        (if is_borrowing { format!("{name}<'_>") } else { name }, members)
    }

    // --- [ANNOTATIONS]

    fn borrowed(&self, annotation: &Type, reference: &str) -> String {
        let value = self.client.types.resolved(annotation);
        match &value.0 {
            Shape::Scalar(Scalar::String) => format!("{reference}str"),
            Shape::Scalar(_) | Shape::Constants(_) | Shape::Word { .. } => rust::annotation(value),
            Shape::Nullable(inner) => format!("Option<{}>", self.borrowed(inner, reference)),
            Shape::List { item, .. } => format!("{reference}[{}]", rust::annotation(item)),
            Shape::Named(name) if self.is_copied(name) => name.clone(),
            _ => format!("{reference}{}", rust::annotation(value)),
        }
    }

    fn optional(&self, annotation: &Type, is_absent_when_empty: bool) -> String {
        let value = self.client.types.resolved(annotation);
        match &value.0 {
            Shape::Nullable(inner) => self.optional(inner, is_absent_when_empty),
            Shape::List { .. } if is_absent_when_empty => self.borrowed(value, "&'a "),
            _ => format!("Option<{}>", self.borrowed(value, "&'a ")),
        }
    }

    fn is_copied(&self, name: &str) -> bool { self.client.types.declarations.get(name).is_some_and(|declaration| matches!(declaration.body, types::Body::Words { is_open: false, .. })) }

    // --- [ANSWERS]

    fn results(&mut self, operation: &str, title: &str, results: &Results) -> (String, Vec<(String, String)>) {
        const SUCCESSES: Statuses = Statuses { others: "200..=299", held: Some(("reqwest::StatusCode", "reply.response.status()")) };
        let (key, annotation, value) = match results {
            Results::One(Case { key, content: None, .. }) => (key, "()".to_owned(), "Ok(())".to_owned()),
            Results::One(Case { key, content: Some(Content::Bytes), .. }) => (key, "reqwest::Response".to_owned(), "Ok(reply.response)".to_owned()),
            Results::One(Case { key, content: Some(content), .. }) => (key, self.received(content), format!("reply.{}().await", content.into_str())),
            Results::Several(cases) => {
                let (name, arms) = self.choice(&format!("{title}Answer"), &format!("Answers of `{operation}`."), &SUCCESSES, cases);
                return (name, arms.into_iter().map(|(pattern, case)| (pattern, format!("Ok({case})"))).collect());
            }
            Results::Stream { key, media_type, items } => {
                self.runtimes.insert(ITEMS);
                let (item, read) = match items {
                    Items::Lines(schema) => (rust::annotation(self.client.annotation(schema)), format!("lines({media_type:?})")),
                    Items::Events(content) => (format!("super::Event<{}>", self.received(content)), format!("events(|_, data| Ok({}))", datum(content))),
                    Items::Cases(cases) => {
                        let (name, arms) = self.choice(&format!("{title}Event"), &format!("Events of `{operation}` by their name."), &SUCCESSES, cases);
                        let arms = arms.into_iter().map(|(pattern, case)| format!("                {pattern} => {case},\n"));
                        (format!("super::Event<{name}>"), format!("events(|event, data| Ok(match event {{\n{}            }}))", arms.format("")))
                    }
                };
                (key, format!("super::Items<{item}>"), format!("reply.{read}.await"))
            }
        };
        (annotation, vec![(pattern(key, &SUCCESSES), value)])
    }

    fn choice(&mut self, name: &str, title: &str, statuses: &Statuses, cases: &[Case]) -> (String, Vec<(String, String)>) {
        let name = self.client.name(name);
        let variants = unique_names(["Self"], cases.iter().map(|case| pascal(&case.name())));
        let cases = iter::zip(variants, cases).map(|(variant, Case { key, description, content })| {
            let status = statuses.held.filter(|_| matches!(key, Key::Status(Status::Class(_) | Status::Default))).map(|(annotation, value)| (annotation.to_owned(), value.to_owned()));
            let content = content.as_ref().map(|content| (self.received(content), if let Key::Status(_) = key { format!("reply.{}().await?", content.into_str()) } else { datum(content).to_owned() }));
            let (annotations, values): (Vec<_>, Vec<_>) = iter::chain(status, content).unzip();
            let declared = format!("{}    {variant}{},\n", documentation("    ", Some(description)), parenthesized(&annotations));
            (declared, (pattern(key, statuses), format!("{name}::{variant}{}", parenthesized(&values))))
        });
        let (declared, arms): (Vec<_>, Vec<_>) = cases.unzip();
        self.types.push(format!("/// {title}\n#[derive(Debug, Clone, PartialEq)]\npub enum {name} {{\n{}}}\n", declared.iter().format("")));
        (name, arms)
    }

    fn received(&self, content: &Content) -> String { rust::annotation(&self.client.value(content, "Vec<u8>")) }
}

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RELEASES: [(&str, [u64; 2]); 5] = [("prost", [0, 14]), ("prost-types", [0, 14]), ("reqwest", [0, 13]), ("tonic", [0, 14]), ("tonic-prost", [0, 14])];

const AUTHORITY: Runtime = Runtime { module: "authority", source: include_str!("clients/authority.rs"), dependencies: &[] };

const GRPC: Runtime = Runtime {
    module: "grpc",
    source: include_str!("clients/grpc.rs"),
    dependencies: &[
        Dependency { name: "prost", features: &["derive", "default"] },
        Dependency { name: "tonic", features: &["channel", "transport", "default"] },
        Dependency { name: "tonic", features: &["codegen", "default"] },
        Dependency { name: "tonic", features: &["tls-ring", "tls-aws-lc"] },
        Dependency { name: "tonic", features: &["tls-native-roots", "tls-webpki-roots"] },
        Dependency { name: "tonic-prost", features: &[] },
    ],
};

const HTTP: Runtime = Runtime {
    module: "http",
    source: include_str!("clients/http.rs"),
    dependencies: &[
        Dependency { name: "reqwest", features: &["rustls", "default", "default-tls", "native-tls", "native-tls-no-alpn", "native-tls-vendored", "native-tls-vendored-no-alpn", "rustls-no-provider"] },
        Dependency { name: "serde", features: &["derive"] },
        Dependency { name: "serde_json", features: &[] },
    ],
};

const ITEMS: Runtime = Runtime { module: "items", source: include_str!("clients/items.rs"), dependencies: &[Dependency { name: "futures-util", features: &["std", "default", "alloc"] }] };
const UPLOADS: Runtime = Runtime { module: "uploads", source: include_str!("clients/uploads.rs"), dependencies: &[Dependency { name: "reqwest", features: &["multipart"] }] };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

pub(super) fn render(path: &Path, access: &Access<'_>, clients: &[Client<'_>]) -> Files {
    let names = unique_names([AUTHORITY, GRPC, HTTP, ITEMS, UPLOADS].map(|runtime| runtime.module), clients.iter().map(|client| identifier(client.key.as_ref())));
    let modules = iter::zip(names, clients).map(|(name, client)| ClientModule::new(name, client, access)).collect::<Validated<Vec<_>, _>>().ok()?;
    let runtimes = modules.iter().flat_map(|module| &module.runtimes).copied().collect::<BTreeSet<_>>();
    let folder = path.with_extension("");
    let beside = |module: &str| folder.join(module.trim_start_matches("r#")).with_extension("rs");
    let runtime = runtimes.iter().map(|runtime| (beside(runtime.module), file(access, "Runtime of the clients", runtime.source)));
    let clients = modules.iter().map(|module| (beside(&module.name), file(access, "Client", &module.text)));
    let entry = (path.to_owned(), file(access, "Clients", &entry(&runtimes, &modules, access.library)));
    Ok(iter::once(entry).chain(runtime).chain(clients).collect())
}

fn entry(runtimes: &BTreeSet<Runtime>, modules: &[ClientModule], library: Library) -> String {
    let internal = runtimes.iter().map(|runtime| format!("{}mod {};\n", if *runtime == GRPC { "pub " } else { "" }, runtime.module));
    let modules = internal.chain(modules.iter().map(|module| format!("pub mod {};\n", module.name))).join("");
    let items = if runtimes.contains(&ITEMS) { "pub use items::Items;\n" } else { "" };
    let shared = match library {
        _ if !runtimes.contains(&HTTP) => String::new(),
        Library::Embedded => format!("\n{}", include_str!("clients/calls.rs")),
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

// --- [REQUESTS]

fn step(Parameter { location, name, encoding, .. }: &Parameter, value: &str) -> String {
    format!(".{}({name:?}, http::Style::{}, &{value})?", location.into_str(), AsUpperCamelCase(encoding.into_str()))
}

fn values(Field { content, is_required, is_repeated, .. }: &Field, member: &str, [text, bytes]: [&str; 2]) -> String {
    let style = if let Content::Json(_) = content { "Json" } else { "Delimited" };
    match (content, is_repeated) {
        (Content::Text(_) | Content::Json(_), true) => format!("http::texts(http::Style::{style}, form.{member}, {text})?"),
        (Content::Text(_) | Content::Json(_), false) => format!("http::texts(http::Style::{style}, [&form.{member}], {text})?"),
        (Content::Bytes, false) if *is_required => format!("{bytes}([form.{member}])"),
        (Content::Bytes, _) => format!("{bytes}(form.{member})"),
    }
}

// --- [DECLARATIONS]

fn parenthesized(parts: &[String]) -> String { if parts.is_empty() { String::new() } else { format!("({})", parts.iter().format(", ")) } }
const fn datum(content: &Content) -> &'static str { if let Content::Json(_) = content { "serde_json::from_str(data)?" } else { "data.to_owned()" } }

fn pattern(key: &Key, statuses: &Statuses) -> String {
    match key {
        Key::Status(Status::Code(code)) => code.as_str().to_owned(),
        Key::Status(Status::Class(class)) => format!("{class}00..={class}99"),
        Key::Status(Status::Default) => statuses.others.to_owned(),
        Key::Event(name) => format!("{name:?}"),
        Key::OtherEvent | Key::UnrecognizedEvent => "_".to_owned(),
    }
}
