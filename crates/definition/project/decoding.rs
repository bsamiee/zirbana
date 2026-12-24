use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use schemars::JsonSchema;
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
pub(crate) struct OneOrMore;

impl<'de, T: DeserializeOwned> DeserializeAs<'de, NEVec<T>> for OneOrMore {
    #[expect(clippy::redundant_closure_for_method_calls, reason = "The method's own lifetimes bind too early for the visitor")]
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<NEVec<T>, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("one value, or a list of at least one")
            .string(|word| T::deserialize(word.into_deserializer()).map(NEVec::new))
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn read<'de, T>(bytes: &'de [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'de> {
    let lexical = || serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map(|Lexical| ());
    let named = |failure: serde_path_to_error::Error<serde_json::Error>| match lexical() {
        Ok(()) if failure.inner().is_syntax() => serde_path_to_error::Error::new(failure.path().clone(), Error::custom("expected one kind: a word, or an object with one key")),
        _ => failure,
    };
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut json).map_err(named)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    lexical().map(|()| value)
}
