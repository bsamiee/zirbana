use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use genco::{Tokens, lang::Lang, quote};
use heck::AsUpperCamelCase;
use itertools::Itertools;
use zirbana::reference::{Address, Segment};
use zirbana::resource::connection::Encoding;
use zirbana::resource::message::{Form, Message};
use zirbana::values::SettingValue;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Syntax: Lang<Item: Clone> {
    const NUMBER: &'static str;
    const INTEGER: &'static str = Self::NUMBER;
    const NULL: &'static str;

    fn scalar(encoding: Encoding) -> &'static str;

    fn constant(values: &[SettingValue]) -> Tokens<Self>;

    fn list(item: Tokens<Self>) -> Tokens<Self>;

    fn union(members: Vec<Tokens<Self>>, is_nullable: bool) -> Tokens<Self> {
        let members = members.into_iter().chain(is_nullable.then(|| quote!($(Self::NULL))));
        quote!($(for member in members join ($[' ']|$[' ']) => $member))
    }

    fn definition(name: &str, description: Option<String>, body: Body<'_, Self>) -> Option<Tokens<Self>>;
}

pub(crate) enum Body<'app, L: Lang> {
    Record(Vec<Field<'app, L>>),
    Alias(Tokens<L>),
}

pub(crate) struct Field<'app, L: Lang> {
    pub(crate) key: &'app str,
    pub(crate) is_required: bool,
    pub(crate) description: Option<String>,
    pub(crate) annotation: Tokens<L>,
}

impl<L: Lang> Field<'_, L> {
    pub(crate) fn is_identifier(&self) -> bool { self.key.starts_with(|first: char| first.is_ascii_alphabetic()) && self.key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') }
}

pub(crate) struct Messages<'app, L: Lang> {
    names: BTreeSet<String>,
    defined: BTreeMap<&'app Address, Tokens<L>>,
    pub(crate) definitions: Vec<Tokens<L>>,
}

impl<L: Lang> Default for Messages<'_, L> {
    fn default() -> Self { Self { names: BTreeSet::new(), defined: BTreeMap::new(), definitions: Vec::new() } }
}

impl<'app, L: Syntax> Messages<'app, L> {
    pub(crate) fn reference(&mut self, (address, message): &'app (Address, &Message)) -> Tokens<L> {
        self.defined.get(address).cloned().unwrap_or_else(|| {
            let queue = address.segments().last().and_then(Segment::name).map_or_default(ToString::to_string);
            let owner = format!("{}Message", AsUpperCamelCase(queue));
            let annotation = match message.form {
                Form::Object { .. } => self.render_type(&owner, message),
                _ => {
                    let name = unique_name(&mut self.names, &owner);
                    let target = self.render_type(&name, message);
                    match L::definition(&name, description(message), Body::Alias(target.clone())) {
                        Some(definition) => {
                            self.definitions.push(definition);
                            quote!($name)
                        }
                        None => target,
                    }
                }
            };
            self.defined.insert(address, annotation.clone());
            annotation
        })
    }

    fn render_type(&mut self, owner: &str, message: &Message) -> Tokens<L> {
        match &message.form {
            Form::String => quote!($(L::scalar(Encoding::Text))),
            Form::Number => quote!($(L::NUMBER)),
            Form::Integer => quote!($(L::INTEGER)),
            Form::Boolean => quote!($(L::scalar(Encoding::Flag))),
            Form::Null => quote!($(L::NULL)),
            Form::Constant { r#enum } => L::constant(r#enum.as_ref()),
            Form::Array { items } => L::list(self.render_type(&format!("{owner}Item"), items)),
            Form::Union { any_of } => {
                let nullable = any_of.iter().any(|member| member.form == Form::Null);
                let members = any_of.iter().filter(|member| member.form != Form::Null).map(|member| self.render_type(owner, member)).collect();
                L::union(members, nullable)
            }
            Form::Object { properties, required } => {
                let name = unique_name(&mut self.names, owner);
                let fields = properties.iter().map(|(key, property)| Field {
                    key,
                    is_required: required.contains(key),
                    description: description(property),
                    annotation: self.render_type(&format!("{name}{}", AsUpperCamelCase(key)), property),
                });
                let body = Body::Record(fields.collect());
                self.definitions.extend(L::definition(&name, description(message), body));
                quote!($name)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unique_name(taken: &mut BTreeSet<String>, name: &str) -> String {
    let numbered = (2_usize..).map(|number| format!("{name}{number}"));
    iter::chain([name.to_owned()], numbered).find(|name| taken.insert(name.clone())).unwrap_or_default()
}

fn description(message: &Message) -> Option<String> { message.description.as_deref().map(|text| text.split_whitespace().join(" ")) }
