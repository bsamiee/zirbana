use core::fmt;
use core::marker::PhantomData;

use nonempty_collections::NEVec;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, DeserializeSeed, Error as _, IgnoredAny, IntoDeserializer as _, MapAccess, SeqAccess, Unexpected, Visitor};
use serde::{Deserialize, Deserializer};
use serde_path_to_error::{Error, Track};
use serde_with::DeserializeAs;

use crate::{Command, Refusal, Rule};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Tagged<'de>: Sized {
    const EXPECTED: &'static str;

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        Err(E::invalid_type(Unexpected::Str(word), &Self::EXPECTED))
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de>;

    fn items<A>(_: A) -> Result<Self, A::Error>
    where A: SeqAccess<'de> {
        Err(A::Error::invalid_type(Unexpected::Seq, &Self::EXPECTED))
    }
}

// --- [DECODERS] ------------------------------------------------------------------------

// --- [TAGGED]

#[derive(Debug)]
pub struct ExternallyTagged<T>(PhantomData<T>);

impl<'de, T> Visitor<'de> for ExternallyTagged<T>
where T: Tagged<'de>
{
    type Value = T;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str(T::EXPECTED) }

    fn visit_str<E>(self, v: &str) -> Result<T, E>
    where E: de::Error {
        T::word(v)
    }

    fn visit_map<A>(self, mut map: A) -> Result<T, A::Error>
    where A: MapAccess<'de> {
        let value = T::entries(&mut map)?;
        map.next_key::<IgnoredAny>()?.map_or(Ok(value), |IgnoredAny| Err(A::Error::invalid_length(2, &self)))
    }

    fn visit_seq<A>(self, seq: A) -> Result<T, A::Error>
    where A: SeqAccess<'de> {
        T::items(seq)
    }
}

impl<'de, T> DeserializeAs<'de, T> for ExternallyTagged<T>
where T: Tagged<'de>
{
    fn deserialize_as<D>(deserializer: D) -> Result<T, D::Error>
    where D: Deserializer<'de> {
        deserializer.deserialize_any(Self(PhantomData))
    }
}

// --- [FIELDS]

#[derive(Debug)]
pub struct Object<T>(pub PhantomData<T>);

impl<'de, T> Visitor<'de> for Object<T>
where T: Deserialize<'de>
{
    type Value = T;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str("an object of named fields") }

    fn visit_map<A>(self, map: A) -> Result<T, A::Error>
    where A: MapAccess<'de> {
        T::deserialize(MapAccessDeserializer::new(map))
    }
}

impl<'de, T> DeserializeSeed<'de> for Object<T>
where T: Deserialize<'de>
{
    type Value = T;

    fn deserialize<D>(self, deserializer: D) -> Result<T, D::Error>
    where D: Deserializer<'de> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, T> DeserializeAs<'de, T> for Object<T>
where T: Deserialize<'de>
{
    fn deserialize_as<D>(deserializer: D) -> Result<T, D::Error>
    where D: Deserializer<'de> {
        deserializer.deserialize_map(Self(PhantomData))
    }
}

#[derive(Debug)]
pub struct Word<T>(PhantomData<T>);

impl<'de, T> Visitor<'de> for Word<T>
where T: Deserialize<'de>
{
    type Value = T;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str("a bare word") }

    fn visit_str<E>(self, v: &str) -> Result<T, E>
    where E: de::Error {
        T::deserialize(v.into_deserializer())
    }

    fn visit_u64<E>(self, v: u64) -> Result<T, E>
    where E: de::Error {
        T::deserialize(v.into_deserializer())
    }
}

impl<'de, T> DeserializeAs<'de, T> for Word<T>
where T: Deserialize<'de>
{
    fn deserialize_as<D>(deserializer: D) -> Result<T, D::Error>
    where D: Deserializer<'de> {
        deserializer.deserialize_any(Self(PhantomData))
    }
}

// --- [TEXT]

#[derive(Debug)]
pub struct Text;

impl<'de> DeserializeAs<'de, String> for Text {
    fn deserialize_as<D>(deserializer: D) -> Result<String, D::Error>
    where D: Deserializer<'de> {
        let text = String::deserialize(deserializer)?;
        if text.contains('\0') { Err(D::Error::custom(Refusal::Value { rule: Rule::Text, found: text })) } else { Ok(text) }
    }
}

impl<'de> DeserializeAs<'de, Command> for Text {
    fn deserialize_as<D>(deserializer: D) -> Result<Command, D::Error>
    where D: Deserializer<'de> {
        let words = <Vec<Self> as DeserializeAs<'de, Vec<String>>>::deserialize_as(deserializer)?;
        NEVec::try_from_vec(words).ok_or_else(|| D::Error::invalid_length(0, &"a command of one word at least"))
    }
}

// --- [STRICT]

#[derive(Debug)]
pub struct Strict<T>(pub T);

macro_rules! forwarded {
    ($($method:ident($($argument:ident: $kind:ty),*)),* $(,)?) => {$(
        fn $method<V>(self, $($argument: $kind,)* visitor: V) -> Result<V::Value, Self::Error>
        where V: Visitor<'de> {
            self.0.$method($($argument,)* Strict(visitor))
        }
    )*};
}

macro_rules! visited {
    ($($method:ident($($value:ident: $kind:ty)?)),* $(,)?) => {$(
        fn $method<E>(self, $($value: $kind)?) -> Result<Self::Value, E>
        where E: de::Error {
            self.0.$method($($value)?)
        }
    )*};
}

macro_rules! wrapped {
    ($($method:ident($argument:ident: $access:ident)),* $(,)?) => {$(
        fn $method<A>(self, $argument: A) -> Result<Self::Value, A::Error>
        where A: $access<'de> {
            self.0.$method(Strict($argument))
        }
    )*};
}

impl<'de, D> Deserializer<'de> for Strict<D>
where D: Deserializer<'de>
{
    type Error = D::Error;

    forwarded! {
        deserialize_any(), deserialize_bool(), deserialize_i8(), deserialize_i16(), deserialize_i32(), deserialize_i64(), deserialize_i128(),
        deserialize_u8(), deserialize_u16(), deserialize_u32(), deserialize_u64(), deserialize_u128(), deserialize_f32(), deserialize_f64(),
        deserialize_char(), deserialize_str(), deserialize_string(), deserialize_bytes(), deserialize_byte_buf(), deserialize_option(),
        deserialize_unit(), deserialize_unit_struct(name: &'static str), deserialize_newtype_struct(name: &'static str), deserialize_seq(),
        deserialize_tuple(len: usize), deserialize_tuple_struct(name: &'static str, len: usize), deserialize_map(), deserialize_identifier(),
        deserialize_ignored_any(),
    }

    fn deserialize_struct<V>(self, _: &'static str, _: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error>
    where V: Visitor<'de> {
        self.0.deserialize_map(Strict(visitor))
    }

    fn deserialize_enum<V>(self, _: &'static str, _: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error>
    where V: Visitor<'de> {
        self.0.deserialize_any(Tag(visitor))
    }

    fn is_human_readable(&self) -> bool { self.0.is_human_readable() }
}

impl<'de, V> Visitor<'de> for Strict<V>
where V: Visitor<'de>
{
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.expecting(formatter) }

    visited! {
        visit_bool(v: bool), visit_i8(v: i8), visit_i16(v: i16), visit_i32(v: i32), visit_i64(v: i64), visit_i128(v: i128),
        visit_u8(v: u8), visit_u16(v: u16), visit_u32(v: u32), visit_u64(v: u64), visit_u128(v: u128), visit_f32(v: f32),
        visit_f64(v: f64), visit_char(v: char), visit_str(v: &str), visit_borrowed_str(v: &'de str), visit_string(v: String),
        visit_bytes(v: &[u8]), visit_borrowed_bytes(v: &'de [u8]), visit_byte_buf(v: Vec<u8>), visit_none(), visit_unit(),
    }

    wrapped! { visit_some(deserializer: Deserializer), visit_newtype_struct(deserializer: Deserializer), visit_seq(seq: SeqAccess), visit_map(map: MapAccess) }

    fn visit_enum<A>(self, data: A) -> Result<Self::Value, A::Error>
    where A: de::EnumAccess<'de> {
        self.0.visit_enum(data)
    }
}

impl<'de, S> DeserializeSeed<'de> for Strict<S>
where S: DeserializeSeed<'de>
{
    type Value = S::Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where D: Deserializer<'de> {
        self.0.deserialize(Strict(deserializer))
    }
}

impl<'de, A> SeqAccess<'de> for Strict<A>
where A: SeqAccess<'de>
{
    type Error = A::Error;

    fn next_element_seed<S>(&mut self, seed: S) -> Result<Option<S::Value>, Self::Error>
    where S: DeserializeSeed<'de> {
        self.0.next_element_seed(Strict(seed))
    }

    fn size_hint(&self) -> Option<usize> { self.0.size_hint() }
}

impl<'de, A> MapAccess<'de> for Strict<A>
where A: MapAccess<'de>
{
    type Error = A::Error;

    fn next_key_seed<S>(&mut self, seed: S) -> Result<Option<S::Value>, Self::Error>
    where S: DeserializeSeed<'de> {
        self.0.next_key_seed(seed)
    }

    fn next_value_seed<S>(&mut self, seed: S) -> Result<S::Value, Self::Error>
    where S: DeserializeSeed<'de> {
        self.0.next_value_seed(Strict(seed))
    }

    fn size_hint(&self) -> Option<usize> { self.0.size_hint() }
}

struct Tag<T>(T);

impl<'de, V> Visitor<'de> for Tag<V>
where V: Visitor<'de>
{
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str("a variant's word, or one key naming a variant") }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
    where E: de::Error {
        self.0.visit_enum(v.into_deserializer())
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where A: MapAccess<'de> {
        let value = self.0.visit_enum(Tag(MapAccessDeserializer::new(&mut map)))?;
        map.next_key::<IgnoredAny>()?.map_or(Ok(value), |IgnoredAny| Err(A::Error::invalid_length(2, &"one key naming a variant")))
    }
}

impl<'de, E> de::EnumAccess<'de> for Tag<E>
where E: de::EnumAccess<'de>
{
    type Error = E::Error;
    type Variant = Tag<E::Variant>;

    fn variant_seed<S>(self, seed: S) -> Result<(S::Value, Self::Variant), Self::Error>
    where S: DeserializeSeed<'de> {
        self.0.variant_seed(seed).map(|(tag, variant)| (tag, Tag(variant)))
    }
}

impl<'de, A> de::VariantAccess<'de> for Tag<A>
where A: de::VariantAccess<'de>
{
    type Error = A::Error;

    fn unit_variant(self) -> Result<(), Self::Error> { Err(A::Error::invalid_type(Unexpected::Map, &"a bare word")) }

    fn newtype_variant_seed<S>(self, seed: S) -> Result<S::Value, Self::Error>
    where S: DeserializeSeed<'de> {
        self.0.newtype_variant_seed(Strict(seed))
    }

    fn tuple_variant<V>(self, len: usize, visitor: V) -> Result<V::Value, Self::Error>
    where V: Visitor<'de> {
        self.0.tuple_variant(len, Strict(visitor))
    }

    fn struct_variant<V>(self, fields: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error>
    where V: Visitor<'de> {
        self.0.struct_variant(fields, Strict(visitor))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn read<'de, T>(bytes: &'de [u8]) -> Result<T, Error<serde_json::Error>>
where T: Deserialize<'de> {
    let (mut json, mut track) = (serde_json::Deserializer::from_slice(bytes), Track::new());
    let decoded = T::deserialize(serde_path_to_error::Deserializer::new(Strict(&mut json), &mut track)).and_then(|value| json.end().map(|()| value));
    decoded.map_err(|source| Error::new(track.path(), source))
}
