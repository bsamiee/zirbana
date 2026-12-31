use core::iter;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, register};
use heck::AsUpperCamelCase;
use itertools::Itertools;
use serde_json::Value;
use zirbana::names::python_identifier;
use zirbana::resource::message::Scalar;

use crate::names::is_identifier;
use crate::types::{Body, Declaration, Field, Others, Shape, Type, Types, Union};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Member<'record> {
    pub key: &'record str,
    pub description: Option<&'record str>,
    pub is_required: bool,
    pub is_deprecated: bool,
    pub annotation: python::Tokens,
}

impl Member<'_> {
    fn annotation(&self) -> python::Tokens {
        let annotation = &self.annotation;
        if self.is_required { annotation.clone() } else { quote!($(python::import("typing", "NotRequired"))[$annotation]) }
    }

    fn documentation(&self) -> Option<String> {
        let text = iter::chain(self.is_deprecated.then_some("Deprecated."), self.description).join(" ");
        (!text.is_empty()).then(|| documentation(&text))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Spelling {
    pub json: &'static str,
    pub is_deferred: bool,
}

impl Spelling {
    pub fn annotation(self, annotation: &Type) -> python::Tokens { annotation.render(&|shape| self.spell(shape, |name| quote!($name))) }

    pub fn declarations(self, types: &Types) -> impl Iterator<Item = python::Tokens> { types.declarations.iter().rev().map(move |(name, declaration)| self.declared(name, declaration)) }

    pub(crate) fn spell(self, shape: Shape<python::Tokens>, named: impl Fn(String) -> python::Tokens) -> python::Tokens {
        match shape {
            Shape::Any => quote!($(self.json)),
            Shape::Scalar(Scalar::Number) => quote!(float),
            Shape::Scalar(Scalar::Integer(_)) => quote!(int),
            Shape::Scalar(Scalar::Boolean) => quote!(bool),
            Shape::Scalar(Scalar::Null) => quote!(None),
            Shape::Scalar(Scalar::String) | Shape::Formatted(_) => quote!(str),
            Shape::Constants(values) => literal(&values),
            Shape::Word { word, .. } => literal(&[Value::from(word)]),
            Shape::List { item, .. } => quote!(list[$item]),
            Shape::Tuple { items, .. } => quote!(list[$(union(items.into_iter().unique()))]),
            Shape::Map { names, values } => quote!(dict[$(names.map_or_else(|| quote!(str), named)), $values]),
            Shape::Nullable(value) => quote!($value | None),
            Shape::Named(name) => named(name),
            Shape::Applied { name, argument } => quote!($(named(name))[$argument]),
            Shape::Parameter => quote!(T),
        }
    }

    // --- [DECLARATIONS]

    fn declared(self, name: &str, Declaration { description, is_generic, body }: &Declaration) -> python::Tokens {
        let documented = description.as_deref().map(documentation);
        let parameters = if *is_generic { "[T]" } else { "" };
        let target: python::Tokens = match body {
            Body::Record { fields, others } => return self.record(name, parameters, documented, fields, others),
            Body::Words { words, is_open } => {
                let words = literal(&words.iter().map(|word| Value::from(word.text.as_str())).collect_vec());
                union(iter::chain([words], is_open.then(|| quote!(str))))
            }
            Body::Union(Union { cases, .. }) => union(cases.iter().map(|case| self.annotation(&case.annotation)).unique()),
            Body::Alias(target) => self.annotation(target),
        };
        quote! {
            type $name$parameters = $target
            $documented
        }
    }

    fn record(self, name: &str, parameters: &str, documented: Option<String>, fields: &[Field], others: &Others) -> python::Tokens {
        let keywords: python::Tokens = match others {
            Others::Allowed => quote!(),
            Others::Refused => quote!(, closed=True),
            Others::Typed(value) => quote!(, extra_items=$(self.evaluated(name, value))),
        };
        let members = fields.iter().map(|Field { key, description, is_required, is_deprecated, annotation, .. }| Member {
            key,
            description: description.as_deref(),
            is_required: *is_required,
            is_deprecated: *is_deprecated,
            annotation: if self.is_deferred && is_plain(key) { self.annotation(annotation) } else { self.evaluated(name, annotation) },
        });
        typed_dict(name, parameters, documented, &members.collect_vec(), &keywords)
    }

    fn evaluated(self, owner: &str, annotation: &Type) -> python::Tokens {
        let written = self.annotation(annotation);
        let is_later = annotation.names().any(|name| name.as_str() <= owner);
        let text = is_later.then(|| written.to_string().ok()).flatten();
        text.map_or(written, |text| quote!($(register(python::import("typing", "Literal")))$(quoted(text))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn blocks(blocks: impl IntoIterator<Item = python::Tokens>) -> python::Tokens { quote!($("\n")$(for block in blocks join ($("\n\n")) => $block$['\r'])) }

pub fn typed_dict(name: &str, parameters: &str, documented: Option<String>, members: &[Member<'_>], keywords: &python::Tokens) -> python::Tokens {
    let typed_dict = &python::import("typing", "TypedDict");
    let (plain, others): (Vec<_>, Vec<_>) = members.iter().partition(|member| is_plain(member.key));
    let keyed = |class: &str, keywords: Option<&python::Tokens>| -> python::Tokens {
        quote! {
            $class = $typed_dict($(quoted(class)), {
                $(for member in &others => $(Value::from(member.key).to_string()): $(member.annotation()),$['\r'])
            }$keywords)
        }
    };
    if plain.is_empty() && parameters.is_empty() {
        return quote! {
            $(keyed(name, Some(keywords)))
            $documented
        };
    }
    let base = format!("_{name}");
    let (above, base): (Option<python::Tokens>, python::Tokens) = if others.is_empty() { (None, quote!($typed_dict)) } else { (Some(quote!($(keyed(&base, None))$("\n\n"))), quote!($(&base))) };
    quote! {
        $above
        class $name$parameters($base$keywords):
            $(if documented.is_some() => $documented$['\n'])
            $(for member in plain =>
                $(member.key): $(member.annotation())
                $(member.documentation())
                $['\r']
            )
    }
}

pub fn documentation(text: &str) -> String { format!(r#""""{}""""#, text.replace('\\', r"\\").replace('"', r#"\""#)) }

pub fn union(members: impl Iterator<Item = python::Tokens>) -> python::Tokens { quote!($(for member in members join ($[' ']|$[' ']) => $member)) }

fn literal(values: &[Value]) -> python::Tokens { quote!($(python::import("typing", "Literal"))[$(values.iter().map(constant).join(", "))]) }

fn constant(value: &Value) -> String {
    match value {
        Value::Bool(flag) => AsUpperCamelCase(flag.to_string()).to_string(),
        value => value.to_string(),
    }
}

pub(crate) fn is_plain(key: &str) -> bool {
    is_identifier(key) && key.starts_with(char::is_lowercase) && !matches!(key, "bool" | "dict" | "float" | "int" | "list" | "str") && !python_identifier(key).ends_with('_')
}
