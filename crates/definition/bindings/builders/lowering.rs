use core::iter;
use std::collections::{BTreeMap, btree_map::Entry};

use itertools::Itertools;
use serde_json::Value;
use zirbana::resource::message::{Form, Integer, Object, Reference, Scalar, Subschema};
use zirbana::schema::Annotation;

use crate::builders::annotations::{Annotations, Definitions, annotation, fields, handed, is_null, row};
use crate::builders::declarations::{Admitted, Catalog, Target};
use crate::messages::{Contract, Direction, FOREIGN};
use crate::types::{Body, Declaration, Type, Types, Word};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Lowering<'schema> {
    definitions: &'schema Definitions,
    annotations: &'schema Annotations<'schema>,
    targets: BTreeMap<String, Target>,
    schemas: BTreeMap<Reference, Subschema>,
}

impl<'schema> Lowering<'schema> {
    pub(super) fn lower(definitions: &'schema Definitions, annotations: &'schema Annotations<'schema>) -> (BTreeMap<Reference, Type>, Catalog) {
        let targets = annotations.every_handle().map(|handle| (handle, Target::Handle)).collect();
        let mut lowering = Self { definitions, annotations, targets, schemas: BTreeMap::new() };
        let accepted = annotations.candidates.values().flat_map(|candidate| candidate.properties.iter().map(|property| (candidate.place(property.key), property.schema)));
        let accepted = accepted.map(|(place, schema)| (place, lowering.handed(None, schema))).collect_vec();
        let Self { targets, mut schemas, .. } = lowering;
        let mut taken = targets.keys().filter(|name| !schemas.contains_key(&Reference::definition(name))).cloned().collect();
        let foreign = Subschema { extensions: BTreeMap::from([(FOREIGN.to_owned(), Value::Null)]), ..Subschema::default() };
        schemas.extend(targets.keys().map(|name| (Reference::new([name.as_str()]), foreign.clone())).chain(accepted));

        let ([lowered], mut types) = Types::lower([Contract::new(Direction::Sent, &schemas)], &mut taken, |_, reference| reference.names().join(""));
        let defined = lowered.iter().filter(|(place, _)| place.is_definition());
        let trees = defined.clone().filter_map(|(place, leaf)| {
            let (name, schema) = definitions.get(place)?;
            let tree = || Declaration { description: schema.description.clone(), is_generic: false, body: Body::Alias(leaf.clone()) };
            (targets.get(name) == Some(&Target::Tree)).then(|| (name.to_owned(), tree()))
        });
        types.declarations.extend(trees);
        let definitions = defined.filter_map(|(_, value)| value.declared().cloned()).collect();
        (lowered, Catalog { types, targets, definitions })
    }

    fn handed(&mut self, definition: Option<&str>, schema: &Subschema) -> Subschema {
        let (definitions, annotations, stated) = (self.definitions, self.annotations, annotation(schema));
        let form = match (&stated, &schema.form) {
            (_, Form::Array { items, minimum }) => {
                let extensions = stated.as_ref().map_or(&items.extensions, |_| &schema.extensions).clone();
                Form::Array { items: Box::new(self.handed(None, &Subschema { extensions, ..Subschema::clone(items) })), minimum: *minimum }
            }
            (_, Form::Object(object)) if let Some(row) = row(schema) => {
                let linked = annotations.link(definitions, row).map_or_default(|link| annotations.cases(&[&link.child.kind], Some(link.child)));
                let recorded = annotations.recording(definitions, row).map_or_default(|_| annotations.bound());
                let value = self.admitting(row, stated.as_ref());
                let others = Subschema { form: self.choice(iter::once(value.clone()).chain(linked).chain(recorded)), ..value };
                if others.form == Form::Any { Form::Any } else { Form::Object(Object { names: None, others: Box::new(others), ..object.clone() }) }
            }
            (Some(Annotation::Key(tag)), _) if let Some(request) = annotations.tagged(tag) => self.target(format!("{} key", request.handle), Target::Key(request.handle.clone())),
            (Some(Annotation::Copied(tag)), _) if let Some(request) = annotations.tagged(tag) => handed(&request.handle, None).form,
            (Some(Annotation::Kind { .. }), _) => Form::Scalar(Scalar::String),
            (Some(Annotation::Reference(kinds)), _) => Form::any_of(annotations.cases(kinds, annotations.child(kinds)), None),
            (_, Form::Object(object)) => {
                let properties = object.properties.iter().map(|(key, property)| (key.clone(), self.handed(None, property)));
                Form::Object(Object { properties: properties.collect(), ..object.clone() })
            }
            (_, Form::AnyOf { members, .. }) => {
                let is_written = |case: &Subschema| match stated {
                    Some(Annotation::Outputs(_)) => fields(case).is_some(),
                    Some(Annotation::Tree) => case.reference().is_none(),
                    _ => false,
                };
                let cases = iter::zip(0.., members).filter_map(|(index, case)| match definition.and_then(|name| annotations.handle(name, Some(index))) {
                    Some(handle) => Some(handed(handle, None)),
                    None => (!is_written(case) && !is_null(case)).then(|| self.handed(None, case)),
                });
                let cases = cases.collect_vec();
                self.choice(cases)
            }
            (_, Form::Tuple(parts)) => Form::Tuple(parts.iter().map(|part| self.handed(None, part)).collect()),
            (_, Form::AllOf(parts)) => Form::all_of(parts.iter().map(|part| self.handed(None, part))),
            (_, Form::Reference(reference)) => self.referred(reference),
            (_, Form::Scalar(Scalar::Integer(_))) => Form::Scalar(Scalar::Integer(Integer::default())),
            (_, Form::Constants(values)) => Form::constants(values.iter().filter(|value| !value.is_null()).cloned().collect()),
            (_, form @ (Form::Any | Form::Never | Form::Scalar(_))) => form.clone(),
        };
        Subschema { form, default: None, extensions: BTreeMap::new(), ..schema.clone() }
    }

    fn choice(&mut self, cases: impl IntoIterator<Item = Subschema>) -> Form {
        let cases = cases.into_iter().flat_map(|case| if let Form::AnyOf { members, .. } = case.form { members } else { vec![case] }).collect_vec();
        let is_mixed = cases.iter().any(|case| !matches!(case.form, Form::Constants(_)));
        let cases = cases.into_iter().flat_map(|case| match &case.form {
            Form::Constants(values) if is_mixed => {
                let words = values.iter().filter_map(Value::as_str).map(|text| Word { text: text.to_owned(), description: case.description.clone().filter(|_| values.len() == 1) });
                words.map(|word| self.target(format!("{} {:?}", word.text, word.description), Target::Word(word)).into()).collect()
            }
            _ => vec![case],
        });
        Form::any_of(cases.collect(), None)
    }

    // --- [DEFINITIONS]

    fn referred(&mut self, reference: &Reference) -> Form {
        let Some((name, schema)) = self.definitions.get(reference) else { return Form::Any };
        match (self.annotations.handle(name, None), annotation(schema)) {
            (Some(handle), _) => handed(handle, None).form,
            (None, Some(Annotation::Kind { word, .. })) =>
                Some(self.annotations.cases(&[word], None)).filter(|cases| !cases.is_empty()).map_or(Form::Scalar(Scalar::String), |cases| Form::any_of(cases, None)),
            (None, Some(Annotation::Outputs(_))) => {
                self.targets.insert(name.to_owned(), Target::Expression { name: name.to_owned(), admitted: Admitted::Named });
                self.defined(name, schema)
            }
            (None, Some(Annotation::Tree)) => {
                self.defined(name, schema);
                self.target(name.to_owned(), Target::Tree)
            }
            (None, _) => self.defined(name, schema),
        }
    }

    fn defined(&mut self, name: &str, schema: &Subschema) -> Form {
        let reference = Reference::definition(name);
        if let Entry::Vacant(place) = self.schemas.entry(reference.clone()) {
            place.insert(Subschema::default());
            let own = self.handed(Some(name), schema);
            self.schemas.insert(reference.clone(), own);
        }
        Form::Reference(reference)
    }

    // --- [TARGETS]

    fn target(&mut self, name: String, target: Target) -> Form {
        let reference = Reference::new([name.as_str()]);
        self.targets.insert(name, target);
        Form::Reference(reference)
    }

    fn admitting(&mut self, row: &Subschema, stated: Option<&Annotation<'_>>) -> Subschema {
        let value = self.handed(None, row);
        let admitted = match stated {
            Some(Annotation::Public) => Admitted::Public,
            Some(Annotation::Rows(_) | Annotation::Unnamed) => Admitted::Unnamed,
            _ => return value,
        };
        let name = value.reference().map(|reference| reference.names().join("")).filter(|name| matches!(self.targets.get(name), Some(Target::Expression { .. })));
        let Some(name) = name else { return value };
        Subschema { form: self.target(format!("{name} {admitted:?}"), Target::Expression { name, admitted }), ..value }
    }
}
