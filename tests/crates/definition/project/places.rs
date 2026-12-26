use serde_json::{Value, json};
use serde_path_to_error::Error;
use zirbana::decoding;
use zirbana::diagnostics::{SourceMap, SourcePosition};
use zirbana::errors::{Pointer, Segment};
use zirbana::project::Version;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Places {
    paths: Vec<Pointer>,
    pub refused: Vec<Pointer>,
    pub related: Vec<Pointer>,
    pub excluded: Vec<(Pointer, Value)>,
}

impl Places {
    pub fn read(marked: &str) -> Result<(Value, Self), Error<serde_json::Error>> {
        decoding::read::<Value>(marked.replace("<version>", Version::VERSION).as_bytes()).map(|document| Self::of(&document))
    }

    #[must_use]
    pub fn of(marked: &Value) -> (Value, Self) {
        let mut places = Self::default();
        let document = places.visit(marked, Pointer::default());
        (document, places)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Pointer> { self.paths.iter() }

    pub fn map(&self) -> Result<SourceMap, Error<serde_json::Error>> {
        let rows = self.paths.iter().zip(1_u32..).map(|(path, line)| json!([path, "backend.ts", line])).collect::<Value>();
        SourceMap::read(rows.to_string().as_bytes())
    }

    #[must_use]
    pub fn found(&self, position: Option<&SourcePosition>) -> Option<&Pointer> { self.paths.get(usize::try_from(position?.1.get() - 1).ok()?) }

    fn visit(&mut self, value: &Value, path: Pointer) -> Value {
        match value {
            Value::Object(fields) if let (Some(admitted), Some(Value::Array(excluded))) = (fields.get("admitted"), fields.get("excluded")) => {
                self.excluded.extend(excluded.iter().map(|invalid| (path.clone(), invalid.clone())));
                self.visit(admitted, path)
            }
            Value::Object(fields) if let Some(refused) = fields.get("refused") => {
                self.refused.push(path.clone());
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
