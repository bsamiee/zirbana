use core::iter;

use serde_json::{Deserializer, Value, json};
use serde_path_to_error::Error;
use zirbana::decoding;
use zirbana::diagnostics::{Position, SourceMap};
use zirbana::errors::{Pointer, Segment};
use zirbana::project::Version;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct Places {
    paths: Vec<Pointer>,
    pub(crate) refused: Vec<Pointer>,
    pub(crate) named: Vec<(Pointer, String)>,
    pub(crate) related: Vec<Pointer>,
    pub(crate) excluded: Vec<(Pointer, Value)>,
}

impl Places {
    pub(crate) fn read(marked: &str) -> Result<(Value, Self), Error<serde_json::Error>> {
        let document = serde_path_to_error::deserialize(&mut Deserializer::from_str(&marked.replace("<version>", Version::VERSION)));
        document.map(|document: Value| Self::of(&document))
    }

    pub(crate) fn of(marked: &Value) -> (Value, Self) {
        let mut places = Self::default();
        let document = places.visit(marked, Pointer::default());
        (document, places)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Pointer> { self.paths.iter() }
    pub(crate) fn found(&self, position: Option<&Position>) -> Option<&Pointer> { self.paths.get(usize::try_from(position?.line.get() - 1).ok()?) }

    pub(crate) fn map(&self) -> Result<SourceMap, Error<serde_json::Error>> {
        let rows = self.paths.iter().zip(1_u32..).map(|(path, line)| json!([path, "backend.ts", line])).collect::<Value>();
        decoding::read(rows.to_string().as_bytes())
    }

    fn visit(&mut self, value: &Value, path: Pointer) -> Value {
        match value {
            Value::Object(fields) if let (Some(admitted), Some(Value::Array(excluded))) = (fields.get("admitted"), fields.get("excluded")) => {
                self.excluded.extend(excluded.iter().map(|invalid| (path.clone(), invalid.clone())));
                self.visit(admitted, path)
            }
            Value::Object(fields) if let Some(refused) = fields.get("refused") => {
                let names = fields.get("names").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
                self.refused.extend(iter::repeat_n(path.clone(), names.clone().count().max(1)));
                self.named.extend(names.map(|name| (path.clone(), name.to_owned())));
                self.visit(refused, path)
            }
            Value::Object(fields) if let Some(related) = fields.get("related") => {
                self.related.push(path.clone());
                self.visit(related, path)
            }
            _ => {
                self.paths.push(path.clone());
                match value {
                    Value::Object(fields) => fields.iter().map(|(key, field)| (key.clone(), self.visit(field, path.join([Segment::Key(key.clone())])))).collect(),
                    Value::Array(items) => items.iter().enumerate().map(|(index, item)| self.visit(item, path.join([Segment::Index(index)]))).collect(),
                    _ => value.clone(),
                }
            }
        }
    }
}
