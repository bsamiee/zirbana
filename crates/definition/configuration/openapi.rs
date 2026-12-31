use core::{fmt, iter, slice};
use std::collections::{BTreeMap, BTreeSet};

use heck::AsUpperCamelCase;
use http::{Method, StatusCode};
use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::reference::ProcessReference;
use zirbana::resource::message::{Reference, Subschema};
use zirbana_bindings::messages::{Contract, Direction};
use zirbana_bindings::types::{self, Declaration, Others, Shape, Type, Types};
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
    pub(crate) body: Option<Body>,
    pub(crate) accept: Option<String>,
    pub(crate) results: Results,
    pub(crate) failures: Vec<Case>,
}

impl Operation {
    pub(crate) fn table(&self, arguments: &[Argument<'_>]) -> Value {
        let parameters = iter::zip(arguments, &self.parameters);
        let parameters = parameters.map(|(argument, Parameter { name, location, encoding, .. })| json!([argument.field.key, location.into_str(), name, encoding.into_str()]));
        let body = self.body.as_ref().map(|Body { media_type, content, .. }| {
            let (kind, fields) = match content {
                RequestContent::Whole(content) => (content.into_str(), &[][..]),
                RequestContent::Form(form, fields) => (form.into_str(), fields.as_slice()),
            };
            let fields = fields.iter().map(|Field { name, content, is_repeated, media_type, .. }| json!([name, content.into_str(), is_repeated, media_type]));
            json!({ "kind": kind, "mediaType": media_type, "fields": fields.collect_vec() })
        });
        let kinds = |cases: &[Case]| cases.iter().map(|case| (case.key.to_string(), case.kind())).collect::<Value>();
        let (results, stream) = match &self.results {
            Results::One(case) => (kinds(slice::from_ref(case)), None),
            Results::Several(cases) => (kinds(cases), None),
            Results::Stream { key, media_type, items } => (kinds(&[]), Some(json!({ "status": key.to_string(), "mediaType": media_type, "events": items.rows() }))),
        };
        json!({
            "method": self.method.as_str(),
            "path": self.path,
            "parameters": parameters.collect_vec(),
            "body": body,
            "accept": self.accept,
            "results": results,
            "failures": kinds(&self.failures),
            "stream": stream,
        })
    }
}

// --- [VALUES]

#[derive(Debug, Clone, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase", const_into_str)]
pub(crate) enum Content {
    Json(Schema),
    Text(Schema),
    Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Schema {
    direction: Direction,
    reference: Reference,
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
    pub(crate) schema: Schema,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase", const_into_str)]
pub(crate) enum Location {
    Path,
    Query,
    Header,
    Cookie,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase", const_into_str)]
pub(crate) enum Encoding {
    Delimited,
    Exploded,
    Verbatim,
    Json,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Body {
    pub(crate) description: Option<String>,
    pub(crate) is_required: bool,
    pub(crate) media_type: String,
    pub(crate) content: RequestContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RequestContent {
    Whole(Content),
    Form(FormEncoding, Vec<Field>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase", const_into_str)]
pub(crate) enum FormEncoding {
    Form,
    Multipart,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Field {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) is_required: bool,
    pub(crate) is_repeated: bool,
    pub(crate) media_type: Option<String>,
    pub(crate) content: Content,
}

// --- [ANSWERS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Results {
    One(Case),
    Several(Vec<Case>),
    Stream { key: Key, media_type: String, items: Items },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Items {
    Lines(Schema),
    Events(Content),
    Cases(Vec<Case>),
}

impl Items {
    fn rows(&self) -> Value {
        match self {
            Self::Lines(_) => Value::Null,
            Self::Events(content) => json!([[null, content.into_str()]]),
            Self::Cases(cases) => {
                let described = cases.iter().filter(|case| case.key != Key::UnrecognizedEvent);
                described.map(|case| json!([if let Key::Event(name) = &case.key { Some(name) } else { None }, case.kind()])).collect()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Case {
    pub(crate) key: Key,
    pub(crate) description: String,
    pub(crate) content: Option<Content>,
}

impl Case {
    fn kind(&self) -> &'static str { self.content.as_ref().map_or("none", Content::into_str) }

    pub(crate) fn name(&self) -> String {
        match &self.key {
            Key::Status(status) => status.name(),
            Key::Event(name) => pascal(name),
            Key::OtherEvent => "Default".to_owned(),
            Key::UnrecognizedEvent => "Unrecognized".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Key {
    Status(Status),
    Event(String),
    OtherEvent,
    UnrecognizedEvent,
}

impl fmt::Display for Key {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status(status) => write!(out, "{status}"),
            Self::Event(name) => out.write_str(name),
            Self::OtherEvent | Self::UnrecognizedEvent => out.write_str("message"),
        }
    }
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

    fn has_content(self) -> bool { !matches!(self, Self::Code(StatusCode::NO_CONTENT | StatusCode::RESET_CONTENT | StatusCode::NOT_MODIFIED)) }

    const fn class(self) -> Option<u16> {
        match self {
            Self::Code(code) => Some(code.as_u16() / 100),
            Self::Class(class) => Some(class),
            Self::Default => None,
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

// --- [OMISSIONS]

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

// --- [CLIENTS]

pub(crate) struct Spelling {
    pub(crate) taken: &'static [&'static str] = &[],
    pub(crate) name: fn(&str) -> String,
    pub(crate) body: &'static str,
    pub(crate) field: &'static str,
    pub(crate) file: &'static str,
    pub(crate) list: Option<&'static str> = None,
    pub(crate) has_flat_forms: bool = false,
}

pub(crate) struct Argument<'api> {
    pub(crate) field: types::Field,
    pub(crate) described: Described<'api>,
}

pub(crate) enum Described<'api> {
    Parameter(&'api Parameter),
    Body(&'api Body),
    Field(FormEncoding, &'api Field),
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

    pub(crate) fn annotation(&self, Schema { direction, reference }: &Schema) -> &Type {
        let annotations = match direction {
            Direction::Sent => &self.requests,
            Direction::Received => &self.answers,
        };
        annotations.get(reference).unwrap_or(&Type(Shape::Any))
    }

    pub(crate) fn value(&self, content: &Content, bytes: &str) -> Type {
        match content {
            Content::Json(schema) | Content::Text(schema) => self.annotation(schema).clone(),
            Content::Bytes => Type(Shape::Named(bytes.to_owned())),
        }
    }

    // --- [ARGUMENTS]

    pub(crate) fn arguments<'api>(&mut self, operation: &'api Operation, spelling: &Spelling) -> Vec<Argument<'api>> {
        let sent = operation.body.as_ref().map_or_default(|body| self.sent(&operation.name, body, spelling));
        let parameters = operation.parameters.iter().map(|parameter| {
            let Parameter { argument, description, is_required, schema, .. } = parameter;
            let field = types::Field::new(argument.clone(), description.clone(), *is_required, self.annotation(schema).clone());
            Argument { field, described: Described::Parameter(parameter) }
        });
        let arguments = parameters.chain(sent).collect_vec();
        let names = unique_names(spelling.taken.iter().copied(), arguments.iter().map(|argument| (spelling.name)(&argument.field.key)));
        iter::zip(names, arguments).map(|(key, Argument { field, described })| Argument { field: types::Field { key, ..field }, described }).collect()
    }

    fn sent<'api>(&mut self, operation: &str, body: &'api Body, spelling: &Spelling) -> Vec<Argument<'api>> {
        let Body { description, is_required, content, .. } = body;
        let annotation = match content {
            RequestContent::Whole(content) => self.value(content, spelling.body),
            RequestContent::Form(encoding, fields) if spelling.has_flat_forms => {
                let fields = fields.iter().map(|described| (self.field(*encoding, described, spelling), Described::Field(*encoding, described)));
                return fields.map(|(field, described)| Argument { field: types::Field { is_required: *is_required && field.is_required, ..field }, described }).collect();
            }
            RequestContent::Form(encoding, fields) => {
                let record = types::Body::Record { fields: fields.iter().map(|field| self.field(*encoding, field, spelling)).collect(), others: Others::Allowed };
                let name = self.name(&format!("{}Form", pascal(operation)));
                self.types.declarations.insert(name.clone(), Declaration { description: description.clone(), is_generic: false, union: None, body: record });
                Type(Shape::Named(name))
            }
        };
        let field = types::Field::new("body".to_owned(), description.clone(), *is_required, annotation);
        vec![Argument { field, described: Described::Body(body) }]
    }

    fn field(&self, encoding: FormEncoding, Field { name, description, is_required, is_repeated, content, .. }: &Field, spelling: &Spelling) -> types::Field {
        let item = match encoding {
            FormEncoding::Form => self.value(content, spelling.field),
            FormEncoding::Multipart => self.value(content, spelling.file),
        };
        let annotation = match spelling.list {
            _ if !is_repeated => item,
            Some(name) => Type(Shape::Applied { name: name.to_owned(), argument: Box::new(item) }),
            None => Type(Shape::List { item: Box::new(item), is_filled: false }),
        };
        types::Field::new(name.clone(), description.clone(), *is_required, annotation)
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use documents::Documents;
pub use documents::Place;
