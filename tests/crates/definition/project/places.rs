use core::num::NonZero;

use serde_json::{Value, json};
use serde_path_to_error::Error;
use zirbana::diagnostics::{SourceMap, SourcePosition};
use zirbana::errors::{Pointer, Segment};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Places {
    every: Vec<Pointer>,
    pub refused: Vec<Pointer>,
    pub related: Vec<Pointer>,
}

impl Places {
    #[must_use]
    pub fn of(marked: &Value) -> (Value, Self) {
        let mut places = Self::default();
        let document = places.visit(marked, Pointer::default());
        (document, places)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Pointer> { self.every.iter() }

    pub fn map(&self) -> Result<SourceMap, Error<serde_json::Error>> {
        let rows = self.every.iter().zip(1_u32..).map(|(place, line)| json!([place, "backend.ts", line])).collect::<Vec<_>>();
        SourceMap::read(json!(rows).to_string().as_bytes())
    }

    #[must_use]
    pub fn found(&self, position: Option<&SourcePosition>) -> Option<&Pointer> { self.every.get(usize::try_from(NonZero::get(position?.1)).ok()?.checked_sub(1)?) }

    fn visit(&mut self, value: &Value, place: Pointer) -> Value {
        match value {
            Value::Object(fields) if let Some(marked) = fields.get("refused") => {
                self.refused.push(place.clone());
                self.visit(marked, place)
            }
            Value::Object(fields) if let Some(marked) = fields.get("related") => {
                self.related.push(place.clone());
                self.visit(marked, place)
            }
            Value::Object(fields) => {
                self.every.push(place.clone());
                fields.iter().map(|(key, field)| (key.clone(), self.visit(field, place.join([Segment::Key(key.clone())])))).collect()
            }
            Value::Array(items) => {
                self.every.push(place.clone());
                items.iter().enumerate().map(|(index, item)| self.visit(item, place.join([Segment::Index(index)]))).collect()
            }
            _ => {
                self.every.push(place);
                value.clone()
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn at<'document>(document: &'document Value, place: &Pointer) -> Option<&'document Value> {
    place.0.iter().try_fold(document, |held, step| match step {
        Segment::Index(index) => held.get(index),
        Segment::Key(key) => held.get(key),
    })
}

pub fn replaced(document: &Value, place: &Pointer, value: Value) -> Result<Value, String> {
    let mut changed = document.clone();
    let held = place.0.iter().try_fold(&mut changed, |held, step| match step {
        Segment::Index(index) => held.get_mut(index),
        Segment::Key(key) => held.get_mut(key),
    });
    *held.ok_or_else(|| format!("nothing stands at {place}"))? = value;
    Ok(changed)
}
