use core::iter;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, register};
use heck::AsUpperCamelCase;
use itertools::Itertools;
use serde_json::Value;
use zirbana::names::python_identifier;
use zirbana::resource::message::Scalar;

use super::{blocks, docstring, module};
use crate::access::Access;
use crate::messages::{Body, Declaration, Field, Others, Type, Types, Union};
use crate::names::is_identifier;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Member<'record> {
    pub(super) key: &'record str,
    pub(super) description: Option<&'record str>,
    pub(super) is_required: bool,
    pub(super) is_deprecated: bool,
    pub(super) annotation: python::Tokens,
}

impl Member<'_> {
    fn documentation(&self) -> Option<String> {
        let text = iter::chain(self.is_deprecated.then_some("Deprecated."), self.description).join(" ");
        (!text.is_empty()).then(|| documentation(&text))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(access: &Access<'_>) -> String { module(access, "Messages", &blocks(declarations(&access.messages.types))) }

pub(super) fn declarations(types: &Types) -> impl Iterator<Item = python::Tokens> { types.declarations.iter().rev().map(|(name, declaration)| declared(name, declaration)) }

fn declared(name: &str, Declaration { description, body }: &Declaration) -> python::Tokens {
    let documented = description.as_deref().map(documentation);
    let target: python::Tokens = match body {
        Body::Record { fields, others } => return record(name, documented, fields, others),
        Body::Words { words, is_open } => {
            let words = literal(&words.iter().map(|word| Value::from(word.text.as_str())).collect_vec());
            union(iter::chain([words], is_open.then(|| quote!(str))))
        }
        Body::Union(Union { cases, .. }) => union(cases.iter().map(|case| annotated(&case.annotation))),
        Body::Alias(target) => annotated(target),
    };
    quote! {
        type $name = $target
        $documented
    }
}

fn record(name: &str, documented: Option<String>, fields: &[Field], others: &Others) -> python::Tokens {
    let keywords: python::Tokens = match others {
        Others::Allowed => quote!(),
        Others::Refused => quote!(, closed=True),
        Others::Typed(value) => quote!(, extra_items=$(evaluated(name, value))),
    };
    let members = fields.iter().map(|Field { key, description, is_required, is_deprecated, annotation }| Member {
        key,
        description: description.as_deref(),
        is_required: *is_required,
        is_deprecated: *is_deprecated,
        annotation: evaluated(name, annotation),
    });
    typed_dict(name, documented, &members.collect_vec(), &keywords)
}

pub(super) fn typed_dict(name: &str, documented: Option<String>, members: &[Member<'_>], keywords: &python::Tokens) -> python::Tokens {
    let typed_dict = &python::import("typing", "TypedDict");
    let annotation =
        |Member { is_required, annotation, .. }: &Member<'_>| -> python::Tokens { if *is_required { quote!($annotation) } else { quote!($(python::import("typing", "NotRequired"))[$annotation]) } };
    if is_class(members.iter().map(|member| member.key)) {
        quote! {
            class $name($typed_dict$keywords):
                $(if documented.is_some() => $documented$['\n'])
                $(for member in members =>
                    $(member.key): $(annotation(member))
                    $(member.documentation())
                    $['\r']
                )
        }
    } else {
        quote! {
            $name = $typed_dict($(quoted(name)), {
                $(for member in members => $(Value::from(member.key).to_string()): $(annotation(member)),$['\r'])
            }$keywords)
            $documented
        }
    }
}

fn is_class<'record>(keys: impl IntoIterator<Item = &'record str>) -> bool { keys.into_iter().map(is_plain).reduce(|all, is_plain| all && is_plain).unwrap_or_default() }

fn is_plain(key: &str) -> bool {
    is_identifier(key) && key.starts_with(char::is_lowercase) && !matches!(key, "bool" | "dict" | "float" | "int" | "list" | "str") && !python_identifier(key).ends_with('_')
}

pub(super) fn documentation(text: &str) -> String { docstring(&text.replace('\\', r"\\").replace('"', r#"\""#)) }

// --- [TYPES]

fn evaluated(owner: &str, annotation: &Type) -> python::Tokens {
    let written = annotated(annotation);
    let is_later = annotation.names().any(|name| name <= owner);
    let text = is_later.then(|| written.to_string().ok()).flatten();
    text.map_or(written, |text| quote!($(register(python::import("typing", "Literal")))$(quoted(text))))
}

pub(super) fn annotated(annotation: &Type) -> python::Tokens {
    match annotation {
        Type::Any => quote!(object),
        Type::Scalar(scalar) => quote!($(name(*scalar))),
        Type::Constants(values) => literal(values),
        Type::Word { word, .. } => literal(&[Value::from(word.as_str())]),
        Type::List(item) => quote!(list[$(annotated(item))]),
        Type::Map { names, values } => quote!(dict[$(names.as_deref().unwrap_or("str")), $(annotated(values))]),
        Type::Tuple { items, .. } => quote!(list[$(union(items.iter().unique().map(annotated)))]),
        Type::Nullable(value) => quote!($(annotated(value)) | None),
        Type::Named(name) => quote!($name),
    }
}

pub(super) fn union(members: impl Iterator<Item = python::Tokens>) -> python::Tokens { quote!($(for member in members join ($[' ']|$[' ']) => $member)) }

const fn name(scalar: Scalar) -> &'static str {
    match scalar {
        Scalar::String => "str",
        Scalar::Number => "float",
        Scalar::Integer(_) => "int",
        Scalar::Boolean => "bool",
        Scalar::Null => "None",
    }
}

fn literal(values: &[Value]) -> python::Tokens { quote!($(python::import("typing", "Literal"))[$(values.iter().map(constant).join(", "))]) }

fn constant(value: &Value) -> String {
    match value {
        Value::Bool(flag) => AsUpperCamelCase(flag.to_string()).to_string(),
        value => value.to_string(),
    }
}
