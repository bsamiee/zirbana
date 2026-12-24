use itertools::Itertools;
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
    Builder {
        name: &'text str,
        module: &'text str,
        #[serde(borrow)]
        positional: Vec<&'text str>,
    },
    Version,
    Identity,
    Declarations,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
#[expect(clippy::expect_used, reason = "Serde writes a tagged variant as an object requiring its one tag key")]
pub(crate) fn builder(positional: &'static [&'static str]) -> impl Transform {
    move |schema: &mut Schema| {
        let tag = schema.get("required").and_then(Value::as_array).and_then(|tags| tags.iter().exactly_one().ok()?.as_str()).expect("a variant's tag").to_owned();
        let (module, name) = match tag.split_once('.') {
            Some((provider, name)) => (format!("zirbana/{provider}"), name),
            None => ("zirbana".to_owned(), tag.as_str()),
        };
        Annotation::Builder { name, module: &module, positional: positional.to_vec() }.transform(schema);
    }
}
