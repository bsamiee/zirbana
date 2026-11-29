use schemars::Schema;
use schemars::transform::Transform;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Form;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Fill {
    Version,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Role<'text> {
    Builder {
        name: &'text str,
        module: &'text str,
        #[serde(borrow)]
        positional: Vec<&'text str>,
    },
    Fill(Fill),
    Identity,
    Kind {
        word: &'text str,
        part: &'text str,
    },
    Key(&'text str),
    Attach(&'text str),
    Uncalled(&'text str),
    Forms(Vec<Form>),
}

impl Transform for Role<'_> {
    #[expect(clippy::expect_used, reason = "A role holds text, lists of text, and unit words alone, each of which JSON writes")]
    fn transform(&mut self, schema: &mut Schema) { schema.insert("x-zirbana".to_owned(), serde_json::to_value(&*self).expect("a role JSON writes")); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
#[expect(clippy::expect_used, reason = "Serde writes a tagged variant as its tag alone or as an object requiring its one tag key")]
pub fn builder(positional: &'static [&'static str]) -> impl Transform {
    move |schema: &mut Schema| {
        let tag = match (schema.get("const"), schema.get("required").and_then(Value::as_array).map(Vec::as_slice)) {
            (Some(Value::String(tag)), _) | (None, Some([Value::String(tag)])) => Some(tag.clone()),
            (Some(_) | None, _) => None,
        };
        let tag = tag.expect("a variant's tag");
        let (module, name) = match tag.split_once('.') {
            Some((vendor, name)) => (format!("zirbana/{vendor}"), name),
            None => ("zirbana".to_owned(), tag.as_str()),
        };
        Role::Builder { name, module: &module, positional: positional.to_vec() }.transform(schema);
    }
}
