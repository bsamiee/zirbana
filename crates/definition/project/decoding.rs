use core::{fmt, iter, str::FromStr};
use std::{borrow::Cow, collections::BTreeMap};

use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::de::value::{MapAccessDeserializer, MapDeserializer, SeqDeserializer};
use serde::de::{DeserializeOwned, DeserializeSeed, Error, Expected, IntoDeserializer, MapAccess, Unexpected, Visitor};
use serde::{Deserialize, Deserializer, forward_to_deserialize_any};
use serde_path_to_error::Track;
use serde_untagged::UntaggedEnumVisitor;
use serde_with::DeserializeAs;

use crate::errors::{InvalidValue, prefixed};

// --- [TYPES] ---------------------------------------------------------------------------

enum Json {
    Null,
    Boolean(bool),
    Unsigned(u64),
    Signed(i64),
    Float(f64),
    String(String),
    MapKey(String),
    Array(Vec<Self>),
    Object(Vec<(String, Self)>),
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("JSON")
            .unit(|| Ok(Self::Null))
            .bool(|flag| Ok(Self::Boolean(flag)))
            .u64(|number| Ok(Self::Unsigned(number)))
            .i64(|number| Ok(Self::Signed(number)))
            .f64(|number| Ok(Self::Float(number)))
            .string(|text| Ok(Self::String(text.to_owned())))
            .seq(|items| items.deserialize().map(Self::Array))
            .map(|mut fields| iter::from_fn(|| fields.next_entry().transpose()).collect::<Result<_, _>>().map(Self::Object))
            .deserialize(deserializer)
    }
}

impl IntoDeserializer<'_, JsonError> for Json {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self { self }
}

macro_rules! deserialize_integers {
    ($($method:ident)+) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, JsonError> {
            match self {
                Self::MapKey(text) => text.parse().map(Self::Unsigned).or_else(|_| text.parse().map(Self::Signed)).unwrap_or(Self::String(text)).deserialize_any(visitor),
                held => held.deserialize_any(visitor),
            }
        }
    )+};
}

impl<'de> Deserializer<'de> for Json {
    type Error = JsonError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, JsonError> {
        match self {
            Self::Null => visitor.visit_unit(),
            Self::Boolean(flag) => visitor.visit_bool(flag),
            Self::Unsigned(number) => visitor.visit_u64(number),
            Self::Signed(number) => visitor.visit_i64(number),
            Self::Float(number) => visitor.visit_f64(number),
            Self::String(text) | Self::MapKey(text) if text.contains('\0') => Err(Error::custom("the text holds a NUL character")),
            Self::String(text) | Self::MapKey(text) => visitor.visit_string(text),
            Self::Array(items) => SeqDeserializer::new(items.into_iter()).deserialize_any(visitor),
            Self::Object(fields) => match fields.iter().map(|(key, _)| key).duplicates().next() {
                Some(twice) => Err(Error::custom(format_args!("duplicate key `{twice}`"))),
                None => keyed(fields).deserialize_any(visitor),
            },
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, JsonError> {
        match self {
            Self::Null => visitor.visit_none(),
            held => visitor.visit_some(held),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _: &'static str, visitor: V) -> Result<V::Value, JsonError> { visitor.visit_newtype_struct(self) }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, JsonError> {
        if let Self::Array(_) = self { Err(Error::invalid_type(Unexpected::Seq, &visitor)) } else { self.deserialize_any(visitor) }
    }

    fn deserialize_struct<V: Visitor<'de>>(self, _: &'static str, _: &'static [&'static str], visitor: V) -> Result<V::Value, JsonError> { self.deserialize_map(visitor) }

    fn deserialize_enum<V: Visitor<'de>>(self, _: &'static str, _: &'static [&'static str], visitor: V) -> Result<V::Value, JsonError> {
        match self {
            Self::String(word) | Self::MapKey(word) => visitor.visit_enum(word.into_deserializer()),
            Self::Object(fields) if fields.len() == 1 => visitor.visit_enum(MapAccessDeserializer::new(keyed(fields))),
            held => held.deserialize_any(UntaggedEnumVisitor::new().expecting("an object with one key, which names its kind, or a word alone")),
        }
    }

    deserialize_integers! { deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64 deserialize_u8 deserialize_u16 deserialize_u32 deserialize_u64 }

    forward_to_deserialize_any! { bool i128 u128 f32 f64 char str string bytes byte_buf unit unit_struct seq tuple tuple_struct identifier ignored_any }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct JsonError(String);

impl Error for JsonError {
    fn custom<T: fmt::Display>(message: T) -> Self {
        let message = message.to_string();
        Self(if message == nonempty_collections::Error::Empty.to_string() { "the list is empty. State one item at least".to_owned() } else { message })
    }

    fn invalid_type(found: Unexpected<'_>, expected: &dyn Expected) -> Self {
        match found {
            Unexpected::UnitVariant => Self("this kind takes options. Write an object with the kind as its one key".to_owned()),
            Unexpected::Unsigned(_) | Unexpected::Signed(_) | Unexpected::Float(_) => Self(format!("found a number, expected {}", describe_expected(expected))),
            _ => Self::invalid_value(found, expected),
        }
    }

    fn invalid_value(found: Unexpected<'_>, expected: &dyn Expected) -> Self {
        let found = match found {
            Unexpected::Str(_) | Unexpected::Char(_) | Unexpected::Bytes(_) => "text",
            Unexpected::Unit | Unexpected::Option => "`null`",
            Unexpected::Map => "an object",
            Unexpected::Seq => "a list",
            Unexpected::Bool(_) | Unexpected::Unsigned(_) | Unexpected::Signed(_) | Unexpected::Float(_) => &found.to_string(),
            _ => "another form",
        };
        Self(format!("found {found}, expected {}", describe_expected(expected)))
    }

    fn unknown_variant(found: &str, words: &'static [&'static str]) -> Self {
        let is_word = found.chars().all(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '.' | '-' | '_' | '/'));
        let words = words.iter().format_with(", ", |word, write| write(&format_args!("`{word}`")));
        Self(format!("unknown word{}, expected one of {words}", prefixed(" ", is_word.then(|| format!("`{found}`")))))
    }
}

#[derive(Debug)]
pub(crate) struct OneOrMore;

impl<'de, T: DeserializeOwned> DeserializeAs<'de, NEVec<T>> for OneOrMore {
    #[expect(clippy::redundant_closure_for_method_calls, reason = "The method's own lifetimes bind too early for the visitor")]
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<NEVec<T>, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("one value, or a list of at least one")
            .string(|word| T::deserialize(word.into_deserializer()).map(NEVec::new))
            .map(|fields| fields.deserialize().map(NEVec::new))
            .seq(|items| items.deserialize())
            .deserialize(deserializer)
    }
}

#[derive(JsonSchema)]
#[schemars(untagged, inline)]
#[expect(dead_code, reason = "The schema reads both forms and no code builds one")]
pub(crate) enum Either<A, B> {
    Short(A),
    Full(B),
}

pub(crate) struct Peeked<Fields> {
    pub first: Option<String>,
    pub rest: Fields,
}

impl<'de, Fields: MapAccess<'de>> MapAccess<'de> for Peeked<Fields> {
    type Error = Fields::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error> {
        match self.first.take() {
            Some(key) => seed.deserialize(key.into_deserializer()).map(Some),
            None => self.rest.next_key_seed(seed),
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Self::Error> { self.rest.next_value_seed(seed) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn is_undeclared<O>(_: &O) -> bool { size_of::<O>() == 0 }

pub(crate) fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<T, D::Error> {
    UntaggedEnumVisitor::new().expecting("an object").map(|fields| T::deserialize(MapAccessDeserializer::new(fields))).deserialize(deserializer)
}

pub(crate) fn variables<'de, D: Deserializer<'de>, Name: FromStr<Err = InvalidValue> + Ord, V: Deserialize<'de>>(deserializer: D) -> Result<BTreeMap<Name, V>, D::Error> {
    let stated = BTreeMap::<String, V>::deserialize(deserializer)?;
    stated.into_iter().map(|(name, value)| Ok((name.parse().map_err(Error::custom)?, value))).collect()
}

pub fn read<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let stated = serde_path_to_error::deserialize::<_, Json>(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    serde_path_to_error::deserialize(stated).map_err(|refused| serde_path_to_error::Error::new(refused.path().clone(), Error::custom(refused.into_inner())))
}

fn keyed<'de>(fields: Vec<(String, Json)>) -> MapDeserializer<'de, impl Iterator<Item = (Json, Json)>, JsonError> {
    MapDeserializer::new(fields.into_iter().map(|(key, value)| (Json::MapKey(key), value)))
}

fn describe_expected(expected: &dyn Expected) -> Cow<'static, str> {
    let stated = expected.to_string();
    let (least, kind) = stated.strip_prefix("a nonzero ").map_or((0, stated.as_str()), |kind| (1, kind));
    let whole = |most: u64| format!("a whole number from {least} to {most}").into();
    match kind {
        "u8" => whole(u8::MAX.into()),
        "u16" => whole(u16::MAX.into()),
        "u32" => whole(u32::MAX.into()),
        "u64" | "usize" => whole(u64::MAX),
        "i64" => "a whole number".into(),
        "f64" => "a number".into(),
        "a boolean" => "`true` or `false`".into(),
        "a string" | "path string" => "text".into(),
        "a sequence" => "a list".into(),
        "unit" => "the word alone, with no options".into(),
        _ if kind == "a map" || kind.starts_with("struct ") => "an object".into(),
        _ => stated.into(),
    }
}
