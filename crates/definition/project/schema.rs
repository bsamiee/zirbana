use schemars::Schema;
use schemars::transform::Transform;
use serde::{Deserialize, Serialize};

// --- [VALUES] --------------------------------------------------------------------------

pub const EXTENSION: &str = "x-builder";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    Shared { tag: &'text str, omit: &'text str },
    Kind {
        word: &'text str,
        part: &'text str,
    },
    Key {
        field: &'text str,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<&'text str>,
    },
    Attach {
        reference: &'text str,
        implied: &'text str,
    },
    Uncalled(&'text str),
}

impl Transform for Annotation<'_> {
    #[expect(clippy::expect_used, reason = "An annotation holds text, lists of text, and unit words alone, each of which JSON writes")]
    fn transform(&mut self, schema: &mut Schema) { schema.insert(EXTENSION.to_owned(), serde_json::to_value(&*self).expect("an annotation JSON writes")); }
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
            Some((provider, name)) => (format!("zirbana/{provider}"), name),
            None => ("zirbana".to_owned(), tag.as_str()),
        };
        Annotation::Builder { name, module: &module, positional: positional.to_vec() }.transform(schema);
    }
}
