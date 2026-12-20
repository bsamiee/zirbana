use schemars::Schema;
use schemars::transform::Transform;
use serde::{Deserialize, Serialize};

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
    fn transform(&mut self, schema: &mut Schema) { schema.insert("x-zirbana".to_owned(), serde_json::to_value(&*self).expect("a role JSON writes")); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
#[expect(clippy::expect_used, reason = "Serde writes a tagged variant as its tag alone or as an object requiring its one tag key")]
pub fn builder(positional: &'static [&'static str]) -> impl Transform {
    #[derive(Deserialize)]
    struct Variant {
        #[serde(rename = "const")]
        tag: Option<String>,
        required: Option<(String,)>,
    }
    move |schema: &mut Schema| {
        let Variant { tag, required } = serde_path_to_error::deserialize(schema.as_value()).expect("a variant's tag as text");
        let tag = tag.or_else(|| required.map(|(key,)| key)).expect("a variant's tag");
        let (module, name) = match tag.split_once('.') {
            Some((vendor, name)) => (format!("zirbana/{vendor}"), name),
            None => ("zirbana".to_owned(), tag.as_str()),
        };
        Role::Builder { name, module: &module, positional: positional.to_vec() }.transform(schema);
    }
}
