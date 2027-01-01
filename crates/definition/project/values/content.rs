use core::{fmt, iter};
use std::borrow::Cow;

use base64::{Engine, engine::general_purpose::STANDARD_PAD_INDIFFERENT};
use itertools::Itertools;
use serde_json::Value;

use crate::app::process::AppProcess;
use crate::errors::{Refusal, Site};
use crate::names::{Hostname, Name, VariableName};
use crate::overrides::{EndpointAuthority, EndpointField};
use crate::reference::{Address, RecordedAddress};
use crate::resource::connection::{Connection, Encoding, Property};
use crate::values::{Output, SettingValue, Tree};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SOURCES]

#[derive(Debug, Clone)]
pub enum Source<'document> {
    Literal(&'document SettingValue),
    Secret(Cow<'document, VariableName>),
    Field(Field<'document>),
    Authority(Connection<'document>),
}

impl Source<'_> {
    fn encoding(&self) -> Encoding {
        match self {
            Self::Literal(literal) => Encoding::from(*literal),
            Self::Secret(_) => Encoding::Secret,
            Self::Field(field) => field.encoding,
            Self::Authority(_) => Encoding::Text,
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
    Connection(Connection<'document>),
    Process { address: &'document Address, process: AppProcess<'document> },
    Container(&'document Address),
    Machine { address: &'document Address, name: &'document Name },
    Computer,
    Route { address: &'document Address, hostname: &'document Hostname },
    Granted(&'document RecordedAddress),
}

// --- [CONTENTS]

#[derive(Debug, Clone)]
pub struct Content<'document> {
    pub at: Site,
    pub(crate) form: Form<'document>,
    pub encoding: Encoding,
}

impl<'document> Content<'document> {
    pub(crate) fn new(at: Site, form: Form<'document>) -> Self {
        let text = if form.parts().all(Self::is_public) { Encoding::Text } else { Encoding::Secret };
        let encoding = match &form {
            Form::Source(source) => source.encoding(),
            Form::Endpoint(field) => field.interface.attributes(field.property).encoding,
            Form::Join(_) | Form::Json(_) | Form::Toml(_) | Form::Base64(_) => text,
        };
        Self { at, form, encoding }
    }

    pub const fn source(&self) -> Option<&Source<'document>> { if let Form::Source(source) = &self.form { Some(source) } else { None } }
    pub fn sources(&self) -> impl Iterator<Item = (&Site, &Source<'document>)> { self.parts().filter_map(|part| Some((&part.at, part.source()?))) }
    pub fn fields(&self) -> impl Iterator<Item = Field<'document>> { self.sources().filter_map(|(_, source)| if let Source::Field(field) = source { Some(*field) } else { None }) }
    pub fn secrets(&self) -> impl Iterator<Item = &VariableName> { self.sources().filter_map(|(_, source)| if let Source::Secret(name) = source { Some(&**name) } else { None }) }
    pub fn is_public(&self) -> bool { self.encoding.is_public() && self.form.parts().all(Self::is_public) }

    pub fn authorities(&self) -> impl Iterator<Item = &EndpointAuthority<'document>> {
        self.parts().filter_map(|part| if let Form::Endpoint(field) = &part.form { field.authority.as_deref() } else { None })
    }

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

    pub(crate) const fn integer(&self) -> Option<i64> { if let Form::Source(Source::Literal(SettingValue::Integer(number))) = self.form { Some(*number) } else { None } }
    pub(crate) fn mismatch(&self, expected: Encoding) -> String { format!("this is {}, where {expected} belongs", self.encoding) }
    pub(crate) fn beside(&self, other: &Self) -> Result<Encoding, String> { if self.integer().is_some() { self.fits(other.encoding) } else { other.fits(self.encoding) } }

    pub(crate) fn fits(&self, expected: Encoding) -> Result<Encoding, String> {
        match (expected, self.integer()) {
            (Encoding::Port, Some(number)) if !(1..=i64::from(u16::MAX)).contains(&number) => Err(format!("`{number}` is no port, which is a whole number from 1 to {}", u16::MAX)),
            (Encoding::Port, Some(_)) => Ok(Encoding::Port),
            _ => expected.shared(self.encoding).ok_or_else(|| self.mismatch(expected)),
        }
    }

    pub(crate) fn undecodable(&self) -> Option<String> {
        match (&self.form, self.encoding) {
            (Form::Source(Source::Literal(SettingValue::Text(text))), _) => decode(text).err().map(str::to_owned),
            (_, Encoding::Text | Encoding::Secret) => None,
            (_, encoding @ (Encoding::Port | Encoding::Integer | Encoding::Flag)) => Some(format!("`base64` reads text, and this is {encoding}")),
        }
    }

    fn parts(&self) -> Box<dyn Iterator<Item = &Self> + '_> { Box::new(iter::once(self).chain(self.form.parts().flat_map(Self::parts))) }

    fn json<E: From<Refusal>>(&self, read: &impl Fn(&Site, &Source<'document>) -> Result<Option<String>, E>, null: &impl Fn(&Self) -> Result<Value, E>) -> Result<Value, E> {
        let Some(text) = self.text(read)? else { return null(self) };
        match self.encoding {
            Encoding::Text | Encoding::Secret => Ok(Value::String(text)),
            encoding @ (Encoding::Port | Encoding::Integer | Encoding::Flag) => text.parse().map_err(|_| self.refuse(format!("needs {encoding}, and its supplier answered with text"))),
        }
    }

    fn refuse<E: From<Refusal>>(&self, reason: impl Into<String>) -> E { self.at.clone().refuse(reason).into() }
}

impl fmt::Display for Content<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.form {
            Form::Source(Source::Literal(literal)) => write!(out, "literal {}", Encoding::from(*literal).to_string().trim_start_matches("a ")),
            Form::Source(Source::Secret(name)) => write!(out, "secret `{name}`"),
            Form::Source(Source::Field(field)) => write!(out, "{}", field.output),
            Form::Source(Source::Authority(connection)) => write!(out, "file of the certificate authority of `{}` of `{}`", connection.key, connection.app.id),
            Form::Join(parts) => write!(out, "join of [{}]", parts.iter().format(", ")),
            Form::Json(tree) => write!(out, "JSON of {tree}"),
            Form::Toml(tree) => write!(out, "TOML of {tree}"),
            Form::Base64(encoded) => write!(out, "bytes of {encoded}"),
            Form::Endpoint(field) => write!(out, "{field}"),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Form<'document> {
    Source(Source<'document>),
    Join(Vec<Content<'document>>),
    Json(Box<Tree<Content<'document>>>),
    Toml(Box<Tree<Content<'document>>>),
    Base64(Box<Content<'document>>),
    Endpoint(EndpointField<'document>),
}

impl<'document> Form<'document> {
    fn parts(&self) -> Box<dyn Iterator<Item = &Content<'document>> + '_> {
        match self {
            Self::Source(_) => Box::new(iter::empty()),
            Self::Join(parts) => Box::new(parts.iter()),
            Self::Json(tree) | Self::Toml(tree) => tree.leaves(),
            Self::Base64(encoded) => Box::new(iter::once(&**encoded)),
            Self::Endpoint(field) => Box::new(iter::chain([&*field.value], field.authority.as_ref().filter(|_| field.property != Property::Authority).map(|authority| &authority.certificate))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decode(text: &str) -> Result<Vec<u8>, &'static str> {
    let encoded = text.split_ascii_whitespace().collect::<String>();
    STANDARD_PAD_INDIFFERENT.decode(encoded).map_err(|_| "the text is not Base64")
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
