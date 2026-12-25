use core::iter;
use std::collections::HashSet;

use heck::AsUpperCamelCase;
use strum::VariantArray;
use zirbana::resource::connection::{Encoding, Interface};
use zirbana::resource::message::{Form, Message};
use zirbana::resource::postgres::Setting;

// --- [VALUES] --------------------------------------------------------------------------

const RESERVED: &str = "Annotated Any Array Bool Callable ClassVar Decode Entry False Fault Fixture Float Func Function IReadOnlyList Int JsonElement List Literal Mapping None NotRequired Object \
    Parsed Port Promise Query Read Readonly ReadonlyArray Record RequestInit Resource ResourceValues Resources Response Scalars Secret Statement Str True TypedDict Values Variables";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) enum Type<'app> {
    Scalar(Encoding),
    Number,
    Null,
    Constant(Vec<&'app Setting>),
    List(Box<Self>),
    Union(Vec<Self>),
    Record(String),
    Alias { name: String, target: Box<Self> },
}

pub(crate) struct Definition<'app> {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) body: Body<'app>,
}

pub(crate) enum Body<'app> {
    Record(Vec<Field<'app>>),
    Alias(Type<'app>),
}

pub(crate) struct Field<'app> {
    pub(crate) key: &'app str,
    pub(crate) is_required: bool,
    pub(crate) description: Option<String>,
    pub(crate) typed: Type<'app>,
}

impl Field<'_> {
    pub(crate) fn is_identifier(&self) -> bool { self.key.starts_with(|first: char| first.is_ascii_alphabetic()) && self.key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') }
}

pub(crate) struct Messages<'app> {
    taken: HashSet<String>,
    defined: Vec<(String, &'app Message, Type<'app>)>,
    pub(crate) definitions: Vec<Definition<'app>>,
}

impl Default for Messages<'_> {
    fn default() -> Self {
        let taken = iter::chain(Interface::VARIANTS.iter().map(ToString::to_string), RESERVED.split_whitespace().map(ToOwned::to_owned)).collect();
        Self { taken, defined: Vec::new(), definitions: Vec::new() }
    }
}

impl<'app> Messages<'app> {
    pub(crate) fn define(&mut self, named: &str, message: &'app Message) -> Type<'app> {
        let key = AsUpperCamelCase(named).to_string();
        let earlier = self.defined.iter().find(|(owner, stated, _)| *owner == key && *stated == message).map(|(.., typed)| typed.clone());
        earlier.unwrap_or_else(|| {
            let owner = if self.taken.contains(&key) { format!("{key}Message") } else { key.clone() };
            let typed = if let Form::Object(_) = message.form {
                self.typed(&owner, message)
            } else {
                let name = distinct(&mut self.taken, &owner);
                let target = self.typed(&name, message);
                self.definitions.push(Definition { name: name.clone(), description: described(message), body: Body::Alias(target.clone()) });
                Type::Alias { name, target: target.into() }
            };
            self.defined.push((key, message, typed.clone()));
            typed
        })
    }

    fn typed(&mut self, owner: &str, message: &'app Message) -> Type<'app> {
        match &message.form {
            Form::String => Type::Scalar(Encoding::Text),
            Form::Number => Type::Number,
            Form::Integer => Type::Scalar(Encoding::Integer),
            Form::Boolean => Type::Scalar(Encoding::Flag),
            Form::Null => Type::Null,
            Form::Constant(values) => Type::Constant(values.iter().collect()),
            Form::Array(item) => Type::List(self.typed(&format!("{owner}Item"), item).into()),
            Form::Union(members) => Type::Union(members.iter().map(|member| self.typed(owner, member)).collect()),
            Form::Object(properties) => {
                let name = distinct(&mut self.taken, owner);
                let fields = properties.iter().map(|(key, property)| Field {
                    key,
                    is_required: property.is_required,
                    description: described(&property.message),
                    typed: self.typed(&format!("{name}{}", AsUpperCamelCase(key)), &property.message),
                });
                let body = Body::Record(fields.collect());
                self.definitions.push(Definition { name: name.clone(), description: described(message), body });
                Type::Record(name)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn distinct(taken: &mut HashSet<String>, name: &str) -> String {
    let numbered = (2_usize..).map(|number| format!("{name}{number}"));
    iter::chain([name.to_owned()], numbered).find(|name| taken.insert(name.clone())).unwrap_or_default()
}

fn described(message: &Message) -> Option<String> { message.description.as_deref().map(|text| text.split_whitespace().collect::<Vec<_>>().join(" ")) }
