use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use heck::AsUpperCamelCase;
use http::{Method, StatusCode};
use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::reference::ProcessReference;
use zirbana::resource::message::{Reference, Scalar, Subschema};
use zirbana_bindings::messages::{Contract, Direction};
use zirbana_bindings::types::{Shape, Type, Types};
use zirbana_bindings::{pascal, unique_name, unique_names};

// --- [MODULES] -------------------------------------------------------------------------

mod documents;
mod operations;
mod schemas;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OPERATIONS]

#[derive(Debug)]
pub(crate) struct Description {
    pub(crate) operations: Vec<Operation>,
    pub(crate) requests: BTreeMap<Reference, Subschema>,
    pub(crate) answers: BTreeMap<Reference, Subschema>,
    pub(crate) omissions: Vec<Omission>,
}

impl Description {
    pub(crate) fn heading(&self, process: &ProcessReference) -> String {
        let lacks = self.omissions.iter().filter(|omission| omission.operation.is_some());
        format!("Operations of `{process}`.{}", lacks.format_with("", |omission, out| out(&format_args!("\n\n{omission}."))))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Operation {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) is_deprecated: bool,
    pub(crate) method: Method,
    pub(crate) path: String,
    pub(crate) parameters: Vec<Parameter>,
    pub(crate) required_form: Option<Location>,
    pub(crate) stream: Option<Stream>,
    pub(crate) results: Vec<Case>,
    pub(crate) failures: Vec<Case>,
}

impl Operation {
    pub(crate) fn accept(&self) -> Option<String> {
        let answers = self.results.iter().chain(&self.failures).filter_map(|case| case.media_type.as_ref());
        let media_types = self.stream.iter().map(|stream| &stream.media_type).chain(answers);
        Some(media_types.unique().join(", ")).filter(|accept| !accept.is_empty())
    }

    pub(crate) fn table(&self, arguments: &[(String, Type, &Parameter)]) -> Value {
        let parameters = arguments.iter().map(|(argument, _, Parameter { name, location, encoding, media_type, .. })| json!([argument, location.into_str(), name, encoding.into_str(), media_type]));
        let kinds = |cases: &[Case]| cases.iter().filter_map(|case| if let Key::Status(status) = case.key { Some((status.to_string(), case.kind())) } else { None }).collect::<Value>();
        let stream = self.stream.as_ref().map(|Stream { status, media_type }| {
            let events = self.results.iter().filter(|case| case.key != Key::UnrecognizedEvent).map(|case| json!([case.key.label(), case.kind()]));
            json!({ "status": status.to_string(), "mediaType": media_type, "events": self.results.iter().all(|case| case.key != Key::Line).then(|| events.collect_vec()) })
        });
        json!({
            "method": self.method.as_str(),
            "path": self.path,
            "parameters": parameters.collect_vec(),
            "requiredForm": self.required_form.as_ref().map(Location::into_str),
            "accept": self.accept(),
            "results": kinds(&self.results),
            "failures": kinds(&self.failures),
            "stream": stream,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{at} {reason}{}", operation.as_ref().map_or_default(|operation| format!(". The client lacks `{operation}`")))]
pub struct Omission {
    pub at: Place,
    pub operation: Option<String>,
    pub reason: String,
}

impl Omission {
    fn without(self, operation: &str) -> Self { Self { operation: Some(operation.to_owned()), ..self } }
}

// --- [REQUESTS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Parameter {
    pub(crate) argument: String,
    pub(crate) name: String,
    pub(crate) location: Location,
    pub(crate) description: Option<String>,
    pub(crate) is_required: bool,
    pub(crate) encoding: Encoding,
    pub(crate) media_type: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase", const_into_str)]
pub(crate) enum Location {
    Path,
    Query,
    Header,
    Cookie,
    Form,
    Multipart,
    Body,
}

#[derive(Debug, Clone, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase", const_into_str)]
pub(crate) enum Encoding {
    Delimited(Reference),
    Exploded(Reference),
    Verbatim(Reference),
    Json(Reference),
    Items(Reference),
    Bytes { is_repeated: bool },
}

// --- [ANSWERS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stream {
    pub(crate) status: Status,
    pub(crate) media_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Case {
    pub(crate) key: Key,
    pub(crate) description: String,
    pub(crate) media_type: Option<String>,
    pub(crate) content: Option<Content>,
}

impl Case {
    fn item(key: Key, content: Content) -> Self {
        let description = key.description();
        Self { key, description, media_type: None, content: Some(content) }
    }
    fn kind(&self) -> &'static str { self.content.as_ref().map_or("none", Content::into_str) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Key {
    Status(Status),
    Line,
    Event(String),
    OtherEvent,
    UnrecognizedEvent,
}

impl Key {
    pub(crate) fn name(&self) -> String {
        match self {
            Self::Status(status) => status.name(),
            Self::Event(name) => pascal(name),
            Self::Line | Self::OtherEvent => "Default".to_owned(),
            Self::UnrecognizedEvent => "Unrecognized".to_owned(),
        }
    }

    pub(crate) fn label(&self) -> Option<String> {
        match self {
            Self::Status(status) => Some(status.to_string()),
            Self::Event(name) => Some(name.clone()),
            Self::Line | Self::OtherEvent | Self::UnrecognizedEvent => None,
        }
    }

    fn description(&self) -> String {
        match self {
            Self::Status(status) => format!("Answer {status}."),
            Self::Line => "Line of the answer.".to_owned(),
            Self::Event(name) => format!("Event `{name}`."),
            Self::OtherEvent => "Event of any other name, whose data the description states.".to_owned(),
            Self::UnrecognizedEvent => "Event of a name that the description does not state.".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase", const_into_str)]
pub(crate) enum Content {
    Json(Reference),
    Text,
    Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Status {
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

    pub(crate) fn name(self) -> String {
        match self {
            Self::Code(code) => code.canonical_reason().map_or_else(|| format!("Status{}", code.as_str()), |reason| AsUpperCamelCase(reason).to_string()),
            Self::Class(4) => "ClientError".to_owned(),
            Self::Class(5) => "ServerError".to_owned(),
            Self::Class(class) => format!("Status{class}xx"),
            Self::Default => "Default".to_owned(),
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

// --- [CLIENTS]

pub(crate) struct Spelling {
    pub(crate) taken: &'static [&'static str] = &[],
    pub(crate) name: fn(&str) -> String,
    pub(crate) bytes: fn(Location) -> &'static str,
}

#[derive(Debug)]
pub(crate) struct Client {
    requests: BTreeMap<Reference, Type>,
    answers: BTreeMap<Reference, Type>,
    taken: BTreeSet<String>,
    pub(crate) types: Types,
}

impl Client {
    pub(crate) fn new(Description { requests, answers, .. }: &Description, reserved: impl IntoIterator<Item: Into<String>>) -> Self {
        let contracts = [Contract::new(Direction::Sent, requests), Contract::new(Direction::Received, answers)];
        let mut taken = reserved.into_iter().map(Into::into).collect();
        let ([requests, answers], types) = Types::lower(contracts, "", &mut taken, |_, reference| pascal(&reference.names().join("_")));
        Self { requests, answers, taken, types }
    }

    pub(crate) fn name(&mut self, name: &str) -> String { unique_name(&mut self.taken, name) }

    pub(crate) fn arguments<'api>(&self, operation: &'api Operation, Spelling { taken, name, bytes }: &Spelling) -> Vec<(String, Type, &'api Parameter)> {
        let names = unique_names(taken.iter().copied(), operation.parameters.iter().map(|parameter| name(&parameter.argument)));
        let arguments = iter::zip(names, &operation.parameters).map(|(argument, parameter)| {
            let annotation = match &parameter.encoding {
                Encoding::Delimited(schema) | Encoding::Exploded(schema) | Encoding::Verbatim(schema) | Encoding::Json(schema) | Encoding::Items(schema) =>
                    self.requests.get(schema).cloned().unwrap_or(Type(Shape::Any)),
                Encoding::Bytes { is_repeated } => {
                    let content = Type(Shape::Named(bytes(parameter.location).to_owned()));
                    if *is_repeated { Type(Shape::List { item: Box::new(content), is_filled: false }) } else { content }
                }
            };
            (argument, annotation, parameter)
        });
        arguments.collect()
    }

    pub(crate) fn answer(&self, content: &Content, bytes: &str) -> Type {
        match content {
            Content::Json(schema) => self.answers.get(schema).cloned().unwrap_or(Type(Shape::Any)),
            Content::Text => Type(Shape::Scalar(Scalar::String)),
            Content::Bytes => Type(Shape::Named(bytes.to_owned())),
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use documents::Documents;
pub use documents::Place;
