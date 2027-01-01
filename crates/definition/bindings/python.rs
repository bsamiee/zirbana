use core::iter;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, register};
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::{Either, Itertools};
use serde_json::Value;
use zirbana::resource::message::Scalar;

use crate::names::{is_identifier, unreserved};
use crate::types::{Body, Declaration, Field, Others, Shape, Type, Types, Union};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Spelling {
    pub json: &'static str,
    pub list: &'static str = "list",
    pub map: &'static str = "dict",
    pub is_deferred: bool,
}

impl Spelling {
    pub fn annotation(self, annotation: &Type) -> python::Tokens { self.spelled(annotation, &|name| quote!($name)) }

    pub fn declarations(self, types: &Types) -> impl Iterator<Item = python::Tokens> {
        types.declarations.iter().rev().map(move |(name, declaration)| self.declared(name, declaration, &|name| quote!($name), &str::to_owned))
    }

    pub(crate) fn spelled(self, annotation: &Type, named: &impl Fn(&str) -> python::Tokens) -> python::Tokens {
        annotation.render(&|shape| match shape {
            Shape::Any => quote!($(self.json)),
            Shape::Scalar(Scalar::Number) => quote!(float),
            Shape::Scalar(Scalar::Integer(_)) => quote!(int),
            Shape::Scalar(Scalar::Boolean) => quote!(bool),
            Shape::Scalar(Scalar::Null) => quote!(None),
            Shape::Scalar(Scalar::String) | Shape::Formatted(_) => quote!(str),
            Shape::Constants(values) => literal(values),
            Shape::Word { word, .. } => literal([Value::from(word.text)]),
            Shape::List { item, .. } => quote!($(self.list)[$item]),
            Shape::OneOrMany(item) => quote!($(&item) | $(self.list)[$(&item)]),
            Shape::Tuple { items, .. } => quote!($(self.list)[$(union(items.into_iter().unique()))]),
            Shape::Map { names, values } => quote!($(self.map)[$(names.map_or_else(|| quote!(str), |names| named(&names))), $values]),
            Shape::Nullable(value) => quote!($value | None),
            Shape::Named(name) => quote!($(named(&name))),
            Shape::Applied { name, argument } => quote!($(named(&name))[$argument]),
            Shape::Parameter => quote!(T),
        })
    }

    pub(crate) fn declared(
        self,
        name: &str,
        Declaration { description, is_generic, body, .. }: &Declaration,
        named: &impl Fn(&str) -> python::Tokens,
        documented: &impl Fn(&str) -> String,
    ) -> python::Tokens {
        let documentation = description.as_deref().map(|text| documentation(&documented(text)));
        let parameters = if *is_generic { "[T]" } else { "" };
        let Body::Record { fields, others } = body else {
            return quote! {
                type $name$parameters = $(self.body(body, named))
                $documentation
            };
        };
        let evaluated = |annotation: &Type| -> python::Tokens {
            let written = self.spelled(annotation, named);
            let is_later = self.is_deferred || annotation.names().any(|later| later.as_str() <= name);
            let text = is_later.then(|| written.to_string().ok()).flatten();
            text.map_or(written, |text| quote!($(register(python::import("typing", "Literal")))$(quoted(text))))
        };
        let keywords: python::Tokens = match others {
            Others::Allowed => quote!(),
            Others::Refused => quote!(, closed=True),
            Others::Typed(value) => quote!(, extra_items=$(evaluated(value))),
        };
        let members = fields.iter().map(|Field { key, description, is_required, is_deprecated, annotation, .. }| Member {
            key,
            description: description.as_deref().map(documented),
            is_required: *is_required,
            is_deprecated: *is_deprecated,
            annotation: if self.is_deferred && is_plain(key) { self.spelled(annotation, named) } else { evaluated(annotation) },
        });
        typed_dict(name, parameters, documentation, &members.collect_vec(), &keywords)
    }

    pub(crate) fn body(self, body: &Body, named: &impl Fn(&str) -> python::Tokens) -> python::Tokens {
        match body {
            Body::Record { .. } => quote!($(self.map)[str, object]),
            Body::Words { words, is_open } => union(iter::once(literal(words.iter().map(|word| Value::from(word.text.as_str())))).chain(is_open.then(|| quote!(str)))),
            Body::Union(Union { cases, .. }) => {
                let (words, others): (Vec<_>, Vec<_>) = cases.iter().partition_map(|case| {
                    if let Shape::Word { word, .. } = &case.annotation.0 { Either::Left(Value::from(word.text.as_str())) } else { Either::Right(self.spelled(&case.annotation, named)) }
                });
                union((!words.is_empty()).then(|| literal(words)).into_iter().chain(others).unique())
            }
            Body::Alias(target) | Body::Recursive(target) => self.spelled(target, named),
        }
    }
}

struct Member<'record> {
    key: &'record str,
    description: Option<String>,
    is_required: bool,
    is_deprecated: bool,
    annotation: python::Tokens,
}

impl Member<'_> {
    fn annotation(&self) -> python::Tokens {
        let annotation = &self.annotation;
        if self.is_required { annotation.clone() } else { quote!($(python::import("typing", "NotRequired"))[$annotation]) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LAYOUT]

pub fn blocks(blocks: impl IntoIterator<Item = python::Tokens>) -> python::Tokens { quote!($("\n")$(for block in blocks join ($("\n\n")) => $block$['\r'])) }

pub fn documentation(text: &str) -> python::Tokens {
    let lines = text.lines().map(|line| line.trim_end().replace('\\', r"\\").replace('"', r#"\""#)).collect_vec();
    match lines.as_slice() {
        [] => quote!(),
        [line] => quote!($(format!(r#""""{line}""""#))),
        [first, rest @ ..] => quote!($(format!(r#""""{first}"#))$(for line in rest => $(if line.is_empty() { $['\n'] } else { $['\r']$line }))$['\r']$("\"\"\"")),
    }
}

pub(crate) fn listed(open: &python::Tokens, items: &[python::Tokens], close: &str) -> python::Tokens {
    const LINE_LENGTH: usize = 120;
    let line: python::Tokens = quote!($open$(for item in items join (, ) => $item)$close);
    if line.to_string().is_ok_and(|text| text.len() < LINE_LENGTH && !text.contains('\n')) {
        return line;
    }
    quote! {
        $open
            $(for item in items => $item,$['\r'])
        $close
    }
}

fn typed_dict(name: &str, parameters: &str, documented: Option<python::Tokens>, members: &[Member<'_>], keywords: &python::Tokens) -> python::Tokens {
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
                $(documentation(&iter::chain(member.is_deprecated.then_some("Deprecated."), member.description.as_deref()).join(" ")))
                $['\r']
            )
    }
}

// --- [ANNOTATIONS]

pub fn union(members: impl Iterator<Item = python::Tokens>) -> python::Tokens { quote!($(for member in members join ($[' ']|$[' ']) => $member)) }

pub(crate) fn literal(values: impl IntoIterator<Item = Value>) -> python::Tokens {
    let constants = values.into_iter().map(|value| match value {
        Value::Bool(flag) => AsUpperCamelCase(flag.to_string()).to_string(),
        value => value.to_string(),
    });
    listed(&quote!($(python::import("typing", "Literal"))$("[")), &constants.map(|constant| quote!($constant)).collect_vec(), "]")
}

// --- [NAMES]

pub fn identifier(word: &str) -> String {
    const RESERVED: &str = "and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with \
        yield";
    unreserved(AsSnakeCase(word).to_string(), RESERVED)
}

pub(crate) fn is_plain(key: &str) -> bool {
    is_identifier(key) && key.starts_with(char::is_lowercase) && !matches!(key, "bool" | "dict" | "float" | "int" | "list" | "str") && !identifier(key).ends_with('_')
}
