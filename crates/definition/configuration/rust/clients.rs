use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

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
use crate::openapi::{self, Case, Content, Description, Encoding, Key, Location, Operation, Parameter, Status, Stream};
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
        let resource = constant(client.key);
        let (runtimes, others, text) = match client.calls {
            Calls::OpenApi(description) => {
                let uploads = description.operations.iter().flat_map(|operation| &operation.parameters).any(|parameter| parameter.location == Location::Multipart).then_some(UPLOADS);
                let items = description.operations.iter().any(|operation| operation.stream.is_some()).then_some(ITEMS);
                let text = OpenApi::new(description).render(&description.operations, &documentation("", Some(&description.heading(process))), &resource);
                ([AUTHORITY, HTTP].into_iter().chain(uploads).chain(items).collect(), (access.library == Library::Referenced).then_some(LIBRARY), text)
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
        let missing = needed.filter(|dependency| !dependency.is_met(&access.reader.features));
        let missing = missing.map(|dependency| Err(RenderError::MissingDependency { process: process.clone(), dependency: dependency.to_string() }));
        missing.collect::<Validated<(), _>>().map(|()| Self { name, runtimes, text })
    }
}

struct Statuses {
    others: &'static str,
    held: Option<(&'static str, &'static str)>,
}

struct OpenApi {
    client: openapi::Client,
    types: Vec<String>,
}

impl OpenApi {
    fn new(description: &Description) -> Self {
        const RESERVED: [&str; 11] = ["Box", "Client", "Err", "None", "Ok", "Option", "Result", "Self", "Some", "String", "Vec"];
        Self { client: openapi::Client::new(description, RESERVED), types: Vec::new() }
    }

    fn render(mut self, operations: &[Operation], documentation: &str, resource: &str) -> String {
        let names = unique_names(["from_environment", "new", "with_headers", "with_http"], operations.iter().map(|operation| identifier(&operation.name)));
        let methods = iter::zip(operations, names).map(|(operation, name)| self.method(operation, &name)).collect_vec();
        let declared = declarations(&self.client.types, []);
        let types = self.types.iter().chain([&declared]).filter(|text| !text.is_empty()).join("\n");
        format!(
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
        )
    }

    fn method(&mut self, operation: &Operation, name: &str) -> String {
        const FAILURES: Statuses = Statuses { others: "300..=599", held: None };
        const ARGUMENTS: openapi::Spelling = openapi::Spelling { taken: &["parameters"], name: identifier, bytes };
        let title = pascal(&operation.name);
        let arguments = self.client.arguments(operation, &ARGUMENTS);
        let (placed, named): (Vec<_>, Vec<_>) = arguments.iter().partition(|(.., parameter)| matches!(parameter.location, Location::Path | Location::Body));
        let parameters = (!named.is_empty()).then(|| format!("parameters: {}", self.parameters(name, &title, &named)));
        let (result, results) = self.results(name, &title, operation);
        let failure = (!operation.failures.is_empty()).then(|| self.choice(&format!("{title}Error"), &format!("Failures that the description of `{name}` names."), &FAILURES, &operation.failures));

        let described = placed.iter().filter_map(|(argument, _, parameter)| Some(format!("\n- `{argument}`: {}", parameter.description.as_deref()?))).join("");
        let docs = documentation("    ", Some(&format!("{}\n{described}", operation.description.split_whitespace().join(" "))));
        let deprecated = if operation.is_deprecated { "    #[deprecated]\n" } else { "" };
        let placed = placed.iter().map(|(argument, annotation, parameter)| {
            let annotation = self.borrowed(annotation, "&");
            if parameter.is_required { format!("{argument}: {annotation}") } else { format!("{argument}: Option<{annotation}>") }
        });
        let signature = iter::once("&self".to_owned()).chain(placed).chain(parameters).join(", ");
        let returned = iter::once(result.as_str()).chain(failure.iter().map(|(name, _)| name.as_str())).join(", ");

        let request = format!(".request({:?}, {:?})?", operation.method.as_str(), operation.path);
        let accept = operation.accept().into_iter().map(|accept| format!(".accept({accept:?})"));
        let send = format!(".send::<{}>()", failure.as_ref().map_or("!", |(name, _)| name.as_str()));
        let (fields, steps): (Vec<_>, Vec<_>) = arguments.iter().partition(|(.., parameter)| matches!(parameter.location, Location::Form | Location::Multipart));
        let form =
            fields.first().map(|(.., parameter)| format!(".{}({}, [{}])?", parameter.location.into_str(), operation.required_form.is_some(), fields.iter().map(|field| entries(field)).format(", ")));
        let steps = iter::once(request).chain(steps.into_iter().map(step)).chain(form).chain(accept).chain([send]).map(|step| format!("\n            {step}")).join("");
        let refusals = failure.into_iter().flat_map(|(_, arms)| arms).map(|(pattern, case)| (pattern, format!("Err(super::CallError::Documented(reply.response.status(), {case}))")));
        let arms = results.into_iter().chain(refusals).map(|(pattern, value)| format!("            {pattern} => {value},\n")).join("");
        format!(
            "{docs}{deprecated}    pub async fn {name}({signature}) -> super::Result<{returned}> {{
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

    fn parameters(&mut self, operation: &str, title: &str, arguments: &[&(String, Type, &Parameter)]) -> String {
        let name = self.client.name(title);
        let annotations = arguments.iter().map(|(_, annotation, parameter)| match parameter.encoding {
            _ if parameter.is_required => self.borrowed(annotation, "&'a "),
            Encoding::Json(_) => self.optional(annotation, false),
            _ => self.optional(annotation, true),
        });
        let annotations = annotations.collect_vec();
        let fields =
            iter::zip(arguments, &annotations).map(|((argument, _, parameter), annotation)| format!("{}    pub {argument}: {annotation},\n", documentation("    ", parameter.description.as_deref())));
        let copied = if annotations.iter().any(|annotation| annotation.contains(PART)) { "" } else { ", Clone, Copy" };
        let default = if arguments.iter().any(|(.., parameter)| parameter.is_required) { "" } else { ", Default" };
        let (declared, elided) = if annotations.iter().any(|annotation| annotation.contains("&'a ")) { ("<'a>", "<'_>") } else { ("", "") };
        self.types.push(format!("/// Parameters of `{operation}`.\n#[derive(Debug{copied}{default})]\npub struct {name}{declared} {{\n{}}}\n", fields.format("")));
        format!("{name}{elided}")
    }

    // --- [ANNOTATIONS]

    fn borrowed(&self, annotation: &Type, reference: &str) -> String {
        let value = self.client.types.resolved(annotation);
        match &value.0 {
            Shape::Scalar(Scalar::String) => format!("{reference}str"),
            Shape::Scalar(_) | Shape::Constants(_) | Shape::Word { .. } => rust::annotation(value),
            Shape::Nullable(inner) => format!("Option<{}>", self.borrowed(inner, reference)),
            Shape::List { item, .. } if item.declared().is_some_and(|name| name == PART) => rust::annotation(value),
            Shape::List { item, .. } => format!("{reference}[{}]", rust::annotation(item)),
            Shape::Named(name) if matches!(self.client.types.declarations.get(name).map(|declaration| &declaration.body), None | Some(types::Body::Words { is_open: false, .. })) => name.clone(),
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

    // --- [ANSWERS]

    fn results(&mut self, name: &str, title: &str, Operation { stream, results: cases, .. }: &Operation) -> (String, Vec<(String, String)>) {
        const SUCCESSES: Statuses = Statuses { others: "200..=299", held: Some(("reqwest::StatusCode", "reply.response.status()")) };
        let (end, summary) = if stream.is_some() { ("Event", format!("Events of `{name}` by their name.")) } else { ("Answer", format!("Answers of `{name}`.")) };
        let (annotation, arms) = match cases.as_slice() {
            [Case { key, content: None, .. }] => ("()".to_owned(), vec![(pattern(key, &SUCCESSES), "()".to_owned())]),
            [Case { key: key @ Key::Status(_), content: Some(Content::Bytes), .. }] => ("reqwest::Response".to_owned(), vec![(pattern(key, &SUCCESSES), "reply.response".to_owned())]),
            [Case { key, content: Some(content), .. }] => (self.received(content), vec![(pattern(key, &SUCCESSES), read(key, content))]),
            cases => self.choice(&format!("{title}{end}"), &summary, &SUCCESSES, cases),
        };
        let Some(Stream { status, media_type }) = stream else { return (annotation, arms.into_iter().map(|(pattern, value)| (pattern, format!("Ok({value})"))).collect()) };
        let (item, items) = match cases.as_slice() {
            [Case { key: Key::Line, .. }] => (annotation, format!("lines({media_type:?})")),
            _ => {
                let arms = arms.into_iter().map(|(pattern, value)| format!("                {pattern} => {value},\n"));
                (format!("super::Event<{annotation}>"), format!("events(|event, data| Ok(match event {{\n{}            }}))", arms.format("")))
            }
        };
        (format!("super::Items<{item}>"), vec![(pattern(&Key::Status(*status), &SUCCESSES), format!("reply.{items}.await"))])
    }

    fn choice(&mut self, name: &str, title: &str, statuses: &Statuses, cases: &[Case]) -> (String, Vec<(String, String)>) {
        let name = self.client.name(name);
        let variants = unique_names(["Self"], cases.iter().map(|case| case.key.name()));
        let cases = iter::zip(variants, cases).map(|(variant, Case { key, description, content, .. })| {
            let status = statuses.held.filter(|_| matches!(key, Key::Status(Status::Class(_) | Status::Default))).map(|(annotation, value)| (annotation.to_owned(), value.to_owned()));
            let content = content.as_ref().map(|content| (self.received(content), read(key, content)));
            let (annotations, values): (Vec<_>, Vec<_>) = iter::chain(status, content).unzip();
            let declared = format!("{}    {variant}{},\n", documentation("    ", Some(description)), parenthesized(&annotations));
            (declared, (pattern(key, statuses), format!("{name}::{variant}{}", parenthesized(&values))))
        });
        let (declared, arms): (Vec<_>, Vec<_>) = cases.unzip();
        self.types.push(format!("/// {title}\n#[derive(Debug, Clone, PartialEq)]\npub enum {name} {{\n{}}}\n", declared.iter().format("")));
        (name, arms)
    }

    fn received(&self, content: &Content) -> String { rust::annotation(&self.client.answer(content, "Vec<u8>")) }
}

// --- [VALUES] --------------------------------------------------------------------------

const PART: &str = "reqwest::multipart::Part";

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

pub(super) fn render(access: &Access<'_>, clients: &[Client<'_>]) -> Files {
    let names = unique_names([AUTHORITY, GRPC, HTTP, ITEMS, UPLOADS].map(|runtime| runtime.module), clients.iter().map(|client| identifier(client.key.as_ref())));
    let modules = iter::zip(names, clients).map(|(name, client)| ClientModule::new(name, client, access)).collect::<Validated<Vec<_>, _>>().ok()?;
    let runtimes = modules.iter().flat_map(|module| &module.runtimes).copied().collect::<BTreeSet<_>>();
    let below = |module: &str, title: &str, text: &str| access.beside(format!("clients/{}.rs", module.trim_start_matches("r#")), file(access, title, text));
    let runtime = runtimes.iter().map(|runtime| below(runtime.module, "Runtime of the clients", runtime.source));
    let clients = modules.iter().map(|module| below(&module.name, "Client", &module.text));
    let entry = access.beside("clients.rs", file(access, "Clients", &entry(&runtimes, &modules, access.library)));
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

const fn bytes(location: Location) -> &'static str {
    match location {
        Location::Form => "&'a [u8]",
        Location::Multipart => PART,
        Location::Path | Location::Query | Location::Header | Location::Cookie | Location::Body => "reqwest::Body",
    }
}

fn step((argument, _, Parameter { name, location, is_required, encoding, media_type, .. }): &(String, Type, &Parameter)) -> String {
    let media_type = media_type.as_deref().unwrap_or_default();
    let write = match (location, encoding) {
        (Location::Path, encoding) => format!("path({name:?}, {}, &{argument})", style(encoding)),
        (Location::Body, Encoding::Json(_)) => format!("json({media_type:?}, &{argument})"),
        (Location::Body, Encoding::Bytes { .. }) => format!("body({media_type:?}, {argument})"),
        (Location::Body, _) => format!("body({media_type:?}, {argument}.to_owned())"),
        (location, encoding) => format!("{}({name:?}, {}, &parameters.{argument})", location.into_str(), style(encoding)),
    };
    if *is_required || *location != Location::Body { format!(".{write}?") } else { format!(".optional({argument}, |request, {argument}| request.{write})?") }
}

fn entries((argument, _, Parameter { name, location, is_required, encoding, media_type, .. }): &(String, Type, &Parameter)) -> String {
    let content = if *is_required && *encoding == (Encoding::Bytes { is_repeated: false }) { format!("[parameters.{argument}]") } else { format!("parameters.{argument}") };
    match (location, encoding) {
        (Location::Multipart, Encoding::Bytes { .. }) => format!("({name:?}, {media_type:?}, Vec::from_iter({content}))"),
        (Location::Multipart, encoding) => format!("({name:?}, {media_type:?}, super::uploads::texts({}, &{content})?)", style(encoding)),
        (_, Encoding::Bytes { .. }) => format!("http::binary({name:?}, {content})"),
        (_, encoding) => format!("http::pairs({name:?}, {}, &{content})?", style(encoding)),
    }
}

fn style(encoding: &Encoding) -> String { format!("http::Style::{}", AsUpperCamelCase(encoding.into_str())) }

// --- [DECLARATIONS]

fn parenthesized(parts: &[String]) -> String { if parts.is_empty() { String::new() } else { format!("({})", parts.iter().format(", ")) } }

fn read(key: &Key, content: &Content) -> String {
    match (key, content) {
        (Key::Status(_), content) => format!("reply.{}().await?", content.into_str()),
        (_, Content::Json(_)) => "serde_json::from_str(data)?".to_owned(),
        (_, Content::Text | Content::Bytes) => "data.to_owned()".to_owned(),
    }
}

fn pattern(key: &Key, statuses: &Statuses) -> String {
    match key {
        Key::Status(Status::Code(code)) => code.as_str().to_owned(),
        Key::Status(Status::Class(class)) => format!("{class}00..={class}99"),
        Key::Status(Status::Default) => statuses.others.to_owned(),
        Key::Event(name) => format!("{name:?}"),
        Key::Line | Key::OtherEvent | Key::UnrecognizedEvent => "_".to_owned(),
    }
}
