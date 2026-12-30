use core::{fmt, iter};
use std::borrow::Cow;

use base64::{Engine, engine::general_purpose::STANDARD_PAD_INDIFFERENT};
use itertools::Itertools;
use serde_json::Value;

use crate::app::App;
use crate::errors::{Refusal, Site};
use crate::names::{Key, VariableName};
use crate::overrides::{EndpointAuthority, EndpointField};
use crate::reference::{Address, RecordedAddress};
use crate::resource::Request;
use crate::resource::connection::{Encoding, Property};
use crate::values::{Output, SettingValue, Tree};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SOURCES]

#[derive(Debug, Clone)]
pub enum Source<'document> {
    Literal(&'document SettingValue),
    Secret(Cow<'document, VariableName>),
    Field(Field<'document>),
    Authority(&'document App, &'document Key),
}

impl Source<'_> {
    fn encoding(&self) -> Encoding {
        match self {
            Self::Literal(literal) => Encoding::from(*literal),
            Self::Secret(_) => Encoding::Secret,
            Self::Field(field) => field.encoding,
            Self::Authority(..) => Encoding::Text,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Field<'document> {
    pub output: &'document Output,
    pub supplier: Supplier<'document>,
    pub encoding: Encoding,
}

#[derive(Debug, Clone, Copy)]
pub enum Supplier<'document> {
    Connection { app: &'document App, key: &'document Key, request: &'document Request },
    Process(&'document Address),
    Container(&'document Address),
    Machine(&'document Address),
    Route(&'document Address),
    Granted(&'document RecordedAddress),
}

// --- [CONTENTS]

#[derive(Debug, Clone)]
pub struct Content<'document> {
    pub at: Site,
    pub form: Form<'document>,
    pub encoding: Encoding,
}

#[derive(Debug, Clone)]
pub enum Form<'document> {
    Source(Source<'document>),
    Join(Vec<Content<'document>>),
    Json(Box<Tree<Content<'document>>>),
    Toml(Box<Tree<Content<'document>>>),
    Base64(Box<Content<'document>>),
    Endpoint(EndpointField<'document>),
}

impl<'document> Content<'document> {
    pub(crate) fn new(at: Site, form: Form<'document>) -> Self {
        let text = |is_public: bool| if is_public { Encoding::Text } else { Encoding::Secret };
        let encoding = match &form {
            Form::Source(source) => source.encoding(),
            Form::Join(parts) => text(parts.iter().all(Self::is_public)),
            Form::Json(tree) | Form::Toml(tree) => text(tree.leaves().all(Self::is_public)),
            Form::Base64(encoded) => text(encoded.is_public()),
            Form::Endpoint(field) => field.encoding(),
        };
        Self { at, form, encoding }
    }

    // --- [SOURCES]

    pub fn sources(&self) -> Box<dyn Iterator<Item = (&Site, &Source<'document>)> + '_> {
        match &self.form {
            Form::Source(source) => Box::new(iter::once((&self.at, source))),
            Form::Join(parts) => Box::new(parts.iter().flat_map(Self::sources)),
            Form::Json(tree) | Form::Toml(tree) => Box::new(tree.leaves().flat_map(Self::sources)),
            Form::Base64(encoded) => encoded.sources(),
            Form::Endpoint(field) =>
                Box::new(iter::chain(field.content().sources(), field.authority().filter(|_| field.property != Property::Authority).into_iter().flat_map(|held| held.certificate.sources()))),
        }
    }

    pub fn fields(&self) -> impl Iterator<Item = Field<'document>> { self.sources().filter_map(|(_, source)| if let Source::Field(field) = source { Some(*field) } else { None }) }

    pub fn authorities(&self) -> Box<dyn Iterator<Item = &EndpointAuthority<'document>> + '_> {
        match &self.form {
            Form::Source(_) => Box::new(iter::empty()),
            Form::Join(parts) => Box::new(parts.iter().flat_map(Self::authorities)),
            Form::Json(tree) | Form::Toml(tree) => Box::new(tree.leaves().flat_map(Self::authorities)),
            Form::Base64(encoded) => encoded.authorities(),
            Form::Endpoint(field) => Box::new(field.authority().into_iter()),
        }
    }

    pub fn secrets(&self) -> impl Iterator<Item = &VariableName> { self.sources().filter_map(|(_, source)| if let Source::Secret(name) = source { Some(&**name) } else { None }) }

    // --- [ENCODING]

    #[must_use]
    pub fn is_public(&self) -> bool { self.encoding.is_public() && if let Form::Endpoint(field) = &self.form { field.is_public() } else { true } }

    pub(crate) const fn integer(&self) -> Option<i64> { if let Form::Source(Source::Literal(SettingValue::Integer(number))) = self.form { Some(*number) } else { None } }

    pub(crate) fn fits(&self, expected: Encoding) -> Result<Encoding, String> {
        match (expected, self.integer()) {
            (Encoding::Port, Some(number)) if !(1..=i64::from(u16::MAX)).contains(&number) => Err(format!("`{number}` is no port, which is a whole number from 1 to {}", u16::MAX)),
            (Encoding::Port, Some(_)) => Ok(Encoding::Port),
            _ => expected.shared(self.encoding).ok_or_else(|| self.mismatch(expected)),
        }
    }

    pub(crate) fn mismatch(&self, expected: Encoding) -> String { format!("this is {}, where {expected} belongs", self.encoding) }

    pub(crate) fn beside(&self, other: &Self) -> Result<Encoding, String> { if self.integer().is_some() { self.fits(other.encoding) } else { other.fits(self.encoding) } }

    pub(crate) fn undecodable(&self) -> Option<String> {
        match (&self.form, self.encoding) {
            (Form::Source(Source::Literal(SettingValue::Text(text))), _) => decode(text).err().map(str::to_owned),
            (_, Encoding::Text | Encoding::Secret) => None,
            (_, encoding @ (Encoding::Port | Encoding::Integer | Encoding::Flag)) => Some(format!("`base64` reads text, and this is {encoding}")),
        }
    }

    // --- [RENDERING]

    pub fn bytes<E: From<Refusal>>(&self, read: &impl Fn(&Site, &Source<'document>) -> Result<Option<String>, E>) -> Result<Option<Vec<u8>>, E> {
        match &self.form {
            Form::Base64(encoded) => encoded.text(read)?.map(|text| decode(&text).map_err(|reason| self.refuse(reason))).transpose(),
            Form::Source(_) | Form::Join(_) | Form::Json(_) | Form::Toml(_) | Form::Endpoint(_) => Ok(self.text(read)?.map(String::into_bytes)),
        }
    }

    pub fn text<E: From<Refusal>>(&self, read: &impl Fn(&Site, &Source<'document>) -> Result<Option<String>, E>) -> Result<Option<String>, E> {
        match &self.form {
            Form::Source(source) => read(&self.at, source),
            Form::Join(parts) =>
                parts.iter().map(|part| part.text(read)?.ok_or_else(|| part.refuse(format!("{part} is null here, and a join needs the text of each part")))).collect::<Result<_, E>>().map(Some),
            Form::Json(tree) => Ok(Some(tree.json(read, &|_| Ok(Value::Null))?.to_string())),
            Form::Toml(tree) => {
                let table = tree.json(read, &|leaf| Err(leaf.refuse(format!("{leaf} is null here, and TOML has no `null`"))))?;
                toml::to_string(&table).map(Some).map_err(|error| self.refuse(error.to_string()))
            }
            Form::Base64(_) => {
                let text = |bytes| String::from_utf8(bytes).map_err(|_| self.refuse("the decoded bytes are not text. Only a file and a secret that a Dockerfile mounts can hold them"));
                self.bytes(read)?.map(text).transpose()
            }
            Form::Endpoint(field) => field.text(read),
        }
    }

    fn json<E: From<Refusal>>(&self, read: &impl Fn(&Site, &Source<'document>) -> Result<Option<String>, E>, null: &impl Fn(&Self) -> Result<Value, E>) -> Result<Value, E> {
        let Some(text) = self.text(read)? else { return null(self) };
        match self.encoding {
            Encoding::Text | Encoding::Secret => Ok(Value::String(text)),
            encoding @ (Encoding::Port | Encoding::Integer | Encoding::Flag) => text.parse().map_err(|_| self.refuse(format!("needs {encoding}, and its supplier answered with text"))),
        }
    }

    fn refuse<E: From<Refusal>>(&self, reason: impl Into<Box<str>>) -> E { self.at.clone().refuse(reason).into() }
}

impl fmt::Display for Content<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.form {
            Form::Source(Source::Literal(literal)) => write!(out, "literal {}", <&str>::from(*literal).trim_start_matches("a ")),
            Form::Source(Source::Secret(name)) => write!(out, "secret `{name}`"),
            Form::Source(Source::Field(field)) => write!(out, "{}", field.output),
            Form::Source(Source::Authority(app, key)) => write!(out, "file of the certificate authority of `{key}` of `{}`", app.id),
            Form::Join(parts) => write!(out, "join of [{}]", parts.iter().format(", ")),
            Form::Json(tree) => write!(out, "JSON of {tree}"),
            Form::Toml(tree) => write!(out, "TOML of {tree}"),
            Form::Base64(encoded) => write!(out, "bytes of {encoded}"),
            Form::Endpoint(field) => write!(out, "{field}"),
        }
    }
}

impl<'document> Tree<Content<'document>> {
    fn json<E: From<Refusal>>(&self, read: &impl Fn(&Site, &Source<'document>) -> Result<Option<String>, E>, null: &impl Fn(&Content<'document>) -> Result<Value, E>) -> Result<Value, E> {
        match self {
            Self::Object(fields) => fields.iter().map(|(key, value)| Ok((key.clone(), value.json(read, null)?))).collect::<Result<_, E>>().map(Value::Object),
            Self::Array(items) => items.iter().map(|item| item.json(read, null)).collect::<Result<_, E>>().map(Value::Array),
            Self::Number(number) => Ok(Value::Number(number.clone())),
            Self::Null => Ok(Value::Null),
            Self::Leaf(content) => content.json(read, null),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn decode(text: &str) -> Result<Vec<u8>, &'static str> {
    let encoded = text.split_ascii_whitespace().collect::<String>();
    STANDARD_PAD_INDIFFERENT.decode(encoded).map_err(|_| "the text is not Base64")
}
