use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use heck::{ToLowerCamelCase, ToUpperCamelCase};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::resource::message::{Form, Object, Reference, Scalar, Subschema};
use zirbana::schema::{Annotation, EXTENSION, Outputs};

use crate::builders::declarations::split_qualified;
use crate::errors::DeclarationError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DEFINITIONS]

#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub(super) struct Definitions(pub(super) BTreeMap<String, Subschema>);

impl Definitions {
    pub(super) fn get(&self, reference: &Reference) -> Option<(&str, &Subschema)> { self.0.get_key_value(&reference.names().last()?).map(|(name, schema)| (name.as_str(), schema)) }

    pub(super) fn resolve<'schema>(&'schema self, schema: &'schema Subschema) -> &'schema Subschema {
        schema.reference().and_then(|reference| self.get(reference)).map_or(schema, |(_, target)| target)
    }

    fn target(&self, schema: &Subschema) -> Option<&str> { self.get(schema.reference()?).map(|(name, _)| name) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Place<'schema> {
    pub(super) definition: &'schema str,
    pub(super) variant: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Child {
    pub(super) kind: String,
    pub(super) implied: String,
    pub(super) field: String,
    #[serde(rename = "row")]
    pub(super) definition: String,
    pub(super) builder: String,
}

impl Child {
    pub(super) fn handle(&self) -> String { format!("{}Handle", self.definition) }

    pub(super) fn description(&self, builder: &str) -> String { format!("One of the {} of `{builder}()`, for builders that take one.", self.field) }

    pub(super) fn listing(&self) -> String { format!("The {} by name. Without any stated, the only one is `{}`.", self.field, self.implied) }
}

#[derive(Debug)]
pub(super) struct Link<'schema> {
    pub(super) tag: &'schema str,
    pub(super) shape: &'schema str,
    pub(super) child: &'schema Child,
}

#[derive(Debug)]
pub(super) struct Recorded<'schema> {
    pub(super) definition: &'schema str,
    pub(super) description: Option<&'schema str>,
    pub(super) module: &'schema str,
    pub(super) kinds: BTreeMap<String, Outputs>,
    bound: BTreeSet<String>,
}

impl Recorded<'_> {
    pub(super) fn handle(&self, kind: &str) -> String { format!("{}.{}", self.module, kind.to_upper_camel_case()) }
}

// --- [CANDIDATES]

#[derive(Debug)]
pub(super) struct Property<'schema> {
    pub(super) key: &'schema str,
    pub(super) schema: &'schema Subschema,
    pub(super) is_required: bool,
}

#[derive(Debug)]
pub(super) struct Candidate<'schema> {
    pub(super) definition: &'schema str,
    pub(super) tag: Option<&'schema str>,
    pub(super) description: Option<&'schema str>,
    pub(super) handle: String,
    pub(super) record: String,
    pub(super) properties: Vec<Property<'schema>>,
    pub(super) positional: Vec<&'schema str>,
}

impl<'schema> Candidate<'schema> {
    fn new(definitions: &'schema Definitions, Place { definition, variant }: Place<'schema>, schema: &'schema Subschema, positional: Vec<&'schema str>) -> Result<Self, DeclarationError> {
        let label = variant.map_or_else(|| definition.to_owned(), |_| [definition, &label(schema)].concat());
        let sole = fields(schema).filter(|_| variant.is_some()).and_then(|object| object.properties.iter().exactly_one().ok());
        let tagged = sole.and_then(|(tag, payload)| {
            let (target, record) = (definitions.resolve(payload), definitions.target(payload).map_or_else(|| format!("{label}Fields"), str::to_owned));
            Some((Some(tag.as_str()), record, target.description.as_deref(), fields(target)?))
        });
        let own = || Some((None, label.clone(), None, fields(schema)?));
        let (tag, record, description, object) = tagged.or_else(own).ok_or_else(|| DeclarationError::new(definition, "has a builder and no fields"))?;
        let properties = ordered(object).map(|(key, property)| {
            let address = Some(definitions.resolve(property)).filter(|target| key == "id" && matches!(annotation(target), Some(Annotation::Kind { .. })));
            Property { key, schema: address.unwrap_or(property), is_required: object.required.iter().any(|name| name == key) }
        });
        Ok(Self {
            definition,
            tag,
            description: schema.description.as_deref().or(description),
            handle: handle_name(definitions, tag.unwrap_or(definition), variant.map(|_| label.as_str())),
            record,
            properties: properties.collect(),
            positional,
        })
    }

    pub(super) fn source(&self) -> &'schema str { self.tag.unwrap_or(self.definition) }

    pub(super) fn place(&self, key: &str) -> Reference { Reference::new([self.record.as_str(), key.to_upper_camel_case().as_str()]) }

    pub(super) fn identity(&self) -> Option<&'schema str> { self.annotated(|_, annotation| if let Annotation::Kind { word, .. } = annotation { Some(*word) } else { None }) }

    pub(super) fn shared(&self) -> Option<(&'schema str, &'schema str)> { self.annotated(|key, annotation| if let Annotation::Named(kind) = annotation { Some((key, *kind)) } else { None }) }

    fn annotated<Fact>(&self, read: impl Fn(&'schema str, &Annotation<'schema>) -> Option<Fact>) -> Option<Fact> {
        self.properties.iter().find_map(|property| read(property.key, &annotation(property.schema)?))
    }

    fn child(&self, definitions: &'schema Definitions) -> Option<Child> {
        self.properties.iter().find_map(|Property { key, schema, .. }| {
            let Some(Annotation::Children { kind, implied }) = annotation(schema) else { return None };
            let definition = definitions.target(row(schema)?)?.to_owned();
            Some(Child { kind: kind.to_owned(), implied: implied.to_owned(), field: (*key).to_owned(), definition, builder: function_name(self.source()) })
        })
    }

    fn rows(&self, definitions: &'schema Definitions) -> impl Iterator<Item = (&'schema str, &'schema str)> {
        self.properties.iter().filter_map(|property| if let Some(Annotation::Rows(word)) = annotation(property.schema) { Some((definitions.target(row(property.schema)?)?, word)) } else { None })
    }

    fn kind(&self) -> Option<&'schema str> { self.shared().map(|(_, kind)| kind).or_else(|| self.identity().filter(|_| self.tag.is_none())) }
}

// --- [ANNOTATIONS]

#[derive(Debug)]
pub(super) struct Annotations<'schema> {
    pub(super) candidates: BTreeMap<Place<'schema>, Candidate<'schema>>,
    pub(super) recorded: Option<Recorded<'schema>>,
    pub(super) outputs: BTreeMap<String, Outputs>,
    tags: HashMap<&'schema str, Place<'schema>>,
    handles: HashMap<String, Vec<String>>,
    children: HashMap<String, Child>,
}

impl<'schema> Annotations<'schema> {
    pub(super) fn new(definitions: &'schema Definitions) -> (Self, Vec<DeclarationError>) {
        let forms = definitions.0.iter().flat_map(|(definition, schema)| {
            let variants = members(schema).iter().enumerate().map(move |(index, case)| (Place { definition, variant: Some(index) }, case));
            iter::once((Place { definition, variant: None }, schema)).chain(variants)
        });
        let declared = forms.filter_map(|(place, schema)| {
            let Some(Annotation::Builder(positional)) = annotation(schema) else { return None };
            Some(Candidate::new(definitions, place, schema, positional).map(|candidate| (place, candidate)))
        });
        let (candidates, errors): (BTreeMap<_, _>, Vec<_>) = declared.partition_result();

        let words = candidates.values().flat_map(|candidate| candidate.rows(definitions)).into_group_map();
        let handles = candidates.values().flat_map(|candidate| {
            let child = candidate.child(definitions);
            let part = child.as_ref().map(|child| (child.kind.clone(), child.handle()));
            let own = candidate.kind().into_iter().chain(words.get(candidate.definition).into_iter().flatten().copied()).map(str::to_owned).chain(child.map(|child| child.kind));
            own.map(|word| (word, candidate.handle.clone())).chain(part).collect_vec()
        });
        let handles = handles.into_group_map();
        let tags = candidates.iter().filter_map(|(&place, candidate)| Some((candidate.tag?, place))).collect();
        let children = candidates.values().filter_map(|candidate| candidate.child(definitions)).map(|child| (child.kind.clone(), child)).collect();
        let outputs = definitions.0.values().find_map(|schema| if let Some(Annotation::Outputs(producers)) = annotation(schema) { Some(producers) } else { None });
        let recorded = definitions.0.iter().find_map(|(definition, schema)| {
            let Some(Annotation::Recorded { module, bound, kinds }) = annotation(schema) else { return None };
            Some(Recorded { definition, description: schema.description.as_deref(), module, kinds, bound })
        });
        (Self { candidates, recorded, outputs: outputs.unwrap_or_default(), tags, handles, children }, errors)
    }

    pub(super) fn handle(&self, definition: &'schema str, variant: Option<usize>) -> Option<&str> { self.candidates.get(&Place { definition, variant }).map(|candidate| candidate.handle.as_str()) }

    pub(super) fn every_handle(&self) -> impl Iterator<Item = String> {
        let recorded = self.recorded.iter().flat_map(|own| own.kinds.keys().map(move |kind| own.handle(kind)));
        self.candidates.values().map(|candidate| &candidate.handle).chain(self.handles.values().flatten()).cloned().chain(recorded)
    }

    pub(super) fn cases(&self, kinds: &[&str], child: Option<&Child>) -> Vec<Subschema> {
        let handles = |kind: &str| self.handles.get(kind).map_or(&[][..], Vec::as_slice);
        let cases = kinds.iter().flat_map(|kind| handles(kind)).map(|handle| {
            let owner = child.filter(|child| handles(&child.kind).contains(handle) && *handle != child.handle());
            handed(handle, owner.map(|child| split_qualified(&child.definition).1.to_owned()))
        });
        cases.collect()
    }

    pub(super) fn bound(&self) -> Vec<Subschema> { self.recorded.iter().flat_map(|own| own.bound.iter().map(move |kind| handed(&own.handle(kind), None))).collect() }

    pub(super) fn tagged(&self, tag: &str) -> Option<&Candidate<'schema>> { self.candidates.get(self.tags.get(tag)?) }

    pub(super) fn child(&self, kinds: &[&str]) -> Option<&Child> { kinds.iter().filter_map(|&kind| self.children.get(kind)).find(|child| !kinds.contains(&child.builder.as_str())) }

    pub(super) fn link<'found>(&'found self, definitions: &'found Definitions, item: &Subschema) -> Option<Link<'found>> {
        let (shape, target) = definitions.get(item.reference()?)?;
        members(target).iter().filter(|case| !case.extensions.contains_key(EXTENSION)).find_map(|case| {
            let (tag, property) = fields(case)?.properties.first_key_value()?;
            let Some(Annotation::Reference(kinds)) = annotation(definitions.resolve(property)) else { return None };
            Some(Link { tag, shape, child: self.child(&kinds)? })
        })
    }

    pub(super) fn recording<'found>(&'found self, definitions: &'found Definitions, item: &Subschema) -> Option<(&'found str, &'found str)> {
        let ((_, target), own) = definitions.get(item.reference()?).zip(self.recorded.as_ref())?;
        members(target).iter().find_map(|case| {
            let (tag, property) = fields(case)?.properties.first_key_value()?;
            matches!(annotation(definitions.resolve(property)), Some(Annotation::Recorded { .. })).then_some((tag.as_str(), own.module))
        })
    }

    // --- [FAULTS]

    pub(super) fn faults(&self, definitions: &Definitions) -> Vec<DeclarationError> { definitions.0.iter().flat_map(|(at, schema)| self.faults_within(definitions, at, schema)).collect() }

    fn faults_within(&self, definitions: &Definitions, at: &str, schema: &Subschema) -> Vec<DeclarationError> {
        let shape = match &schema.form {
            Form::Never | Form::Scalar(Scalar::Null) => Some("admits no value a builder can write"),
            Form::Constants(values) if !values.iter().all(|value| value.is_string() || value.is_null()) => Some("states a value other than text"),
            Form::Object(object) if row(schema).is_none() && !matches!(object.others.form, Form::Any | Form::Never) => Some("flattens a map. Give it a field of its own"),
            _ => None,
        };
        let stated = annotation(schema);
        let missing = match &stated {
            Some(Annotation::Reference(kinds)) => kinds.iter().copied().find(|kind| !self.handles.contains_key(*kind)).map(str::to_owned),
            Some(Annotation::Children { kind, .. }) => Some(*kind).filter(|kind| !self.handles.contains_key(*kind)).map(str::to_owned),
            Some(Annotation::Key(tag) | Annotation::Copied(tag)) => Some(*tag).filter(|tag| !self.tags.contains_key(tag)).map(str::to_owned),
            _ => schema.reference().filter(|reference| definitions.get(reference).is_none()).and_then(|reference| reference.names().last()),
        };
        let unread = (stated.is_none() && schema.extensions.contains_key(EXTENSION)).then(|| format!("states an `{EXTENSION}` that no generator reads"));
        let own = shape.map(str::to_owned).into_iter().chain(missing.map(|name| format!("refers to `{name}`, which nothing declares"))).chain(unread);
        let own = own.map(|reason| DeclarationError::new(at, reason));
        let keyed = fields(schema).into_iter().flat_map(|object| &object.properties).flat_map(|(key, property)| self.faults_within(definitions, &format!("{at}.{key}"), property));
        let below = match &schema.form {
            Form::Array { items, .. } => vec![&**items],
            Form::Tuple(parts) | Form::AnyOf { members: parts, .. } | Form::AllOf(parts) => parts.iter().filter(|part| !is_null(part)).collect(),
            _ => row(schema).into_iter().collect(),
        };
        own.chain(keyed).chain(below.into_iter().flat_map(|part| self.faults_within(definitions, at, part))).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SCHEMAS]

pub(super) fn annotation(schema: &Subschema) -> Option<Annotation<'_>> { Annotation::deserialize(schema.extensions.get(EXTENSION)?).ok() }

pub(super) fn fields(schema: &Subschema) -> Option<&Object> {
    if let Form::Object(object) = &schema.form
        && row(schema).is_none()
    {
        Some(object)
    } else {
        None
    }
}

pub(super) fn row(schema: &Subschema) -> Option<&Subschema> {
    if let Form::Object(Object { properties, others, is_typed: true, .. }) = &schema.form { Some(&**others).filter(|others| properties.is_empty() && others.form != Form::Never) } else { None }
}

pub(super) fn members(schema: &Subschema) -> &[Subschema] { if let Form::AnyOf { members, .. } = &schema.form { members } else { &[] } }

pub(super) fn ordered(object: &Object) -> impl Iterator<Item = (&str, &Subschema)> {
    let keys = iter::chain(&object.required, object.properties.keys()).unique();
    keys.filter_map(|key| object.properties.get_key_value(key)).map(|(key, property)| (key.as_str(), property))
}

pub(super) fn label(schema: &Subschema) -> String {
    let object = fields(schema);
    let tag = object
        .into_iter()
        .flat_map(|object| object.properties.values())
        .find_map(|property| if let Form::Constants(values) = &property.form { values.iter().exactly_one().ok()?.as_str() } else { None });
    match (schema.title.as_deref().or(tag), object, &schema.form) {
        (Some(word), ..) => word.to_upper_camel_case(),
        (None, Some(object), _) => match object.properties.keys().exactly_one() {
            Ok(only) => only.to_upper_camel_case(),
            Err(_) => object.properties.keys().filter(|key| object.required.contains(key)).map(|key| key.to_upper_camel_case()).collect(),
        },
        (None, None, Form::Constants(words)) => words.iter().exactly_one().ok().and_then(Value::as_str).map_or_else(|| "Name".to_owned(), ToUpperCamelCase::to_upper_camel_case),
        (None, None, _) => String::new(),
    }
}

pub(super) fn is_null(schema: &Subschema) -> bool { schema.form == Form::Scalar(Scalar::Null) }

pub(super) fn handed(handle: &str, title: Option<String>) -> Subschema { Subschema { title, ..Form::Reference(Reference::new([handle])).into() } }

// --- [NAMES]

pub(super) fn function_name(source: &str) -> String { split_qualified(source).1.to_lower_camel_case() }

fn handle_name(definitions: &Definitions, source: &str, variant: Option<&str>) -> String {
    let qualified = |local: &str| split_qualified(source).0.into_iter().chain([local]).join(".");
    let local = function_name(source).to_upper_camel_case();
    let name = qualified(&local);
    let is_reserved = ["False", "None", "True"].contains(&local.as_str()) || !local.starts_with(char::is_alphabetic);
    let is_taken = is_reserved || definitions.0.get(&name).is_some_and(|schema| fields(schema).is_none());
    variant.filter(|_| is_taken).map_or(name, |variant| qualified(split_qualified(variant).1))
}
