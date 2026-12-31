use core::{fmt, iter, slice};
use std::collections::{BTreeMap, BTreeSet};

use heck::AsUpperCamelCase;
use http::{Method, StatusCode};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_json::{Value, json};
use zirbana::resource::message::{Reference, Subschema};
use zirbana_bindings::messages::{Contract, Direction};
use zirbana_bindings::pascal;
use zirbana_bindings::types::{Shape, Type, Types};

// --- [MODULES] -------------------------------------------------------------------------

mod documents;
mod operations;
mod schemas;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OPERATIONS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Description {
    pub operations: Vec<Operation>,
    pub requests: BTreeMap<Reference, Subschema>,
    pub answers: BTreeMap<Reference, Subschema>,
    pub omissions: Vec<Omission>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    pub name: String,
    pub description: Option<String>,
    pub is_deprecated: bool,
    pub method: Method,
    pub path: String,
    pub parameters: Vec<Parameter>,
    pub body: Option<Body>,
    pub results: Results,
    pub failures: Vec<Answer>,
}

impl Operation {
    pub fn accepted(&self) -> Option<String> {
        let media_type = |answer: &Answer| answer.payload.as_ref().map(|payload| payload.media_type.clone());
        let results = match &self.results {
            Results::Whole(answers) => answers.iter().filter_map(media_type).collect(),
            Results::Stream { payload, .. } => vec![payload.media_type.clone()],
        };
        Some(results.into_iter().chain(self.failures.iter().filter_map(media_type)).unique().join(", ")).filter(|accepted| !accepted.is_empty())
    }

    pub(crate) fn table<'name>(&self, arguments: impl IntoIterator<Item = &'name str>) -> Value {
        let parameters = iter::zip(arguments, &self.parameters).map(|(argument, Parameter { name, location, encoding, .. })| json!([argument, location.into_str(), name, encoding.into_str()]));
        let body = self.body.as_ref().map(|Body { payload: Payload { media_type, content }, .. }| {
            let fields = content.fields().iter().map(|Field { name, content, is_repeated, media_type, .. }| json!([name, content.into_str(), is_repeated, media_type]));
            json!({ "kind": content.into_str(), "mediaType": media_type, "fields": fields.collect_vec() })
        });
        let kind = |answer: &Answer| answer.payload.as_ref().map_or("none", |payload| payload.content.into_str());
        let kinds = |answers: slice::Iter<'_, Answer>| answers.map(|answer| (answer.status.to_string(), kind(answer))).collect::<Value>();
        let (results, stream) = match &self.results {
            Results::Whole(answers) => (kinds(answers.iter()), None),
            Results::Stream { status, payload: Payload { media_type, content } } =>
                (kinds([].iter()), Some(json!({ "status": status.to_string(), "mediaType": media_type, "events": content.events().map(Events::rows) }))),
        };
        json!({
            "method": self.method.as_str(),
            "path": self.path,
            "parameters": parameters.collect_vec(),
            "body": body,
            "accept": self.accepted(),
            "results": results,
            "failures": kinds(self.failures.iter()),
            "stream": stream,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload<Content> {
    pub media_type: String,
    pub content: Content,
}

// --- [REQUESTS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parameter {
    pub argument: String,
    pub name: String,
    pub location: Location,
    pub description: Option<String>,
    pub is_required: bool,
    pub encoding: Encoding,
    pub schema: Reference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase", const_into_str)]
pub enum Location {
    Path,
    Query,
    Header,
    Cookie,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase", const_into_str)]
pub enum Encoding {
    Delimited,
    Exploded,
    Verbatim,
    Json,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Body {
    pub description: Option<String>,
    pub is_required: bool,
    pub payload: Payload<RequestContent>,
}

#[derive(Debug, Clone, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase", const_into_str)]
pub enum RequestContent {
    Json(Reference),
    Form(Vec<Field>),
    Multipart(Vec<Field>),
    Text,
    Bytes,
}

impl RequestContent {
    pub fn fields(&self) -> &[Field] {
        match self {
            Self::Form(fields) | Self::Multipart(fields) => fields,
            Self::Json(_) | Self::Text | Self::Bytes => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub description: Option<String>,
    pub is_required: bool,
    pub is_repeated: bool,
    pub media_type: Option<String>,
    pub content: FieldContent,
}

#[derive(Debug, Clone, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase", const_into_str)]
pub enum FieldContent {
    Text(Reference),
    Json(Reference),
    Bytes,
}

// --- [ANSWERS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Results {
    Whole(NEVec<Answer>),
    Stream { status: Status, payload: Payload<StreamContent> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: Status,
    pub description: Option<String>,
    pub payload: Option<Payload<Content>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Code(StatusCode),
    Class(u16),
    Default,
}

impl Status {
    fn new(text: &str) -> Option<Self> {
        match text.as_bytes() {
            b"default" => Some(Self::Default),
            [digit @ b'1'..=b'5', b'X' | b'x', b'X' | b'x'] => Some(Self::Class(u16::from(digit - b'0'))),
            code => StatusCode::from_bytes(code).ok().map(Self::Code),
        }
    }

    fn has_content(self) -> bool { !matches!(self, Self::Code(StatusCode::NO_CONTENT | StatusCode::RESET_CONTENT | StatusCode::NOT_MODIFIED)) }

    const fn class(self) -> Option<u16> {
        match self {
            Self::Code(code) => Some(code.as_u16() / 100),
            Self::Class(class) => Some(class),
            Self::Default => None,
        }
    }

    pub fn name(self) -> String {
        match self {
            Self::Code(code) => code.canonical_reason().map_or_else(|| format!("Status{}", code.as_str()), |reason| AsUpperCamelCase(reason).to_string()),
            Self::Class(4) => "ClientError".to_owned(),
            Self::Class(5) => "ServerError".to_owned(),
            Self::Class(class) => format!("Status{class}xx"),
            Self::Default => "Default".to_owned(),
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Code(code) => out.write_str(code.as_str()),
            Self::Class(class) => write!(out, "{class}XX"),
            Self::Default => out.write_str("default"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase", const_into_str)]
pub enum Content {
    Json(Reference),
    Text,
    Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamContent {
    Lines(Reference),
    Events(Events),
}

impl StreamContent {
    pub const fn events(&self) -> Option<&Events> { if let Self::Events(events) = self { Some(events) } else { None } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Events {
    pub named: BTreeMap<String, Content>,
    pub others: Option<Content>,
}

impl Events {
    fn rows(&self) -> Value {
        let named = self.named.iter().map(|(name, content)| (Some(name), content));
        named.chain(self.others.iter().map(|content| (None, content))).map(|(name, content)| json!([name, content.into_str()])).collect()
    }
}

// --- [OMISSIONS]

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{at} {reason}{}", operation.as_ref().map_or_default(|operation| format!(". The client lacks `{operation}`")))]
pub struct Omission {
    pub at: Place,
    pub operation: Option<String>,
    pub reason: Reason,
}

impl Omission {
    fn without(self, operation: &str) -> Self { Self { operation: Some(operation.to_owned()), ..self } }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Reason {
    #[error("is not {0}")]
    Malformed(&'static str),
    #[error("lacks `{0}`")]
    Incomplete(&'static str),
    #[error("refers to `{0}`, which the folder of the app lacks")]
    Reference(String),
    #[error("refers to `{0}` on the network. Keep a copy in the folder of the app")]
    Remote(String),
    #[error("refers to itself without an object or array in between, so it describes no value")]
    Circular,
    #[error("depends on the schema that refers to it, as `$dynamicRef` does. Use `$ref`")]
    DynamicReference,
    #[error("becomes no type: {0}")]
    Schema(String),
    #[error("is a parameter in `{0}`, where a client writes none")]
    Location(String),
    #[error("has the style `{0}`, which a client cannot write")]
    Style(String),
    #[error("nests lists or objects, for which a parameter has no form. Describe it with `content` as `application/json`")]
    Nested,
    #[error("names `{0}` in its path and among no `parameters`")]
    Undeclared(String),
    #[error("names `{0}` among its `parameters` in the path, and the path lacks it")]
    Unplaced(String),
    #[error("is `{0}`, which a client cannot take or send here")]
    MediaType(String),
    #[error("names no fields for its form")]
    Fields,
    #[error("describes no answer of a call that succeeds")]
    Unanswered,
    #[error("has the name `{name}` of the operation at {other}. Give each an `operationId` of its own")]
    Repeated { name: String, other: Box<Place> },
    #[error("has other content than `{0}`, which the client takes")]
    Alternative(String),
    #[error("is a stream beside a whole answer, whose operation would be `{name}`, as the one at {other} already is")]
    Stream { name: String, other: Box<Place> },
    #[error("is text where another event of its name is JSON. Give each a name of its own")]
    Event,
    #[error("describes headers, which the client does not return")]
    Headers,
    #[error("describes links between calls, which the client does not follow")]
    Links,
    #[error("describes calls that the process makes itself, which no client takes")]
    Callbacks,
    #[error("takes a key in the query, which callers cannot pass to the client")]
    Key,
}

// --- [CLIENTS]

#[derive(Debug)]
pub(crate) struct Client<'description> {
    pub(crate) operations: &'description [Operation],
    requests: BTreeMap<Reference, Type>,
    answers: BTreeMap<Reference, Type>,
    pub(crate) types: Types,
}

impl<'description> Client<'description> {
    pub(crate) fn new(Description { operations, requests, answers, .. }: &'description Description, prefix: &str, taken: &mut BTreeSet<String>) -> Self {
        let name = |direction: Direction, reference: &Reference| {
            let is_input = direction == Direction::Sent && reference.is_definition() && answers.contains_key(reference);
            format!("{prefix}{}", pascal(&format!("{}{}", reference.names().join("_"), if is_input { "_input" } else { "" })))
        };
        let ([requests, answers], types) = Types::lower([Contract::new(Direction::Sent, requests), Contract::new(Direction::Received, answers)], taken, name);
        Self { operations, requests, answers, types }
    }

    pub(crate) fn sent(&self, schema: &Reference) -> &Type { self.requests.get(schema).unwrap_or(&Type(Shape::Any)) }

    pub(crate) fn received(&self, schema: &Reference) -> &Type { self.answers.get(schema).unwrap_or(&Type(Shape::Any)) }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use documents::{DocumentError, Documents, Place};
