use core::iter;
use std::collections::{BTreeMap, btree_map::Entry};

use itertools::Itertools;
use zirbana::resource::message::{Form, Integer, Object, Reference, Scalar, Subschema};
use zirbana::schema::Annotation;

use crate::builders::annotations::{Annotations, Builder, annotation, fields, handed, row};
use crate::builders::declarations::{Admitted, Catalog, Target};
use crate::messages::{BuilderDirective, Contract, Direction};
use crate::types::{Body, Declaration, Types};
use crate::typescript::SAFE_INTEGERS;

// --- [TYPES] ---------------------------------------------------------------------------

struct Lowering<'schema> {
    annotations: &'schema Annotations,
    targets: BTreeMap<String, Target>,
    schemas: BTreeMap<Reference, Subschema>,
}

impl Catalog {
    pub(super) fn new(annotations: &Annotations) -> Self {
        let handles = iter::chain(annotations.builders.iter().map(|built| built.handle.clone()), annotations.children().map(|child| child.handle()));
        let mut lowering = Lowering { annotations, targets: handles.map(|handle| (handle, Target::Handle)).collect(), schemas: BTreeMap::new() };
        let parameters = annotations.builders.iter().flat_map(Builder::fields).map(|parameter| (parameter.place.clone(), lowering.accepted(None, &parameter.schema))).collect_vec();

        let Lowering { targets, mut schemas, .. } = lowering;
        let mut taken = targets.keys().filter(|name| !schemas.contains_key(&Reference::definition(name))).cloned().collect();
        let foreign = targets.keys().map(|name| (Reference::new([name.as_str()]), BuilderDirective::Foreign.on(Subschema::default())));
        schemas.extend(foreign.chain(parameters));
        let ([places], mut types) = Types::lower([Contract::new(Direction::Sent, &schemas)], "", &mut taken, |_, reference| reference.names().join(""));

        let trees = targets.iter().filter(|(_, target)| **target == Target::Tree).filter_map(|(name, _)| {
            let (leaf, schema) = (places.get(&Reference::definition(name))?, annotations.definitions.0.get(name)?);
            Some((name.clone(), Declaration { description: schema.description.clone(), is_generic: false, union: None, body: Body::Alias(leaf.clone()) }))
        });
        types.declarations.extend(trees);
        Self { types, targets, places }
    }
}

impl Lowering<'_> {
    fn accepted(&mut self, definition: Option<&str>, schema: &Subschema) -> Subschema {
        let annotations = self.annotations;
        let form = match (annotation(schema), &schema.form) {
            (_, Form::AnyOf { members, .. })
                if let [one, Subschema { form: Form::Array { items, .. }, .. }] = members.as_slice()
                    && one.form == items.form =>
            {
                let form = Form::Array { items: Box::new(self.accepted(None, one)), minimum: 0 };
                return BuilderDirective::OneOrMany.on(accepting(schema, form));
            }
            (_, Form::Array { items, minimum }) => {
                let extensions = iter::chain(items.extensions.clone(), schema.extensions.clone()).collect();
                Form::Array { items: Box::new(self.accepted(None, &Subschema { extensions, ..(**items).clone() })), minimum: *minimum }
            }
            (role, Form::Object(object)) if let Some(row) = row(schema) => self.rows(object, row, role.as_ref()),
            (Some(Annotation::Key(tag)), _) if let Some(request) = annotations.tagged(tag) => self.target(format!("{} key", request.handle), Target::Key(request.handle.clone())),
            (Some(Annotation::Copied(tag)), _) if let Some(request) = annotations.tagged(tag) => handed(&request.handle).form,
            (Some(Annotation::Kind { .. }), _) => Form::Scalar(Scalar::String),
            (Some(Annotation::Reference(kinds)), _) => Form::any_of(annotations.cases(&kinds), None),
            (_, Form::Object(object)) => {
                let properties = object.properties.iter().map(|(key, property)| (key.clone(), self.accepted(None, property)));
                Form::Object(Object { properties: properties.collect(), ..object.clone() })
            }
            (role, Form::AnyOf { members, .. }) => self.alternatives(definition, members, role.as_ref()),
            (_, Form::Tuple(parts)) => Form::Tuple(parts.iter().map(|part| self.accepted(None, part)).collect()),
            (_, Form::AllOf(parts)) => Form::all_of(parts.iter().map(|part| self.accepted(None, part))),
            (_, Form::Reference(reference)) => self.referred(reference),
            (_, Form::Scalar(Scalar::Integer(_))) => Form::Scalar(Scalar::Integer(Integer { minimum: Some(*SAFE_INTEGERS.start()), maximum: Some(*SAFE_INTEGERS.end()) })),
            (_, Form::Constants(values)) => Form::constants(values.iter().filter(|value| !value.is_null()).cloned().collect()),
            (_, form @ (Form::Any | Form::Never | Form::Scalar(_))) => form.clone(),
        };
        accepting(schema, form)
    }

    fn alternatives(&mut self, definition: Option<&str>, members: &[Subschema], role: Option<&Annotation<'_>>) -> Form {
        let is_written = |case: &Subschema| match role {
            _ if case.form == Form::Scalar(Scalar::Null) => true,
            Some(Annotation::Outputs(_)) => fields(case).is_some(),
            Some(Annotation::Tree) => case.reference().is_none(),
            Some(_) | None => false,
        };
        let annotations = self.annotations;
        let cases = iter::zip(0.., members).filter_map(|(index, case)| match definition.and_then(|name| annotations.handle(name, Some(index))) {
            Some(handle) => Some(handed(handle)),
            None => (!is_written(case)).then(|| self.accepted(None, case)),
        });
        choice(cases.collect_vec())
    }

    fn rows(&mut self, object: &Object, row: &Subschema, role: Option<&Annotation<'_>>) -> Form {
        let value = self.accepted(None, row);
        let admitted = match role {
            Some(Annotation::Public) => Some(Admitted::Public),
            Some(Annotation::Rows(_) | Annotation::Unnamed) => Some(Admitted::Unnamed),
            Some(_) | None => None,
        };
        let name = value.reference().map(|reference| reference.names().join("")).filter(|name| matches!(self.targets.get(name), Some(Target::Expression { .. })));
        let form = match name.zip(admitted) {
            Some((name, admitted)) => self.target(format!("{name} {admitted:?}"), Target::Expression { name, admitted }),
            None => value.form.clone(),
        };
        let handles = self.annotations.linked(row).map_or_default(|(_, handles)| handles);
        let others = Subschema { form: choice(iter::once(Subschema { form, ..value.clone() }).chain(handles)), ..value };
        if others.form == Form::Any { Form::Any } else { Form::Object(Object { names: None, others: Box::new(others), ..object.clone() }) }
    }

    // --- [DEFINITIONS]

    fn referred(&mut self, reference: &Reference) -> Form {
        let annotations = self.annotations;
        let Some((name, schema)) = annotations.definitions.get(reference) else { return Form::Any };
        match (annotations.handle(name, None), annotation(schema)) {
            (Some(handle), _) => handed(handle).form,
            (None, Some(Annotation::Kind { word, .. })) => match Form::any_of(annotations.cases(&[word]), None) {
                Form::Never => Form::Scalar(Scalar::String),
                form => form,
            },
            (None, role) => {
                self.define(name, schema);
                Form::Reference(if role == Some(Annotation::Tree) { Reference::new([name]) } else { Reference::definition(name) })
            }
        }
    }

    fn define(&mut self, name: &str, schema: &Subschema) {
        if let Entry::Vacant(place) = self.schemas.entry(Reference::definition(name)) {
            place.insert(Subschema::default());
            let target = match annotation(schema) {
                Some(Annotation::Outputs(_)) => Some(Target::Expression { name: name.to_owned(), admitted: Admitted::Named }),
                Some(Annotation::Tree) => Some(Target::Tree),
                Some(_) | None => None,
            };
            self.targets.extend(target.map(|target| (name.to_owned(), target)));
            let own = self.accepted(Some(name), schema);
            self.schemas.insert(Reference::definition(name), own);
        }
    }

    fn target(&mut self, name: String, target: Target) -> Form {
        let reference = Reference::new([name.as_str()]);
        self.targets.insert(name, target);
        Form::Reference(reference)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn accepting(schema: &Subschema, form: Form) -> Subschema { Subschema { form, default: None, extensions: BTreeMap::new(), ..schema.clone() } }

fn choice(cases: impl IntoIterator<Item = Subschema>) -> Form {
    let cases = cases.into_iter().flat_map(|case| if let Form::AnyOf { members, .. } = case.form { members } else { vec![case] }).collect_vec();
    let is_mixed = cases.iter().any(|case| !matches!(case.form, Form::Constants(_)));
    let cases = cases.into_iter().flat_map(|case| match &case.form {
        Form::Constants(values) if is_mixed => {
            let description = case.description.as_ref().filter(|_| values.len() == 1);
            values.iter().map(|value| BuilderDirective::Apart.on(Subschema { description: description.cloned(), ..Form::Constants(vec![value.clone()]).into() })).collect()
        }
        _ => vec![case],
    });
    Form::any_of(cases.collect(), None)
}
