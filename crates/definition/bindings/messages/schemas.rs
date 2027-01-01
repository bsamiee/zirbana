use core::{iter, ptr, slice};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{EitherOrBoth, Itertools};
use serde_json::Value;
use zirbana::resource::message::{Form, Integer, JsonType, JsonTypeSet, Object, Reference, Scalar, Subschema, json_type};

use crate::messages::Contract;
use crate::types::{Mark, Type};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct Alternatives {
    pub(super) is_nullable: bool,
    pub(super) tag: Option<String>,
    pub(super) schemas: Vec<Subschema>,
}

impl Alternatives {
    pub(super) fn is_json(&self, reference: &Reference) -> bool {
        let has = |form: &dyn Fn(&Form) -> bool| self.schemas.iter().any(|schema| form(&schema.form));
        let is_whole = |part: &Subschema| part.form == Form::Any || part.reference() == Some(reference);
        self.is_nullable
            && [Scalar::String, Scalar::Number, Scalar::Boolean].into_iter().all(|scalar| has(&|form| *form == Form::Scalar(scalar)))
            && has(&|form| matches!(form, Form::Array { items, .. } if is_whole(items)))
            && has(&|form| matches!(form, Form::Object(object) if object.properties.is_empty() && is_whole(&object.others)))
    }

    pub(super) fn annotation(&self, value: Type) -> Type { if self.is_nullable { value.nullable() } else { value } }
}

#[derive(Default)]
pub(super) struct Facts {
    pub(super) types: JsonTypeSet,
    properties: BTreeMap<String, Property>,
    is_closed: bool,
}

impl Facts {
    pub(super) fn new(types: impl Into<JsonTypeSet>) -> Self {
        let types: JsonTypeSet = types.into();
        Self { types: types.remove(JsonType::Null), ..Self::default() }
    }

    pub(super) fn required(&self) -> impl Iterator<Item = &String> { self.properties.iter().filter(|(_, property)| property.is_required).map(|(key, _)| key) }
    pub(super) fn is_wrapper(&self) -> bool { self.is_closed && self.properties.values().exactly_one().is_ok_and(|property| property.is_required) }

    pub(super) fn label(&self, mark: Option<&Mark>) -> Option<String> {
        let tag = mark.and_then(|mark| if let Mark::Constant { key, values } = mark { Some((key, values.as_slice())) } else { None });
        let words = || self.properties.values().filter_map(|property| property.constants.as_deref()).find_map(|values| if let [Value::String(word)] = values { Some(word.clone()) } else { None });
        match tag {
            Some((_, [Value::String(word)])) => Some(word.clone()),
            Some((key, [value])) => Some(format!("{key} {value}")),
            Some(_) => None,
            None => words(),
        }
    }

    fn is_object(&self) -> bool { self.types == JsonType::Object.into() }

    fn or(self, other: Self) -> Self {
        let both = self.properties.into_iter().merge_join_by(other.properties, |(key, _), (name, _)| key.cmp(name)).filter_map(EitherOrBoth::both);
        let properties = both.map(|((key, one), (_, other))| {
            let constants = one.constants.zip(other.constants).map(|constants| <[Vec<Value>; 2]>::from(constants).concat());
            (key, Property { types: one.types.union(other.types), constants, is_required: one.is_required && other.is_required })
        });
        Self { types: self.types.union(other.types), properties: properties.collect(), is_closed: self.is_closed && other.is_closed }
    }
}

struct Property {
    types: JsonTypeSet,
    constants: Option<Vec<Value>>,
    is_required: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Contract<'_> {
    pub fn forms(self, schema: &Subschema) -> Vec<Subschema> { self.followed(schema, &[]) }

    pub(super) fn alternatives(self, schema: &Subschema) -> Alternatives {
        let schema = self.normal(schema, &[]);
        match schema.form {
            Form::AnyOf { members, tag } => {
                let members = members.iter().map(|member| self.alternatives(member)).collect_vec();
                let is_nullable = members.iter().any(|member| member.is_nullable);
                let tag = tag.or_else(|| members.iter().find_map(|member| member.tag.clone()));
                let schemas = members.into_iter().flat_map(|member| member.schemas).unique_by(|schema| schema.form.clone()).collect_vec();
                let words = schemas.iter().filter(|_| !self.declares_every && schemas.len() > 1).flat_map(|schema| self.forms(schema)).collect_vec();
                let is_text = !words.is_empty() && words.iter().all(|word| word.form.types() == JsonType::String.into());
                Alternatives { is_nullable, tag, schemas: if is_text { words } else { schemas } }
            }
            Form::Constants(values) => {
                let (nulls, values): (Vec<_>, Vec<_>) = values.into_iter().partition(Value::is_null);
                let rest = Subschema { form: Form::constants(values), ..schema };
                Alternatives { is_nullable: !nulls.is_empty(), tag: None, schemas: Some(rest).filter(|rest| rest.form != Form::Never).into_iter().collect() }
            }
            Form::Never | Form::Scalar(Scalar::Null) => Alternatives { is_nullable: schema.form != Form::Never, tag: None, schemas: Vec::new() },
            Form::Reference(_) if let Some(scalars) = schema.reference().and_then(|reference| self.scalars(reference)) => scalars,
            Form::Any | Form::Scalar(_) | Form::Object(_) | Form::Array { .. } | Form::Tuple(_) | Form::AllOf(_) | Form::Reference(_) =>
                Alternatives { is_nullable: false, tag: None, schemas: vec![schema] },
        }
    }

    fn scalars(self, reference: &Reference) -> Option<Alternatives> {
        let own = self.alternatives(self.schemas.get(reference).filter(|_| !self.declares_every)?);
        own.schemas.iter().all(|schema| matches!(schema.form, Form::Scalar(_))).then_some(own)
    }

    fn followed(self, schema: &Subschema, passed: &[Reference]) -> Vec<Subschema> {
        let forms = self.alternatives(schema).schemas.into_iter().flat_map(|form| {
            let forms = match form.reference().and_then(|reference| self.schemas.get_key_value(reference)) {
                Some((reference, _)) if passed.contains(reference) => Vec::new(),
                Some((reference, target)) => self.followed(target, &[passed, slice::from_ref(reference)].concat()),
                None => vec![form.clone()],
            };
            forms.into_iter().map(move |own| own.annotated_by(form.clone()))
        });
        forms.map(|form| form.annotated_by(schema.clone())).collect()
    }

    // --- [FACTS]

    pub(super) fn facts(self, schema: &Subschema, tag: Option<&str>) -> Facts {
        let facts = self.forms(schema).into_iter().map(|schema| match schema.form {
            Form::Object(Object { properties, required, others, .. }) => {
                let properties = properties.iter().map(|(key, property)| {
                    let is_required = required.contains(key);
                    let constants = if is_required || tag == Some(key.as_str()) { self.constants(property) } else { None };
                    (key.clone(), Property { types: self.kinds(property), constants, is_required })
                });
                Facts { types: JsonType::Object.into(), properties: properties.collect(), is_closed: others.form == Form::Never }
            }
            form => Facts::new(form.types()),
        });
        facts.reduce(Facts::or).unwrap_or_default()
    }

    pub(super) fn words(self, schema: &Subschema) -> Option<Vec<String>> {
        let values = self.constants(schema)?.into_iter();
        values.map(|value| if let Value::String(word) = value { Some(word) } else { None }).collect()
    }

    fn constants(self, schema: &Subschema) -> Option<Vec<Value>> {
        let is_compared = |value: &Value| matches!(json_type(value), JsonType::Boolean | JsonType::Integer | JsonType::String);
        if let Form::Constants(values) = self.resolved(schema, &[]) { Some(values).filter(|values| values.iter().all(is_compared)) } else { None }
    }

    fn kinds(self, schema: &Subschema) -> JsonTypeSet {
        let types = self.resolved(schema, &[]).types();
        if types.contains(JsonType::Integer) { types.insert(JsonType::Number) } else { types }
    }

    // --- [INTERSECTIONS]

    pub(super) fn normal(self, schema: &Subschema, passed: &[Reference]) -> Subschema {
        let Form::AllOf(parts) = &schema.form else { return schema.clone() };
        let met = parts.iter().cloned().reduce(|left, right| self.meet(&left, &right, passed)).unwrap_or_default();
        self.normal(&Subschema { form: met.form.clone(), ..schema.clone().annotated_by(met) }, passed)
    }

    fn resolved(self, schema: &Subschema, passed: &[Reference]) -> Form {
        match self.normal(schema, passed).form {
            Form::Reference(reference) if passed.contains(&reference) => Form::Any,
            Form::Reference(reference) => match self.schemas.get(&reference) {
                Some(target) => self.resolved(target, &[passed, &[reference]].concat()),
                None => Form::Any,
            },
            form => form,
        }
    }

    fn meet(self, left: &Subschema, right: &Subschema, passed: &[Reference]) -> Subschema {
        let [one, other] = [left, right].map(|schema| self.resolved(schema, passed));
        let met = match (&one, &other) {
            (Form::Any, form) | (form, Form::Any) => form.clone(),
            (Form::AnyOf { members, tag }, _) => Form::any_of(members.iter().map(|member| self.meet(member, right, passed)).collect(), tag.clone()),
            (_, Form::AnyOf { members, tag }) => Form::any_of(members.iter().map(|member| self.meet(left, member, passed)).collect(), tag.clone()),
            (Form::Object(one), Form::Object(other)) => Form::Object(merged(one, other)),
            (Form::Object(Object { is_typed: false, .. }), form) | (form, Form::Object(Object { is_typed: false, .. })) => form.clone(),
            (Form::Constants(values), form) | (form, Form::Constants(values)) => Form::constants(values.iter().filter(|value| form.admits(value)).cloned().collect()),
            (Form::Array { items: one, minimum }, Form::Array { items: other, minimum: least }) =>
                Form::Array { items: Box::new(Subschema::all_of([one, other].map(|items| (**items).clone()))), minimum: *minimum.max(least) },
            (Form::Array { .. }, tuple @ Form::Tuple(_)) => tuple.clone(),
            (Form::Scalar(Scalar::Number), integer @ Form::Scalar(Scalar::Integer(_))) | (integer @ Form::Scalar(Scalar::Integer(_)), Form::Scalar(Scalar::Number)) => integer.clone(),
            (Form::Scalar(Scalar::Integer(one)), Form::Scalar(Scalar::Integer(other))) => {
                let (minimum, maximum) = (iter::chain(one.minimum, other.minimum).max(), iter::chain(one.maximum, other.maximum).min());
                Form::Scalar(Scalar::Integer(Integer { minimum, maximum }))
            }
            (one, other) if one.types() == other.types() => one.clone(),
            _ => Form::Never,
        };
        let form = match met {
            met if met == one => left.form.clone(),
            met if met == other => right.form.clone(),
            met => met,
        };
        Subschema { form, ..left.clone().annotated_by(right.clone()) }
    }
}

pub(super) fn marks(facts: &[Facts], tag: Option<&str>) -> Vec<Option<Mark>> {
    let objects = facts.iter().filter(|facts| facts.types.contains(JsonType::Object)).collect_vec();
    let shared = |key: &String| objects.iter().map(|object| object.properties.get(key)).collect::<Option<Vec<_>>>().unwrap_or_default();
    let is_apart = |key: &String| {
        let constants = shared(key).into_iter().map(|property| property.constants.as_ref()).collect::<Option<Vec<_>>>();
        objects.len() > 1 && constants.is_some_and(|constants| !constants.is_empty() && constants.into_iter().flatten().all_unique())
    };
    let is_typed_apart = |key: &String| {
        let properties = shared(key);
        !properties.is_empty() && properties.iter().all(|property| property.is_required) && properties.iter().array_combinations().all(|[one, other]| one.types.intersect(other.types).is_empty())
    };
    let keys = || objects.first().into_iter().flat_map(|first| first.properties.keys());
    let (tag, kind) = (keys().sorted_by_key(|key| tag != Some(key.as_str())).find(|key| is_apart(key)), keys().find(|key| is_typed_apart(key)));
    let distinct = |own: &Facts| {
        let others = objects.iter().filter(|other| !ptr::eq(**other, own)).flat_map(|other| other.properties.keys()).collect::<BTreeSet<_>>();
        let keys = own.properties.iter().filter(|(key, _)| !others.contains(key)).map(|(key, property)| (key.clone(), property.is_required)).collect_vec();
        let is_required = keys.iter().any(|(_, is_required)| *is_required);
        keys.into_iter().filter(|(_, own)| *own == is_required).map(|(key, _)| key).collect::<BTreeSet<_>>()
    };
    let has_default = objects.iter().all(|object| object.is_object()) && objects.iter().filter(|object| distinct(object).is_empty()).count() == 1;

    let mark = |own: &Facts| {
        let is_alone = facts.iter().filter(|other| !ptr::eq(*other, own)).all(|other| other.types.intersect(own.types).is_empty());
        let keys = distinct(own);
        match tag {
            Some(key) if own.is_object() => Some(Mark::Constant { key: key.clone(), values: own.properties.get(key)?.constants.clone()? }),
            _ if own.is_object() && !keys.is_empty() && (!is_alone || own.is_wrapper()) => Some(Mark::Property(keys)),
            _ if is_alone || own.is_object() && has_default => Some(Mark::Types { key: None, types: own.types }),
            _ => kind.filter(|_| own.is_object()).and_then(|key| Some(Mark::Types { key: Some(key.clone()), types: own.properties.get(key)?.types })),
        }
    };
    facts.iter().map(mark).collect()
}

fn merged(one: &Object, other: &Object) -> Object {
    let properties = one.properties.iter().merge_join_by(&other.properties, |(key, _), (name, _)| key.cmp(name)).map(|pair| match pair {
        EitherOrBoth::Left((key, property)) | EitherOrBoth::Right((key, property)) => (key.clone(), property.clone()),
        EitherOrBoth::Both((key, left), (_, right)) => (key.clone(), Subschema::all_of([left, right].map(Clone::clone))),
    });
    Object {
        properties: properties.collect(),
        required: iter::chain(&one.required, &other.required).unique().cloned().collect(),
        names: one.names.clone().or_else(|| other.names.clone()),
        others: Box::new(Subschema::all_of([&one.others, &other.others].map(|others| (**others).clone()))),
        is_typed: one.is_typed || other.is_typed,
    }
}
