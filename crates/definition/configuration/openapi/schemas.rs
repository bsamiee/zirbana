use core::ptr;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use zirbana::resource::message::{Form, JsonTypeSet, Reference, Scalar, Subschema};
use zirbana_bindings::messages::{Contract, Direction};
use zirbana_bindings::unique_name;

use crate::openapi::documents::Node;
use crate::openapi::{Omission, Schema};
use crate::reachability::reachable;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DISCRIMINATORS]

struct Tags<'doc> {
    property: &'doc str,
    mapping: Vec<(&'doc str, Node<'doc>)>,
}

impl<'doc> Tags<'doc> {
    fn new(discriminator: &Node<'doc>) -> Result<Self, Omission> {
        let mapping = discriminator.members("mapping")?.into_iter().map(|target| {
            let reference = target.read::<&str>()?;
            let component = target.documents.components("schemas").into_iter().find(|schema| schema.name == reference);
            Ok((target.name, component.map_or_else(|| target.resolve(reference), Ok)?))
        });
        Ok(Self { property: discriminator.require("propertyName")?, mapping: mapping.collect::<Result<_, Omission>>()? })
    }

    fn words(&self, target: &Node<'doc>) -> Result<Option<Vec<&'doc str>>, Omission> {
        let stated = target.composed(&[])?.into_iter().filter_map(|part| part.child("properties")?.child(self.property)).map(|property| property.composed(&[]));
        let is_word = |part: &Node<'doc>| part.value.get("const").is_some() || part.value.get("enum").and_then(Value::as_array).is_some_and(|words| words.len() == 1);
        let is_tagged = stated.flatten_ok().process_results(|mut parts| parts.any(|part| is_word(&part)))?;
        let mapped = self.mapping.iter().filter(|(_, mapped)| mapped.is(target)).map(|(word, _)| *word).collect_vec();
        Ok((!is_tagged).then(|| if mapped.is_empty() { vec![target.name] } else { mapped }))
    }
}

struct Subtypes<'doc> {
    tags: Tags<'doc>,
    schemas: Vec<Node<'doc>>,
}

impl<'doc> Subtypes<'doc> {
    fn new(base: &Node<'doc>) -> Result<Option<Self>, Omission> {
        let discriminator = base.child("discriminator").filter(|_| base.child("anyOf").or(base.child("oneOf")).is_none());
        let Some(tags) = discriminator.map(|discriminator| Tags::new(&discriminator)).transpose()? else { return Ok(None) };
        let extending = base.documents.components("schemas").into_iter().filter(|schema| schema.extends(base, &mut HashSet::new()));
        let schemas = tags.mapping.iter().map(|(_, schema)| schema.clone()).chain(extending).unique_by(|schema| ptr::from_ref(schema.value)).collect_vec();
        Ok((!schemas.is_empty()).then_some(Self { tags, schemas }))
    }
}

// --- [TRANSLATION]

struct Composition<'node, 'doc> {
    root: &'node Node<'doc>,
    hidden: BTreeSet<&'doc str>,
}

pub(super) struct Schemas<'doc> {
    direction: Direction,
    names: HashMap<(*const Value, bool), Reference>,
    taken: BTreeSet<String>,
    pending: Vec<(Reference, Node<'doc>, Option<Subtypes<'doc>>)>,
    definitions: BTreeMap<Reference, Subschema>,
    faults: BTreeMap<Reference, Omission>,
    pub(super) places: BTreeMap<Reference, Subschema>,
}

impl<'doc> Schemas<'doc> {
    pub(super) fn new(direction: Direction) -> Self {
        Self { direction, names: HashMap::new(), taken: BTreeSet::new(), pending: Vec::new(), definitions: BTreeMap::new(), faults: BTreeMap::new(), places: BTreeMap::new() }
    }

    pub(super) fn read(&mut self, node: &Node<'doc>) -> Result<Subschema, Omission> {
        let schema = self.translated(node)?;
        while let Some((reference, node, subtypes)) = self.pending.pop() {
            let definition = match subtypes {
                Some(subtypes) => self.union(&node, subtypes),
                None => self.translated(&node),
            };
            match definition.and_then(|definition| decoded(&node, &definition)) {
                Ok(definition) => drop(self.definitions.insert(reference, definition)),
                Err(fault) => drop(self.faults.insert(reference, fault)),
            }
        }
        self.sound(node, &schema)
    }

    pub(super) fn sound(&self, node: &Node<'doc>, schema: &Value) -> Result<Subschema, Omission> {
        let schema = decoded(node, schema)?;
        let fault = self.reached([&schema]).into_iter().find_map(|reference| self.faults.get(reference)).cloned();
        fault.map_or(Ok(schema), Err)
    }

    fn reached<'used>(&'used self, schemas: impl IntoIterator<Item = &'used Subschema>) -> BTreeSet<&'used Reference> {
        reachable(schemas.into_iter().flat_map(Subschema::references), |reference| self.definitions.get(reference).into_iter().flat_map(Subschema::references))
    }

    // --- [PLACES]

    pub(super) fn define<'token>(&mut self, place: impl IntoIterator<Item = &'token str>, schema: Subschema) -> Schema {
        let reference = Reference::new(place);
        self.places.insert(reference.clone(), schema);
        Schema { direction: self.direction, reference }
    }

    pub(super) fn text(&mut self) -> Schema { self.define(["text"], Form::Scalar(Scalar::String).into()) }

    pub(super) fn complete(&self, places: Vec<BTreeMap<Reference, Subschema>>) -> BTreeMap<Reference, Subschema> {
        let definitions = self.reached(places.iter().flat_map(BTreeMap::values)).into_iter().filter_map(|reference| self.definitions.get_key_value(reference));
        let definitions = definitions.map(|(reference, schema)| (reference.clone(), schema.clone())).collect_vec();
        places.into_iter().flatten().chain(definitions).collect()
    }

    // --- [FORMS]

    pub(super) fn forms(&self, schema: &Subschema) -> Vec<Subschema> { Contract::new(self.direction, &self.definitions).forms(schema) }

    pub(super) fn types(&self, schema: &Subschema) -> JsonTypeSet { self.forms(schema).iter().map(|form| form.form.types()).fold(JsonTypeSet::empty(), JsonTypeSet::union) }

    pub(super) fn is_within(&self, levels: usize, schema: &Subschema) -> bool {
        let is_part_within = |form: &Form| levels.checked_sub(1).is_some_and(|levels| form.parts().into_iter().all(|part| self.is_within(levels, part)));
        self.forms(schema).iter().all(|form| !is_compound(form) || is_part_within(&form.form))
    }

    // --- [KEYWORDS]

    fn translated(&mut self, node: &Node<'doc>) -> Result<Value, Omission> {
        let properties = node.composed(&[])?.into_iter().filter_map(|part| part.child("properties")).flat_map(|properties| properties.children());
        let hidden = properties.filter(|property| self.is_hidden(property)).map(|property| property.name).collect();
        self.part(node, &Composition { root: node, hidden })
    }

    fn is_hidden(&self, property: &Node<'doc>) -> bool {
        let keyword = match self.direction {
            Direction::Sent => "readOnly",
            Direction::Received => "writeOnly",
        };
        let is_stated = |node: &Node<'doc>| node.value.get(keyword) == Some(&Value::Bool(true));
        is_stated(property) || property.target().is_ok_and(|target| target.is_some_and(|target| is_stated(&target)))
    }

    fn part(&mut self, node: &Node<'doc>, composition: &Composition<'_, 'doc>) -> Result<Value, Omission> {
        let Value::Object(_) = node.value else { return Ok(node.value.clone()) };
        let keywords = node.children().into_iter().filter_map(|child| Some(self.keyword(node, &child, composition).transpose()?.map(|value| (extension(child.name), value))));
        let mut schema = keywords.collect::<Result<Map<_, _>, _>>()?;
        Ok(match node.get("nullable")? {
            Some(true) => {
                let description = schema.remove("description");
                json!({ "anyOf": [schema, { "type": "null" }], "description": description })
            }
            Some(false) | None => schema.into(),
        })
    }

    fn keyword(&mut self, schema: &Node<'doc>, node: &Node<'doc>, composition: &Composition<'_, 'doc>) -> Result<Option<Value>, Omission> {
        let Composition { root, hidden } = composition;
        let keyword = node.name;
        Ok(match keyword {
            "const" | "contentEncoding" | "contentMediaType" | "description" | "enum" | "format" | "maxItems" | "maximum" | "minItems" | "minimum" => Some(node.value.clone()),
            "type" => Some(types(schema, node.value)),
            "$ref" => {
                let target = schema.target()?.map(|target| self.refer(target, |subtypes| subtypes.schemas.iter().any(|schema| schema.is(root)))).transpose()?;
                target.map(|reference| reference.to_string().into())
            }
            "$dynamicRef" | "$recursiveRef" => return Err(node.omit("depends on the schema that refers to it, as `$dynamicRef` does. Use `$ref`")),
            "required" => Some(schema.items(keyword)?.into_iter().map(|name| name.value).filter(|name| !name.as_str().is_some_and(|name| hidden.contains(name))).cloned().collect()),
            "properties" => Some(self.fields(schema.members(keyword)?.into_iter().filter(|property| !hidden.contains(property.name)))?),
            "patternProperties" => Some(self.fields(schema.members(keyword)?)?),
            "additionalProperties" | "contentSchema" | "items" | "propertyNames" | "unevaluatedProperties" => Some(self.translated(node)?),
            "prefixItems" => Some(schema.items(keyword)?.iter().map(|item| self.translated(item)).collect::<Result<_, _>>()?),
            "allOf" => Some(schema.items(keyword)?.iter().map(|member| self.part(member, composition)).collect::<Result<_, _>>()?),
            "anyOf" | "oneOf" => {
                let tags = schema.child("discriminator").map(|discriminator| Tags::new(&discriminator)).transpose()?;
                let alternatives = schema.items(keyword)?.into_iter().map(|alternative| match (alternative.target()?, &tags) {
                    _ if is_null(&alternative) => Ok(json!({ "type": "null" })),
                    (Some(target), Some(tags)) => self.tagged(target, tags),
                    (..) => self.part(&alternative, composition),
                });
                Some(alternatives.collect::<Result<_, Omission>>()?)
            }
            "discriminator" if schema.child("anyOf").or(schema.child("oneOf")).is_some() => Some(json!({ "propertyName": node.require::<&str>("propertyName")? })),
            _ => None,
        })
    }

    fn fields(&mut self, fields: impl IntoIterator<Item = Node<'doc>>) -> Result<Value, Omission> {
        fields.into_iter().map(|field| Ok((field.name.to_owned(), self.translated(&field)?))).collect::<Result<Map<_, _>, _>>().map(Value::from)
    }

    // --- [REFERENCES]

    fn refer(&mut self, target: Node<'doc>, is_base: impl Fn(&Subtypes<'doc>) -> bool) -> Result<Reference, Omission> {
        let (name, subtypes) = match Subtypes::new(&target)? {
            Some(subtypes) if is_base(&subtypes) => (format!("{}Base", target.name), None),
            subtypes => (target.name.to_owned(), subtypes),
        };
        let reference = self.names.entry((ptr::from_ref(target.value), subtypes.is_some())).or_insert_with(|| {
            let reference = Reference::definition(&unique_name(&mut self.taken, &name));
            self.pending.push((reference.clone(), target, subtypes));
            reference
        });
        Ok(reference.clone())
    }

    // --- [ALTERNATIVES]

    fn union(&mut self, base: &Node<'doc>, Subtypes { tags, schemas }: Subtypes<'doc>) -> Result<Value, Omission> {
        let members = schemas.into_iter().map(|subtype| self.tagged(subtype, &tags)).collect::<Result<Vec<_>, _>>()?;
        Ok(json!({ "oneOf": members, "discriminator": { "propertyName": tags.property }, "description": base.value.get("description") }))
    }

    fn tagged(&mut self, target: Node<'doc>, tags: &Tags<'doc>) -> Result<Value, Omission> {
        let words = tags.words(&target)?;
        let reference = json!({ "$ref": self.refer(target, |_| true)?.to_string() });
        Ok(match words {
            Some(words) => json!({ "allOf": [reference, { "type": "object", "properties": { tags.property: { "enum": words } }, "required": [tags.property] }] }),
            None => reference,
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) const fn is_compound(schema: &Subschema) -> bool { matches!(schema.form, Form::Array { .. } | Form::Tuple(_) | Form::Object(_)) }

fn decoded(node: &Node<'_>, schema: &Value) -> Result<Subschema, Omission> { Subschema::deserialize(schema).map_err(|refused| node.omit(format_args!("becomes no type: {refused}"))) }

fn extension(keyword: &str) -> String { if keyword.starts_with("content") { format!("x-{keyword}") } else { keyword.to_owned() } }

fn types(schema: &Node<'_>, stated: &Value) -> Value {
    let is_number = schema.value.get("format").and_then(Value::as_str).is_some_and(|format| ["int", "uint", "float", "double", "decimal"].iter().any(|number| format.starts_with(number)));
    match stated {
        Value::Array(words) if is_number && words.iter().any(|word| word == "integer" || word == "number") => words.iter().filter(|word| *word != "string").cloned().collect(),
        stated => stated.clone(),
    }
}

fn is_null(node: &Node<'_>) -> bool { *node.value == json!({ "nullable": true }) || node.value.get("type").is_some_and(|word| word == "null") }
