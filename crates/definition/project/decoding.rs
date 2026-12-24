use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use schemars::json_schema;
use serde::de::{DeserializeOwned, Error, IntoDeserializer};
use serde::{Deserialize, Deserializer};
use serde_path_to_error::Track;
use serde_untagged::UntaggedEnumVisitor;
use serde_with::de::DeserializeAsWrap;
use serde_with::{DeserializeAs, MapPreventDuplicates, Same};

use crate::errors::InvalidValue;

// --- [TYPES] ---------------------------------------------------------------------------

struct Lexical;

impl<'de> Deserialize<'de> for Lexical {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("JSON")
            .unit(|| Ok(Self))
            .bool(|_| Ok(Self))
            .i64(|_| Ok(Self))
            .u64(|_| Ok(Self))
            .f64(|_| Ok(Self))
            .string(|text| if text.contains('\0') { Err(Error::custom(InvalidValue::new("text with no NUL character", text))) } else { Ok(Self) })
            .seq(|items| items.deserialize::<Vec<Self>>().map(|_| Self))
            .map(|entries| entries.deserialize::<DeserializeAsWrap<BTreeMap<String, Self>, MapPreventDuplicates<Same, Same>>>().map(|_| Self))
            .deserialize(deserializer)
    }
}

#[derive(Debug)]
pub(crate) struct Distinct;

impl<'de, T> DeserializeAs<'de, NEVec<T>> for Distinct
where T: Deserialize<'de> + Ord
{
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<NEVec<T>, D::Error> {
        let ordered = NEVec::<T>::deserialize(deserializer)?;
        let unique = ordered.iter().collect::<BTreeSet<_>>();
        (unique.len() == ordered.len().get()).then_some(ordered).ok_or_else(|| D::Error::custom("invalid entry: found duplicate value"))
    }
}

#[derive(Debug)]
pub(crate) struct OneOrDistinct;

impl<'de, T> DeserializeAs<'de, NEVec<T>> for OneOrDistinct
where T: DeserializeOwned + Ord
{
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<NEVec<T>, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("one value, or a list of at least one")
            .string(|word| T::deserialize(word.into_deserializer()).map(NEVec::new))
            .seq(|items| items.deserialize::<DeserializeAsWrap<NEVec<T>, Distinct>>().map(DeserializeAsWrap::into_inner))
            .deserialize(deserializer)
    }
}

macro_rules! schema_as {
    ($($reader:ident as $value:ty $(where $item:ident)? => |$generator:ident| $schema:expr),+ $(,)?) => {$(
        impl$(<$item: schemars::JsonSchema>)? serde_with::schemars_1::JsonSchemaAs<$value> for $reader {
            fn inline_schema() -> bool { true }

            fn schema_name() -> std::borrow::Cow<'static, str> { concat!(stringify!($reader), stringify!($value)).into() }

            fn json_schema($generator: &mut schemars::SchemaGenerator) -> schemars::Schema { $schema }
        }

        impl$(<$item: serde::Serialize + Clone>)? serde_with::SerializeAs<$value> for $reader {
            fn serialize_as<S: serde::Serializer>(source: &$value, serializer: S) -> Result<S::Ok, S::Error> { serde::Serialize::serialize(source, serializer) }
        }
    )+};
}

pub(crate) use schema_as;

schema_as! {
    Distinct as NEVec<T> where T => |generator| json_schema!({ "type": "array", "items": generator.subschema_for::<T>(), "minItems": 1 }),
    OneOrDistinct as NEVec<T> where T => |generator| {
        let one = generator.subschema_for::<T>();
        json_schema!({ "anyOf": [one, { "type": "array", "items": one, "minItems": 1 }] })
    },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn read<'de, T>(bytes: &'de [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'de> {
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map(|Lexical| value)
}
