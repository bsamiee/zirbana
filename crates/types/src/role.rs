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
    Key(&'text str),
    Attach(&'text str),
    Uncalled(&'text str),
}

impl Transform for Role<'_> {
    #[expect(clippy::expect_used, reason = "A role holds text, lists of text, and unit words alone, each of which JSON writes")]
    fn transform(&mut self, schema: &mut Schema) { schema.insert("x-zirbana".to_owned(), serde_json::to_value(&*self).expect("a role JSON writes")); }
}
