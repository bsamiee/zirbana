use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use heck::AsUpperCamelCase;
use itertools::Itertools;
use zirbana::app::App;
use zirbana::reference::{Address, Segment};
use zirbana::resource::message::{AdditionalProperties, Form, Message, Scalar, Subschema};
use zirbana::values::SettingValue;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Type<'app> {
    Scalar(Scalar),
    Constant(&'app SettingValue),
    Word { name: String, word: &'app str },
    List(Box<Self>),
    Map(Box<Self>),
    Nullable(Box<Self>),
    Named(String),
}

impl Type<'_> {
    pub(crate) fn leaf(&self) -> &Self {
        match self {
            Self::List(part) | Self::Map(part) | Self::Nullable(part) => part.leaf(),
            Self::Scalar(_) | Self::Constant(_) | Self::Word { .. } | Self::Named(_) => self,
        }
    }

    pub(crate) fn declaration(&self) -> Option<&str> { if let Self::Named(name) = self.leaf() { Some(name) } else { None } }
}

pub(crate) struct Declaration<'app> {
    pub(crate) description: Option<String>,
    pub(crate) body: Body<'app>,
}

pub(crate) enum Body<'app> {
    Record { fields: Vec<Field<'app>>, others: Others<'app> },
    Words(Vec<Word<'app>>),
    Union { members: Vec<Type<'app>>, tag: Option<Tag<'app>> },
    Alias(Type<'app>),
}

pub(crate) struct Field<'app> {
    pub(crate) key: &'app str,
    pub(crate) description: Option<String>,
    pub(crate) is_required: bool,
    pub(crate) annotation: Type<'app>,
}

pub(crate) enum Others<'app> {
    Allowed,
    Refused,
    Typed(Type<'app>),
}

pub(crate) struct Word<'app> {
    pub(crate) text: &'app str,
    pub(crate) description: Option<String>,
}

pub(crate) struct Tag<'app> {
    pub(crate) key: &'app str,
    pub(crate) words: Vec<&'app str>,
}

pub(crate) struct Case<'app> {
    pub(crate) union: String,
    pub(crate) key: &'app str,
}

pub(crate) struct Messages<'app> {
    pub(crate) names: BTreeMap<Address, String>,
    pub(crate) declarations: BTreeMap<String, Declaration<'app>>,
    pub(crate) cases: BTreeMap<String, Case<'app>>,
}

impl<'app> Messages<'app> {
    pub(crate) fn target(&self, alias: &str) -> Option<&Type<'app>> { if let Body::Alias(target) = &self.declarations.get(alias)?.body { Some(target) } else { None } }

    pub(crate) fn is_recursive(&self, alias: &str) -> bool {
        let next = |name: &str| self.target(name).and_then(Type::declaration);
        iter::successors(next(alias), |&name| next(name)).take(self.declarations.len()).any(|name| name == alias)
    }

    pub(crate) fn fields<'record>(&self, record: &str, fields: &'record [Field<'app>]) -> Vec<&'record Field<'app>> {
        let tag = self.cases.get(record).map(|case| case.key);
        fields.iter().filter(|field| Some(field.key) != tag).collect()
    }
}

impl<'app> From<&'app App> for Messages<'app> {
    fn from(app: &'app App) -> Self {
        let messages = app.resources.iter().filter_map(|(key, request)| Some((request.address(&app.id, key), request.message()?))).collect::<BTreeMap<_, _>>();
        let mut taken = BTreeSet::new();
        let lowered = messages.into_iter().map(|(address, message)| {
            let queue = address.segments().last().and_then(Segment::name).map_or_default(ToString::to_string);
            let prefix = format!("{}Message", AsUpperCamelCase(queue));
            let (name, declarations) = Lowering { message, prefix, taken: &mut taken, names: BTreeMap::new(), declarations: BTreeMap::new() }.declarations();
            ((address, name), declarations)
        });
        let (names, declarations): (BTreeMap<_, _>, Vec<_>) = lowered.unzip();
        let declarations = declarations.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let tagged = declarations.iter().filter_map(|(name, declaration)| if let Body::Union { members, tag: Some(Tag { key, .. }) } = &declaration.body { Some((name, members, *key)) } else { None });
        let cases = tagged.flat_map(|(union, members, key)| members.iter().filter_map(Type::declaration).map(move |record| (record.to_owned(), Case { union: union.clone(), key }))).collect();
        Self { names, declarations, cases }
    }
}

struct Lowering<'app, 'names> {
    message: &'app Message,
    prefix: String,
    taken: &'names mut BTreeSet<String>,
    names: BTreeMap<Option<&'app str>, String>,
    declarations: BTreeMap<String, Declaration<'app>>,
}

impl<'app> Lowering<'app, '_> {
    fn declarations(mut self) -> (String, BTreeMap<String, Declaration<'app>>) {
        let message = self.message;
        let schemas = message.schemas().map(|(definition, schema)| (self.name(definition), schema)).collect_vec();
        for (name, schema) in schemas {
            let body = if schema.alternatives().into_iter().any(is_null) { Body::Alias(self.annotation(&format!("{name}Value"), schema)) } else { self.body(&name, schema) };
            self.declarations.insert(name, Declaration { description: description(schema), body });
        }
        (self.name(None), self.declarations)
    }

    // --- [NAMES]

    fn name(&mut self, definition: Option<&'app str>) -> String {
        let Self { prefix, taken, names, .. } = self;
        names.entry(definition).or_insert_with(|| unique_name(taken, &format!("{prefix}{}", AsUpperCamelCase(definition.unwrap_or_default())))).clone()
    }

    fn named(&mut self, place: &str, schema: &Subschema, body: Body<'app>) -> Type<'app> {
        match body {
            Body::Alias(target) => target,
            Body::Words(words) if let &[Word { text, .. }] = words.as_slice() => Type::Word { name: unique_name(self.taken, place), word: text },
            body => {
                let name = unique_name(self.taken, place);
                self.declarations.insert(name.clone(), Declaration { description: description(schema), body });
                Type::Named(name)
            }
        }
    }

    // --- [SCHEMAS]

    fn annotation(&mut self, place: &str, schema: &'app Subschema) -> Type<'app> {
        let body = self.body(place, schema);
        self.named(place, schema, body)
    }

    fn body(&mut self, place: &str, schema: &'app Subschema) -> Body<'app> {
        match &schema.form {
            Form::Scalar { r#type } => Body::Alias(Type::Scalar(*r#type)),
            Form::Reference { target } => Body::Alias(Type::Named(self.name(target.definition()))),
            Form::Array { items } => Body::Alias(Type::List(self.annotation(&format!("{place}Item"), items).into())),
            Form::Constant { r#enum } => self.constants(place, r#enum.iter().map(|value| (value, None))),
            Form::Object { properties, additional_properties: AdditionalProperties::Typed(value), .. } if properties.is_empty() =>
                Body::Alias(Type::Map(self.annotation(&format!("{place}Value"), value).into())),
            Form::Object { properties, required, additional_properties } => {
                let fields = properties.iter().map(|(key, property)| Field {
                    key,
                    description: description(property),
                    is_required: required.contains(key),
                    annotation: self.annotation(&format!("{place}{}", AsUpperCamelCase(key)), property),
                });
                let fields = fields.collect();
                let others = match additional_properties {
                    AdditionalProperties::Allowed(true) => Others::Allowed,
                    AdditionalProperties::Allowed(false) => Others::Refused,
                    AdditionalProperties::Typed(value) => Others::Typed(self.annotation(&format!("{place}Value"), value)),
                };
                Body::Record { fields, others }
            }
            Form::AnyOf { .. } | Form::OneOf { .. } => {
                let (nulls, schemas): (Vec<_>, Vec<_>) = schema.alternatives().into_iter().partition(|alternative| is_null(alternative));
                let body = match schemas.as_slice() {
                    [] => return Body::Alias(Type::Scalar(Scalar::Null)),
                    &[only] => self.body(place, only),
                    several if let Some(values) = constant_values(several) => self.constants(place, values),
                    several => self.union(place, several),
                };
                if nulls.is_empty() { body } else { Body::Alias(Type::Nullable(self.named(place, schema, body).into())) }
            }
        }
    }

    fn constants(&mut self, place: &str, values: impl IntoIterator<Item = (&'app SettingValue, Option<String>)>) -> Body<'app> {
        let mut seen = BTreeSet::new();
        let values = values.into_iter().filter(|(value, _)| seen.insert(*value)).collect_vec();
        let words = values.iter().cloned().map(|(value, description)| Some(Word { text: text(value)?, description })).collect::<Option<Vec<_>>>();
        match (words, values.as_slice()) {
            (Some(words), _) => Body::Words(words),
            (None, &[(only, _)]) => Body::Alias(Type::Constant(only)),
            (None, values) => {
                let members = values.iter().map(|&(value, _)| match text(value) {
                    Some(word) => Type::Word { name: unique_name(self.taken, &format!("{place}{}", pascal(word))), word },
                    None => Type::Constant(value),
                });
                Body::Union { members: members.collect(), tag: None }
            }
        }
    }

    fn union(&mut self, place: &str, schemas: &[&'app Subschema]) -> Body<'app> {
        let tag = self.tag(schemas);
        let label = |schema: &'app Subschema| word(schema).or_else(|| words(schema).into_values().next()).unwrap_or("variant");
        let labels = tag.as_ref().map_or_else(|| schemas.iter().copied().map(label).collect(), |tag| tag.words.clone());
        let members = iter::zip(schemas.iter().copied(), labels).map(|(schema, suffix)| self.annotation(&format!("{place}{}", AsUpperCamelCase(suffix)), schema)).collect();
        Body::Union { members, tag }
    }

    fn tag(&self, schemas: &[&'app Subschema]) -> Option<Tag<'app>> {
        let objects = schemas.iter().copied().map(|schema| self.sole_use(schema).map(words)).collect::<Option<Vec<_>>>()?;
        objects.first()?.keys().copied().find_map(|key| {
            let words = objects.iter().map(|object| object.get(key).copied()).collect::<Option<Vec<_>>>()?;
            words.iter().all_unique().then_some(Tag { key, words })
        })
    }

    fn sole_use(&self, schema: &'app Subschema) -> Option<&'app Subschema> {
        let Form::Reference { target } = &schema.form else { return Some(schema) };
        let is_only = self.message.references().filter(|reference| *reference == target).count() == 1;
        target.definition().filter(|_| is_only).and_then(|definition| self.message.definitions.get(definition))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn unique_name(taken: &mut BTreeSet<String>, name: &str) -> String {
    let numbered = |count: usize| match count {
        0 => name.to_owned(),
        count => format!("{name}{}", count + 1),
    };
    let unique = numbered((0..=taken.len()).take_while(|&count| taken.contains(&numbered(count))).count());
    taken.insert(unique.clone());
    unique
}

pub(crate) fn unique_names<'reserved>(reserved: impl IntoIterator<Item = &'reserved str>, names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut taken = reserved.into_iter().map(str::to_owned).collect();
    names.into_iter().map(|name| unique_name(&mut taken, &name)).collect()
}

pub(crate) fn pascal(word: &str) -> String {
    match AsUpperCamelCase(word).to_string() {
        name if name.is_empty() => "Value".to_owned(),
        name if name.starts_with(char::is_alphabetic) => name,
        name => format!("_{name}"),
    }
}

pub(crate) fn is_identifier(key: &str) -> bool { key.starts_with(|first: char| first.is_ascii_alphabetic()) && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') }

// --- [SCHEMAS]

fn is_null(schema: &Subschema) -> bool { schema.form == Form::Scalar { r#type: Scalar::Null } }

fn description(schema: &Subschema) -> Option<String> { schema.description.as_deref().map(|text| text.split_whitespace().join(" ")) }

fn text(value: &SettingValue) -> Option<&str> { if let SettingValue::Text(text) = value { Some(text) } else { None } }

fn constant_values<'app>(schemas: &[&'app Subschema]) -> Option<Vec<(&'app SettingValue, Option<String>)>> {
    let values = schemas.iter().map(|schema| if let Form::Constant { r#enum } = &schema.form { Some(r#enum.iter().map(move |value| (value, description(schema)))) } else { None });
    values.collect::<Option<Vec<_>>>().map(|values| values.into_iter().flatten().collect())
}

fn word(schema: &Subschema) -> Option<&str> { if let Form::Constant { r#enum } = &schema.form { text(r#enum.iter().exactly_one().ok()?) } else { None } }

fn words(schema: &Subschema) -> BTreeMap<&str, &str> {
    let Form::Object { properties, required, .. } = &schema.form else { return BTreeMap::new() };
    required.iter().filter_map(|key| Some((key.as_str(), word(properties.get(key)?)?))).collect()
}
