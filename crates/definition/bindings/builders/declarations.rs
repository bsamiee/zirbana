use std::collections::BTreeMap;

use super::Builders;
use super::resolution::{Record, Type};
use crate::schema::suffixed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct Declared<'types, 'schema> {
    pub(super) description: Option<&'schema str>,
    pub(super) value: &'types Type<'schema>,
}

pub(super) struct Declarations<'types, 'schema>(pub(super) BTreeMap<String, Declared<'types, 'schema>>);

impl<'types, 'schema> Declarations<'types, 'schema> {
    pub(super) fn new(schema: &'types Builders<'schema>) -> Self {
        let parameters = schema.functions.iter().flat_map(|built| built.parameters().map(move |parameter| (built, parameter)));
        parameters.fold(Self(BTreeMap::new()), |declared, (built, parameter)| {
            let own = Declared { description: parameter.description, value: &parameter.accepted };
            declared.with(schema, own, &suffixed(&built.handle, [parameter.key]))
        })
    }

    fn with(self, schema: &'types Builders<'schema>, own: Declared<'types, 'schema>, name: &str) -> Self {
        let Declared { description, value } = own;
        match value {
            Type::List { item, .. } | Type::Map(item) => self.with(schema, Declared { description, value: item }, name),
            Type::Definition(target) => match schema.definitions.get(target) {
                Some(definition) => self.with(schema, Declared { description: definition.description, value: &definition.value }, target),
                None => self,
            },
            Type::Record(record) if !self.0.contains_key(&record.name) => self.declaring(&record.name, Declared { description: record.description, value }).with_fields(schema, record),
            Type::Literal(_) if !self.0.contains_key(name) => self.declaring(name, own),
            Type::Union(members) if !self.0.contains_key(name) => match Form::of(members) {
                Form::OneOrMany(item) => self.with(schema, Declared { description, value: item }, name),
                Form::Key(_) => self,
                Form::Words | Form::Choice => alternatives(members).into_iter().fold(self.declaring(name, own), |declared, member| match member {
                    Type::Record(record) => declared.with_fields(schema, record),
                    Type::Literal(_) => declared,
                    _ => declared.with(schema, Declared { description: None, value: member }, name),
                }),
            },
            Type::Record(_)
            | Type::Literal(_)
            | Type::Union(_)
            | Type::Boolean
            | Type::Integer
            | Type::Null
            | Type::Number
            | Type::String
            | Type::Identifier(_)
            | Type::Expression { .. }
            | Type::Handle(_)
            | Type::Tree { .. } => self,
        }
    }

    fn with_fields(self, schema: &'types Builders<'schema>, record: &'types Record<'schema>) -> Self {
        record.fields.iter().fold(self, |declared, (key, property)| {
            let own = Declared { description: property.description, value: &property.value };
            declared.with(schema, own, &suffixed(&record.name, [key]))
        })
    }

    fn declaring(self, name: &str, own: Declared<'types, 'schema>) -> Self { Self(self.0.into_iter().chain([(name.to_owned(), own)]).collect()) }
}

pub(super) enum Form<'types, 'schema> {
    OneOrMany(&'types Type<'schema>),
    Key(&'types str),
    Words,
    Choice,
}

impl<'types, 'schema> Form<'types, 'schema> {
    pub(super) fn of(members: &'types [Type<'schema>]) -> Self {
        match members {
            [item, Type::List { item: listed, .. }] | [Type::List { item: listed, .. }, item] if **listed == *item => Self::OneOrMany(item),
            [Type::String, Type::Handle(request)] | [Type::Handle(request), Type::String] => Self::Key(request),
            _ if members.iter().all(|member| matches!(member, Type::Literal(_))) => Self::Words,
            _ => Self::Choice,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn alternatives<'types, 'schema>(members: &'types [Type<'schema>]) -> Vec<&'types Type<'schema>> {
    members.iter().flat_map(|member| if let Type::Union(nested) = member { alternatives(nested) } else { vec![member] }).collect()
}

pub(super) fn literals<'types>(value: &'types Type<'_>) -> Option<Vec<&'types str>> {
    match value {
        Type::Literal(word) => Some(vec![word]),
        Type::Union(members) if matches!(Form::of(members), Form::Words) => members.iter().map(literals).collect::<Option<Vec<_>>>().map(|words| words.concat()),
        _ => None,
    }
}
