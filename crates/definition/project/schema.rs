use schemars::Schema;
use schemars::transform::{Transform, transform_subschemas};
use serde::{Deserialize, Serialize};
use serde_json::Value;

// --- [VALUES] --------------------------------------------------------------------------

pub const EXTENSION: &str = "x-builder";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Annotation<'text> {
    #[serde(borrow)]
    Builder(Vec<&'text str>),
    Version,
    Children {
        kind: &'text str,
        implied: &'text str,
    },
    Kind {
        word: &'text str,
        part: &'text str,
    },
    #[serde(borrow)]
    Reference(Vec<&'text str>),
    Key(&'text str),
    Named(&'text str),
    Copied(&'text str),
}

impl Transform for Annotation<'_> {
    #[expect(clippy::expect_used, reason = "An annotation holds text, lists of text, and unit words alone, each of which JSON writes")]
    fn transform(&mut self, schema: &mut Schema) { schema.insert(EXTENSION.to_owned(), serde_json::to_value(&*self).expect("an annotation JSON writes")); }
}

#[derive(Debug, Clone)]
pub(crate) struct OmitNull;

impl Transform for OmitNull {
    fn transform(&mut self, schema: &mut Schema) {
        let required = schema.get("required").and_then(Value::as_array).cloned().unwrap_or_default();
        let optional = schema.get_mut("properties").and_then(Value::as_object_mut).into_iter().flatten().filter(|(name, _)| !required.iter().any(|field| field == name.as_str()));
        optional.filter_map(|(_, property)| property.as_object_mut()).for_each(|property| {
            property.retain(|keyword, value| keyword != "default" || !value.is_null());
            let is_null = |form: &Value| form == "null" || form.get("type").is_some_and(|word| word == "null");
            for keyword in ["type", "enum", "anyOf"] {
                let Some(forms) = property.get_mut(keyword).and_then(Value::as_array_mut) else { continue };
                forms.retain(|form| !form.is_null() && !is_null(form));
                match (keyword, <[_; 1]>::try_from(core::mem::take(forms))) {
                    ("type", Ok([word])) => drop(property.insert(keyword.to_owned(), word)),
                    ("anyOf", Ok([Value::Object(only)])) => {
                        property.remove(keyword);
                        let stated = core::mem::replace(property, only);
                        property.extend(stated);
                    }
                    (_, Ok(only)) => *forms = only.into(),
                    (_, Err(kept)) => *forms = kept,
                }
            }
        });
        transform_subschemas(self, schema);
    }
}

macro_rules! record {
    attr(Default $(, $derive:path)*) { $(#[$attr:meta])* $vis:vis struct $($shape:tt)* } => {
        $crate::schema::record! { @derive (Default $(, $derive)*) $(#[$attr])* #[serde(default)] $vis struct $($shape)* }
    };
    attr($($derive:path),*) { $(#[$attr:meta])* $vis:vis struct $name:ident { $($(#[$rule:meta])* $seen:vis $field:ident: $type:ty $(= $default:expr $(=> $path:literal)?)?),* $(,)? } } => {
        $crate::schema::record! { @derive ($($derive),*) $(#[$attr])* $vis struct $name { $($(#[$rule])* $(#[serde(default $(= $path)?)] ${ignore($default)})? $seen $field: $type $(= $default)?),* } }
    };
    attr($($derive:path),*) { $($shape:tt)* } => { $crate::schema::record! { @derive ($($derive),*) $($shape)* } };
    (@derive ($($derive:path),*) $($shape:tt)*) => {
        #[serde_with::skip_serializing_none]
        #[serde_with::serde_as]
        #[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize, schemars::JsonSchema $(, $derive)*)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        $($shape)*
    };
}

macro_rules! words {
    attr($($derive:path),*) { $($shape:tt)* } => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, serde::Serialize, schemars::JsonSchema, derive_more::Display $(, $derive)*)]
        #[serde(rename_all = "kebab-case")]
        #[display(rename_all = "kebab-case")]
        $($shape)*
    };
}

pub(crate) use record;
pub(crate) use words;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub(crate) fn builder(positional: &[&'static str]) -> Annotation<'static> { Annotation::Builder(positional.to_vec()) }
