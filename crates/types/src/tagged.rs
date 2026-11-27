use core::fmt;
use core::marker::PhantomData;

use serde::de::value::MapAccessDeserializer;
use serde::de::{self, DeserializeSeed, Error as _, IgnoredAny, IntoDeserializer as _, MapAccess, SeqAccess, Unexpected, Visitor};
use serde::{Deserialize, Deserializer};
use serde_path_to_error::{Error, Track};
use serde_with::DeserializeAs;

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

pub fn read<'de, T>(bytes: &'de [u8]) -> Result<T, Error<serde_json::Error>>
where T: Deserialize<'de> {
    let (mut json, mut track) = (serde_json::Deserializer::from_slice(bytes), Track::new());
    Object::<T>(PhantomData).deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track)).and_then(|value| json.end().map(|()| value)).map_err(|source| Error::new(track.path(), source))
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
