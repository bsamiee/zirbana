use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use schemars::{Schema, transform::Transform};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::resource::connection::Encoding;

// --- [VALUES] --------------------------------------------------------------------------

pub const EXTENSION: &str = "x-builder";
pub const GROUP: &str = "x-group";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Declared<const FIELD: usize> {
    type Value;

    fn default() -> Self::Value;
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Annotation<'text> {
    #[serde(borrow)]
    Builder(Vec<&'text str>),
    Version,
    Tree,
    Public,
    Unnamed,
    Outputs(BTreeMap<String, Outputs>),
    Rows(&'text str),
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
    Recorded {
        module: &'text str,
        bound: BTreeSet<String>,
        kinds: BTreeMap<String, Outputs>,
    },
}

impl Transform for Annotation<'_> {
    #[expect(clippy::expect_used, reason = "An annotation holds text, lists of text, and unit words alone, each of which JSON writes")]
    fn transform(&mut self, schema: &mut Schema) { schema.insert(EXTENSION.to_owned(), serde_json::to_value(&*self).expect("an annotation JSON writes")); }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outputs {
    pub segment: String,
    pub fields: BTreeMap<String, Encoding>,
}

macro_rules! record {
    attr(managed $(, $($derive:tt)+)?) { $(#[$attr:meta])* $vis:vis struct $name:ident $(<$($param:ident $(= $argument:ty)?),+ $(,)?>)? { $($fields:tt)* } } => {
        #[$crate::schema::record($($($derive)+)?)]
        $(#[$attr])*
        $vis struct $name $(<$($param $(= $argument)?),+>)? {
            $($fields)*
            #[serde(flatten)]
            pub origin: $crate::reference::Origin = $crate::reference::Origin::Create,
            #[serde(flatten)]
            pub options: $crate::reference::ResourceOptions = $crate::reference::ResourceOptions { .. },
        }
    };
    attr(Default $(, $derive:path)*) { $(#[$attr:meta])* $vis:vis struct $($shape:tt)* } => {
        $crate::schema::record! { @derive (Default $(, $derive)*) $(#[$attr])* #[serde(default)] $vis struct $($shape)* }
    };
    attr($($derive:path),*) { $(#[$attr:meta])* $vis:vis struct $name:ident $(<$($param:ident $(= $argument:ty)?),+ $(,)?>)? {
        $($(#[$rule:meta])* $seen:vis $field:ident: $type:ty $(= $default:expr)?),* $(,)?
    } } => {
        ::pastey::paste! {
            $crate::schema::record! { @derive ($($derive),*) $(#[$attr])* $vis struct $name $(<$($param $(= $argument)?),+>)? {
                $($(#[$rule])* $(#[serde(default = "<" $name " as crate::schema::Declared<" ${index(1)} ">>::default")] ${ignore($default)})? $seen $field: $type $(= $default)?),*
            } }
        }
        $($(impl $crate::schema::Declared<{ ${index(1)} }> for $name {
            type Value = $type;

            fn default() -> $type { $default }
        })?)*
    };
    attr($($derive:path),*) { $($shape:tt)* } => { $crate::schema::record! { @derive ($($derive),*) $($shape)* } };
    (@derive ($($derive:path),*) $($shape:tt)*) => {
        #[serde_with::skip_serializing_none]
        #[serde_with::serde_as]
        #[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize, schemars::JsonSchema, $crate::Rewrite $(, $derive)*)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        $($shape)*
    };
}

macro_rules! words {
    attr($($derive:path),*) { $($shape:tt)* } => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize, serde::Serialize, schemars::JsonSchema, derive_more::Display, $crate::Rewrite $(, $derive)*)]
        #[serde(rename_all = "kebab-case")]
        #[display(rename_all = "kebab-case")]
        $($shape)*
    };
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn builder(positional: &[&'static str]) -> Annotation<'static> { Annotation::Builder(positional.to_vec()) }

pub(crate) fn group(name: &'static str) -> impl Transform {
    move |schema: &mut Schema| {
        let properties = schema.get_mut("properties").and_then(Value::as_object_mut).into_iter().flat_map(Map::values_mut).filter_map(Value::as_object_mut);
        properties.for_each(|property| drop(property.insert(GROUP.to_owned(), name.into())));
    }
}

pub(crate) fn exemplify(schema: &mut Schema, sentence: &str) {
    let stated = sentence.split_once("such as `").map(|(_, stated)| iter::once(", ").chain(stated.split('`')).tuples::<(_, _)>());
    let examples = stated.map(|stated| stated.take_while(|(before, _)| [", ", " or "].contains(before)).map(|(_, example)| example).collect_vec());
    examples.into_iter().for_each(|examples| drop(schema.insert("examples".to_owned(), json!(examples))));
}

pub(crate) fn exemplify_described(schema: &mut Schema) {
    let is_open = schema.get("type").is_some_and(|word| word == "string") && schema.get("examples").is_none();
    let sentence = schema.get("description").and_then(Value::as_str).filter(|_| is_open).map(str::to_owned);
    sentence.into_iter().for_each(|sentence| exemplify(schema, &sentence));
}

pub(crate) fn omit_null(schema: &mut Schema) {
    let required = schema.get("required").and_then(Value::as_array).cloned().unwrap_or_default();
    let optional = schema.get_mut("properties").and_then(Value::as_object_mut).into_iter().flatten().filter(|(name, _)| !required.iter().any(|field| field == name.as_str()));
    optional.filter_map(|(_, property)| property.as_object_mut()).for_each(|property| {
        let is_null = |form: &Value| form.is_null() || form == "null" || form.get("type").is_some_and(|word| word == "null");
        property.retain(|keyword, value| keyword != "default" || !value.is_null());
        for keyword in ["type", "enum", "anyOf"] {
            let Some(Value::Array(forms)) = property.get_mut(keyword) else { continue };
            forms.retain(|value| !is_null(value));
            match (keyword, forms.as_mut_slice()) {
                ("type", [word]) => {
                    let word = core::mem::take(word);
                    drop(property.insert(keyword.to_owned(), word));
                }
                ("anyOf", [Value::Object(subschema)]) => {
                    let subschema = core::mem::take(subschema);
                    property.remove(keyword);
                    let outer = core::mem::replace(property, subschema);
                    property.extend(outer);
                }
                _ => (),
            }
        }
    });
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use record;
pub(crate) use words;
