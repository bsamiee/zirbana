use core::{iter, mem, ptr, slice};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::Itertools;
use nonempty_collections::NEVec;
use petgraph::graphmap::DiGraphMap;
use petgraph::visit::{Dfs, Walker};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use zirbana::resource::message::{Reference, Subschema};
use zirbana_bindings::unique_name;

use crate::openapi::documents::{Documents, Node};
use crate::openapi::{Omission, Reason};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VARIANTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Any,
    List,
    Object,
    Scalar,
    Text,
}

#[derive(Debug, Clone)]
pub(super) struct Variant<'doc>(Vec<Node<'doc>>);

impl<'doc> Variant<'doc> {
    pub(super) fn all(documents: &'doc Documents, node: &Node<'doc>) -> Result<Vec<Self>, Omission> { Self::below(documents, node, &[]) }

    fn below(documents: &'doc Documents, node: &Node<'doc>, above: &[Node<'doc>]) -> Result<Vec<Self>, Omission> {
        (!above.iter().any(|earlier| earlier.is(node))).ok_or_else(|| node.omit(Reason::Circular))?;
        let above = [above, slice::from_ref(node)].concat();
        let below = |part: &Node<'doc>| Self::below(documents, part, &above);
        let parts = documents.target(node)?.into_iter().chain(node.items("allOf")?).map(|part| below(&part)).collect::<Result<Vec<_>, _>>()?;
        let alternatives = [node.items("anyOf")?, node.items("oneOf")?].into_iter().map(|alternatives| {
            let variants = alternatives.iter().filter(|alternative| !is_null(alternative)).map(&below).collect::<Result<Vec<_>, _>>()?;
            Ok(variants.concat())
        });
        let alternatives = alternatives.collect::<Result<Vec<_>, Omission>>()?;
        let parts = parts.into_iter().chain(alternatives).filter(|variants: &Vec<Self>| !variants.is_empty()).collect_vec();
        let together = parts.iter().map(|variants| variants.iter()).multi_cartesian_product();
        Ok(together.map(|variants| Self(iter::once(node).chain(variants.into_iter().flat_map(|variant| &variant.0)).cloned().collect())).collect())
    }

    // --- [KEYWORDS]

    pub(super) fn is(&self, keyword: &str, value: &str) -> bool { self.0.iter().any(|node| node.value.get(keyword).is_some_and(|stated| stated == value)) }

    pub(super) fn has(&self, keyword: &str) -> bool { self.0.iter().any(|node| node.value.get(keyword).is_some()) }

    pub(super) fn child(&self, keyword: &str) -> Option<Node<'doc>> { self.0.iter().find_map(|node| node.child(keyword)) }

    pub(super) fn properties(&self) -> BTreeMap<&'doc str, Vec<Node<'doc>>> {
        self.0.iter().filter_map(|node| node.child("properties")).flat_map(|properties| properties.fields().collect_vec()).into_group_map().into_iter().collect()
    }

    pub(super) fn is_required(&self, property: &str) -> bool { self.0.iter().filter_map(|node| node.value.get("required")?.as_array()).flatten().any(|name| name == property) }

    pub(super) fn words(&self) -> BTreeSet<&'doc str> {
        let stated = self.0.iter().map(|node| node.value).flat_map(|value| value.get("const").into_iter().chain(value.get("enum").and_then(Value::as_array).into_iter().flatten()));
        stated.filter_map(Value::as_str).collect()
    }

    // --- [KINDS]

    pub(super) fn kind(&self) -> Kind {
        let types = self.0.iter().filter_map(|node| node.value.get("type")).flat_map(|stated| stated.as_array().map_or_else(|| vec![stated], |words| words.iter().collect()));
        let types = types.filter_map(Value::as_str).filter(|word| *word != "null").unique().collect_vec();
        match types.as_slice() {
            ["object", ..] => Kind::Object,
            ["array", ..] => Kind::List,
            ["string"] => Kind::Text,
            [_, ..] => Kind::Scalar,
            [] if self.has("properties") || self.has("additionalProperties") => Kind::Object,
            [] if self.has("items") || self.has("prefixItems") => Kind::List,
            [] if self.has("enum") || self.has("const") => Kind::Scalar,
            [] => Kind::Any,
        }
    }

    pub(super) fn is_compound(&self) -> bool { matches!(self.kind(), Kind::List | Kind::Object) }

    pub(super) fn parts(&self) -> Vec<Node<'doc>> {
        match self.kind() {
            Kind::List => self.child("items").into_iter().collect(),
            Kind::Object => self.properties().into_values().flatten().chain(self.child("additionalProperties")).collect(),
            Kind::Any | Kind::Scalar | Kind::Text => Vec::new(),
        }
    }
}

// --- [DISCRIMINATORS]

struct Tags<'doc> {
    property: &'doc str,
    mapping: Vec<(&'doc str, Node<'doc>)>,
}

impl<'doc> Tags<'doc> {
    fn new(documents: &'doc Documents, discriminator: &Node<'doc>) -> Result<Self, Omission> {
        let mapping = discriminator.members("mapping")?.into_iter().map(|(word, target)| {
            let reference = target.value.as_str().ok_or_else(|| target.omit(Reason::Malformed("the name of a schema")))?;
            let component = documents.schemas().find_map(|(name, schema)| (name == reference).then_some(schema));
            Ok((word, component.map_or_else(|| documents.resolve(&target, reference), Ok)?))
        });
        Ok(Self { property: discriminator.stated("propertyName")?, mapping: mapping.collect::<Result<_, Omission>>()? })
    }

    fn words(&self, documents: &'doc Documents, target: &Node<'doc>) -> Result<Option<Vec<&'doc str>>, Omission> {
        let stated = Variant::all(documents, target)?.into_iter().flat_map(|variant| variant.properties().remove(self.property).unwrap_or_default());
        let is_tagged = stated.map(|property| Variant::all(documents, &property)).flatten_ok().process_results(|mut variants| variants.any(|variant| variant.words().len() == 1))?;
        let mapped = self.mapping.iter().filter(|(_, mapped)| mapped.is(target)).map(|(word, _)| *word).collect_vec();
        Ok((!is_tagged).then(|| if mapped.is_empty() { vec![target.name()] } else { mapped }))
    }
}

struct Subtypes<'doc> {
    tags: Tags<'doc>,
    schemas: Vec<Node<'doc>>,
}

impl<'doc> Subtypes<'doc> {
    fn new(documents: &'doc Documents, base: &Node<'doc>) -> Result<Option<Self>, Omission> {
        let discriminator = base.child("discriminator").filter(|_| base.child("anyOf").or(base.child("oneOf")).is_none());
        let Some(tags) = discriminator.map(|discriminator| Tags::new(documents, &discriminator)).transpose()? else { return Ok(None) };
        let extending = documents.schemas().map(|(_, schema)| schema).filter(|schema| documents.extends(schema, base));
        let schemas = tags.mapping.iter().map(|(_, schema)| schema.clone()).chain(extending).unique_by(|schema| ptr::from_ref(schema.value)).collect_vec();
        Ok((!schemas.is_empty()).then_some(Self { tags, schemas }))
    }

    fn contains(&self, node: &Node<'doc>) -> bool { self.schemas.iter().any(|schema| schema.is(node)) }
}

// --- [TRANSLATION]

enum Source<'doc> {
    Schema(Node<'doc>),
    AnyOf(NEVec<Node<'doc>>),
    Subtypes(Node<'doc>, Subtypes<'doc>),
}

struct Composition<'node, 'doc> {
    root: &'node Node<'doc>,
    hidden: BTreeSet<&'doc str>,
}

pub(super) struct Schemas<'doc> {
    documents: &'doc Documents,
    hidden: &'static str,
    names: HashMap<(*const Value, bool), Reference>,
    taken: BTreeSet<String>,
    pending: Vec<(Reference, Source<'doc>)>,
    uses: BTreeSet<Reference>,
}

impl<'doc> Schemas<'doc> {
    pub(super) fn new(documents: &'doc Documents, hidden: &'static str) -> Self {
        Self { documents, hidden, names: HashMap::new(), taken: BTreeSet::new(), pending: Vec::new(), uses: BTreeSet::new() }
    }

    pub(super) fn schema(&mut self, place: Reference, node: Node<'doc>) -> Reference {
        let is_alone = node.value.as_object().is_some_and(|keywords| keywords.len() == 1);
        let target = self.documents.target(&node).ok().flatten().filter(|_| is_alone);
        let reference = target.and_then(|target| self.refer(target, |_| false).ok()).unwrap_or_else(|| {
            self.pending.push((place.clone(), Source::Schema(node)));
            place
        });
        self.uses.insert(reference.clone());
        reference
    }

    pub(super) fn any_of(&mut self, place: Reference, nodes: &NEVec<Node<'doc>>) -> Reference {
        let distinct = nodes.iter().unique_by(|node| (node.place().file, node.value)).cloned().collect();
        let Some(alternatives) = NEVec::try_from_vec(distinct).filter(|distinct| distinct.len().get() > 1) else { return self.schema(place, nodes.first().clone()) };
        self.pending.push((place.clone(), Source::AnyOf(alternatives)));
        self.uses.insert(place.clone());
        place
    }

    pub(super) fn uses(&mut self) -> BTreeSet<Reference> { mem::take(&mut self.uses) }

    pub(super) fn is_hidden(&self, nodes: &[Node<'doc>]) -> bool {
        let is_stated = |node: &Node<'doc>| node.value.get(self.hidden) == Some(&Value::Bool(true));
        nodes.iter().any(|node| is_stated(node) || self.documents.target(node).is_ok_and(|target| target.is_some_and(|target| is_stated(&target))))
    }

    pub(super) fn definitions(mut self) -> Definitions {
        let mut definitions = BTreeMap::new();
        while let Some((reference, source)) = self.pending.pop() {
            let schema = match source {
                Source::Schema(node) => self.translated(&node).and_then(|schema| typed(&node, &schema)),
                Source::AnyOf(nodes) => {
                    let alternatives = nodes.iter().map(|node| self.translated(node)).collect::<Result<Vec<_>, _>>();
                    alternatives.and_then(|alternatives| typed(nodes.first(), &json!({ "anyOf": alternatives })))
                }
                Source::Subtypes(node, subtypes) => self.union(&node, subtypes).and_then(|schema| typed(&node, &schema)),
            };
            definitions.insert(reference, schema);
        }
        Definitions(definitions)
    }

    // --- [KEYWORDS]

    fn translated(&mut self, node: &Node<'doc>) -> Result<Value, Omission> {
        let properties = Variant::all(self.documents, node)?.into_iter().flat_map(|variant| variant.properties());
        let hidden = properties.filter(|(_, nodes)| self.is_hidden(nodes)).map(|(name, _)| name).collect();
        self.part(node, &Composition { root: node, hidden })
    }

    fn part(&mut self, node: &Node<'doc>, composition: &Composition<'_, 'doc>) -> Result<Value, Omission> {
        let Value::Object(_) = node.value else { return Ok(node.value.clone()) };
        let keywords = node.fields().filter_map(|(keyword, child)| Some(self.keyword(node, keyword, &child, composition).transpose()?.map(|value| (keyword.to_owned(), value))));
        let mut schema = keywords.collect::<Result<Map<_, _>, _>>()?;
        Ok(match node.flag("nullable")? {
            Some(true) => {
                let description = schema.remove("description");
                json!({ "anyOf": [schema, { "type": "null" }], "description": description })
            }
            Some(false) | None => schema.into(),
        })
    }

    fn keyword(&mut self, schema: &Node<'doc>, keyword: &str, node: &Node<'doc>, composition: &Composition<'_, 'doc>) -> Result<Option<Value>, Omission> {
        Ok(match keyword {
            "const" | "description" | "enum" | "format" | "maxItems" | "maximum" | "minItems" | "minimum" => Some(node.value.clone()),
            "type" => Some(types(schema, node.value)),
            "$ref" => {
                let reference = self.documents.target(schema)?.map(|target| self.refer(target, |subtypes| subtypes.contains(composition.root))).transpose()?;
                reference.map(|reference| reference.to_string().into())
            }
            "$dynamicRef" | "$recursiveRef" => return Err(node.omit(Reason::DynamicReference)),
            "required" => Some(schema.items(keyword)?.into_iter().map(|name| name.value).filter(|name| !name.as_str().is_some_and(|name| composition.hidden.contains(name))).cloned().collect()),
            "properties" => Some(self.fields(schema.members(keyword)?.into_iter().filter(|(name, _)| !composition.hidden.contains(name)))?),
            "patternProperties" => Some(self.fields(schema.members(keyword)?)?),
            "additionalProperties" | "items" | "propertyNames" | "unevaluatedProperties" => Some(self.translated(node)?),
            "prefixItems" => Some(schema.items(keyword)?.iter().map(|item| self.translated(item)).collect::<Result<_, _>>()?),
            "allOf" => Some(schema.items(keyword)?.iter().map(|member| self.part(member, composition)).collect::<Result<_, _>>()?),
            "anyOf" | "oneOf" => Some(self.alternatives(schema, &schema.items(keyword)?, composition)?),
            "discriminator" if schema.child("anyOf").or(schema.child("oneOf")).is_some() => Some(json!({ "propertyName": node.stated("propertyName")? })),
            _ => None,
        })
    }

    fn fields(&mut self, fields: impl IntoIterator<Item = (&'doc str, Node<'doc>)>) -> Result<Value, Omission> {
        fields.into_iter().map(|(name, field)| Ok((name.to_owned(), self.translated(&field)?))).collect::<Result<Map<_, _>, _>>().map(Value::from)
    }

    // --- [REFERENCES]

    fn refer(&mut self, target: Node<'doc>, is_base: impl Fn(&Subtypes<'doc>) -> bool) -> Result<Reference, Omission> {
        let subtypes = Subtypes::new(self.documents, &target)?;
        let (name, subtypes) = match subtypes {
            Some(subtypes) if is_base(&subtypes) => (format!("{}Base", target.name()), None),
            subtypes => (target.name().to_owned(), subtypes),
        };
        let reference = self.names.entry((ptr::from_ref(target.value), subtypes.is_some())).or_insert_with(|| {
            let reference = Reference::definition(&unique_name(&mut self.taken, &name));
            let source = if let Some(subtypes) = subtypes { Source::Subtypes(target, subtypes) } else { Source::Schema(target) };
            self.pending.push((reference.clone(), source));
            reference
        });
        Ok(reference.clone())
    }

    // --- [ALTERNATIVES]

    fn alternatives(&mut self, schema: &Node<'doc>, alternatives: &[Node<'doc>], composition: &Composition<'_, 'doc>) -> Result<Value, Omission> {
        let tags = schema.child("discriminator").map(|discriminator| Tags::new(self.documents, &discriminator)).transpose()?;
        let alternatives = alternatives.iter().map(|alternative| match (self.documents.target(alternative)?, &tags) {
            _ if is_null(alternative) => Ok(json!({ "type": "null" })),
            (Some(target), Some(tags)) => self.tagged(target, tags),
            (..) => self.part(alternative, composition),
        });
        alternatives.collect()
    }

    fn union(&mut self, base: &Node<'doc>, Subtypes { tags, schemas }: Subtypes<'doc>) -> Result<Value, Omission> {
        let members = schemas.into_iter().map(|subtype| self.tagged(subtype, &tags)).collect::<Result<Vec<_>, _>>()?;
        Ok(json!({ "oneOf": members, "discriminator": { "propertyName": tags.property }, "description": base.value.get("description") }))
    }

    fn tagged(&mut self, target: Node<'doc>, tags: &Tags<'doc>) -> Result<Value, Omission> {
        let words = tags.words(self.documents, &target)?;
        let reference = json!({ "$ref": self.refer(target, |_| true)?.to_string() });
        let constant = words.map(|words| json!({ "type": "object", "properties": { tags.property: { "enum": words } }, "required": [tags.property] }));
        Ok(constant.map_or_else(|| reference.clone(), |constant| json!({ "allOf": [reference, constant] })))
    }
}

// --- [DEFINITIONS]

pub(super) struct Definitions(BTreeMap<Reference, Result<Subschema, Omission>>);

impl Definitions {
    pub(super) fn fault(&self, uses: &BTreeSet<Reference>) -> Option<&Omission> { self.reached(uses).iter().find_map(|reference| self.0.get(reference)?.as_ref().err()) }

    pub(super) fn used(self, uses: &BTreeSet<Reference>) -> BTreeMap<Reference, Subschema> {
        let reached = self.reached(uses);
        self.0.into_iter().filter(|(reference, _)| reached.contains(reference)).filter_map(|(reference, schema)| Some((reference, schema.ok()?))).collect()
    }

    fn reached(&self, uses: &BTreeSet<Reference>) -> BTreeSet<Reference> {
        let edges = self.0.iter().flat_map(|(reference, schema)| schema.iter().flat_map(Subschema::references).map(move |used| (reference, used)));
        let graph = DiGraphMap::<_, ()>::from_edges(edges);
        uses.iter().flat_map(|reference| Dfs::new(&graph, reference).iter(&graph).collect_vec()).cloned().collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn types(schema: &Node<'_>, stated: &Value) -> Value {
    let is_number = schema.value.get("format").and_then(Value::as_str).is_some_and(|format| ["int", "uint", "float", "double", "decimal"].iter().any(|number| format.starts_with(number)));
    match stated {
        Value::Array(words) if is_number && words.iter().any(|word| word == "integer" || word == "number") => words.iter().filter(|word| *word != "string").cloned().collect(),
        stated => stated.clone(),
    }
}

fn is_null(node: &Node<'_>) -> bool { *node.value == json!({ "nullable": true }) || node.value.get("type").is_some_and(|word| word == "null") }

fn typed(node: &Node<'_>, schema: &Value) -> Result<Subschema, Omission> { Subschema::deserialize(schema).map_err(|refused| node.omit(Reason::Schema(refused.to_string()))) }
