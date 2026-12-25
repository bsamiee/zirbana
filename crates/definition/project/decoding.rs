use core::iter;
use std::borrow::Cow;

use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::de::{DeserializeOwned, Error, IntoDeserializer, MapAccess};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};
use serde_path_to_error::Track;
use serde_untagged::UntaggedEnumVisitor;
use serde_with::DeserializeAs;

// --- [TYPES] ---------------------------------------------------------------------------

struct Strict(Value);

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("JSON")
            .unit(|| Ok(Self(Value::Null)))
            .bool(|flag| Ok(Self(flag.into())))
            .i64(|number| Ok(Self(number.into())))
            .u64(|number| Ok(Self(number.into())))
            .f64(|number| Ok(Self(number.into())))
            .string(|text| (!text.contains('\0')).then(|| Self(text.into())).ok_or_else(|| Error::custom("the text holds a NUL character")))
            .seq(|items| items.deserialize::<Vec<Self>>().map(|items| Self(items.into_iter().map(|Self(item)| item).collect())))
            .map(|mut entries| {
                let fields = iter::from_fn(|| entries.next_entry::<String, Self>().transpose()).try_fold(Map::new(), |mut held, entry| {
                    let (key, Self(value)) = entry?;
                    let refused = match key.as_str() {
                        text if text.contains('\0') => Some("a key holds a NUL character".to_owned()),
                        text => held.contains_key(text).then(|| format!("duplicate key `{text}`")),
                    };
                    held.insert(key, value);
                    refused.map_or(Ok(held), |reason| Err(Error::custom(reason)))
                });
                fields.map(|fields| Self(Value::Object(fields)))
            })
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

pub fn read<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let Strict(value) = serde_path_to_error::deserialize(&mut json).map_err(reworded)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    serde_path_to_error::deserialize(value).map_err(reworded)
}

fn reworded(failure: serde_path_to_error::Error<serde_json::Error>) -> serde_path_to_error::Error<serde_json::Error> {
    let path = failure.path().clone();
    let source = failure.into_inner();
    let text = source.to_string();
    let message = text.strip_suffix(&format!(" at line {} column {}", source.line(), source.column())).unwrap_or(&text);
    serde_path_to_error::Error::new(path, if source.is_data() { Error::custom(mismatch(message)) } else { source })
}

fn mismatch(message: &str) -> Cow<'_, str> {
    let word = message.strip_prefix("unknown variant `").and_then(|rest| rest.rsplit_once("`, expected "));
    let form = message.strip_prefix("invalid ").and_then(|rest| rest.split_once(": ")).and_then(|(fault, rest)| Some((fault, rest.rsplit_once(", expected ")?)));
    match (word, form) {
        (Some((found, words)), _) if found.chars().all(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '.' | '-' | '_')) => format!("unknown word `{found}`, expected {words}").into(),
        (Some((_, words)), _) => format!("unknown word, expected {words}").into(),
        (None, Some((_, (_, "newtype variant" | "struct variant" | "tuple variant")))) => "this kind takes options. Write an object with the kind as its one key".into(),
        (None, Some((fault @ ("type" | "value"), (found, expected)))) => format!("found {}, expected {}", found_form(fault, found), expected_form(expected)).into(),
        _ if message == nonempty_collections::Error::Empty.to_string() => "the list is empty. State one item at least".into(),
        _ => message.into(),
    }
}

fn found_form<'text>(fault: &str, found: &'text str) -> &'text str {
    match (fault, found.split(' ').next()) {
        (_, Some("string")) => "text",
        ("type", Some("integer" | "floating")) => "a number",
        (_, Some("integer" | "floating" | "boolean")) => found,
        (_, Some("null" | "unit")) => "`null`",
        (_, Some("map")) => "an object",
        (_, Some("sequence")) => "a list",
        _ => "another form",
    }
}

fn expected_form(expected: &str) -> Cow<'_, str> {
    let positive = expected.strip_prefix("a nonzero ");
    let bits = positive.unwrap_or(expected).strip_prefix('u').and_then(|bits| bits.parse::<u32>().ok());
    match (bits.and_then(|bits| u64::MAX.checked_shr(64_u32.checked_sub(bits)?)), expected) {
        (Some(most), _) => format!("a whole number from {} to {most}", u8::from(positive.is_some())).into(),
        (None, "a string") => "text".into(),
        (None, "i64") => "a whole number".into(),
        (None, "f64") => "a number".into(),
        (None, "a boolean") => "`true` or `false`".into(),
        (None, "a sequence") => "a list".into(),
        (None, "a map") => "an object".into(),
        (None, "unit") => "the word alone, with no options".into(),
        (None, "map with a single key") => "an object with one key, which names its kind".into(),
        (None, "string or map") => "a word, or an object with one key".into(),
        (None, name) if name.starts_with("struct ") => "an object".into(),
        (None, stated) => stated.into(),
    }
}
