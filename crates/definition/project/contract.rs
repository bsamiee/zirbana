use schemars::Schema;
use schemars::transform::Transform;
use serde::{Deserialize, Serialize};

pub const EXTENSION: &str = "x-zirbana";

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
    Key {
        field: &'text str,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<&'text str>,
    },
    Attach(&'text str),
    Uncalled(&'text str),
}

impl Transform for Role<'_> {
    #[expect(clippy::expect_used, reason = "A role holds text, lists of text, and unit words alone, each of which JSON writes")]
    fn transform(&mut self, schema: &mut Schema) { schema.insert(EXTENSION.to_owned(), serde_json::to_value(&*self).expect("a role JSON writes")); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
#[expect(clippy::expect_used, reason = "Serde writes a tagged variant as its tag alone or as an object requiring its one tag key")]
pub(crate) fn builder(positional: &'static [&'static str]) -> impl Transform {
    move |schema: &mut Schema| {
        let tag = schema
            .get("const")
            .and_then(serde_json::Value::as_str)
            .or_else(|| match schema.get("required").and_then(serde_json::Value::as_array).map(Vec::as_slice) {
                Some([value]) => value.as_str(),
                _ => None,
            })
            .expect("a variant's tag")
            .to_owned();
        let (module, name) = match tag.split_once('.') {
            Some((vendor, name)) => (format!("zirbana/{vendor}"), name),
            None => ("zirbana".to_owned(), tag.as_str()),
        };
        Role::Builder { name, module: &module, positional: positional.to_vec() }.transform(schema);
    }
}
