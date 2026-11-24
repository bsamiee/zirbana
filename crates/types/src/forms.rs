//! A value with forms, tagged by its builder's name: a bare word where the form takes no field, else one key holding its fields.

use core::fmt;
use core::marker::PhantomData;

use serde::Deserializer;
use serde::de::{self, MapAccess, Unexpected, Visitor};
use serde_with::DeserializeAs;

/// A value written as a bare word or as one key holding its fields, read with the path of each field kept.
pub trait Forms<'de>: Sized {
    /// What is expected, in words.
    const EXPECTED: &'static str;

    /// The value a bare word states, or the refusal of that word.
    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        Err(E::invalid_type(Unexpected::Str(word), &Self::EXPECTED))
    }

    /// The value the entries of `map` state.
    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de>;
}

/// Reads a value with forms, as the field conversion of each field that holds one.
#[derive(Debug)]
pub struct Formed<T>(PhantomData<T>);

impl<'de, T> Visitor<'de> for Formed<T>
where T: Forms<'de>
{
    type Value = T;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str(T::EXPECTED) }

    fn visit_str<E>(self, v: &str) -> Result<T, E>
    where E: de::Error {
        T::word(v)
    }

    fn visit_map<A>(self, map: A) -> Result<T, A::Error>
    where A: MapAccess<'de> {
        T::entries(map)
    }
}

impl<'de, T> DeserializeAs<'de, T> for Formed<T>
where T: Forms<'de>
{
    fn deserialize_as<D>(deserializer: D) -> Result<T, D::Error>
    where D: Deserializer<'de> {
        deserializer.deserialize_any(Self(PhantomData))
    }
}
