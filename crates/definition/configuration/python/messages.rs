use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::AsUpperCamelCase;
use itertools::{Either, Itertools};
use serde_json::Value;
use zirbana::names::python_identifier;
use zirbana::resource::message::Scalar;
use zirbana::values::SettingValue;

use super::{docstring, module};
use crate::messages::{Body, Declaration, Field, Others, Type, is_identifier};
use crate::variables::Variables;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(variables: &Variables<'_>) -> String {
    let declarations = variables.messages.declarations.iter().rev().map(|(name, declaration)| declared(name, declaration));
    module(variables, "Messages", &quote!($("\n")$(for declaration in declarations join ($("\n\n")) => $declaration$['\r'])))
}

fn declared(name: &str, Declaration { description, body }: &Declaration<'_>) -> python::Tokens {
    let documented = description.as_deref().map(documentation);
    let target: python::Tokens = match body {
        Body::Record { fields, others } => return record(name, documented, fields, others),
        Body::Words(words) => literal(&words.iter().map(|word| Value::from(word.text)).join(", ")),
        Body::Union { members, .. } => {
            let (constants, types): (Vec<_>, Vec<_>) = members.iter().partition_map(|member| match member {
                Type::Constant(value) => Either::Left(constant(value)),
                Type::Word { word, .. } => Either::Left(Value::from(*word).to_string()),
                Type::Scalar(_) | Type::List(_) | Type::Map(_) | Type::Nullable(_) | Type::Named(_) => Either::Right(annotated(member)),
            });
            let constants = (!constants.is_empty()).then(|| literal(&constants.join(", ")));
            quote!($(for member in constants.into_iter().chain(types) join ($[' ']|$[' ']) => $member))
        }
        Body::Alias(target) => annotated(target),
    };
    quote! {
        type $name = $target
        $documented
    }
}

fn record(name: &str, documented: Option<String>, fields: &[Field<'_>], others: &Others<'_>) -> python::Tokens {
    let typed_dict = &python::import("typing", "TypedDict");
    let keywords: python::Tokens = match others {
        Others::Allowed => quote!(),
        Others::Refused => quote!(, closed=True),
        Others::Typed(value) => quote!(, extra_items=$(evaluated(name, value))),
    };
    let presence = |field: &Field<'_>, annotation: python::Tokens| if field.is_required { annotation } else { quote!($(python::import("typing", "NotRequired"))[$annotation]) };
    if !fields.is_empty() && fields.iter().all(|field| is_plain(field.key)) {
        quote! {
            class $name($typed_dict$keywords):
                $(if documented.is_some() => $documented$['\n'])
                $(for field in fields =>
                    $(field.key): $(presence(field, annotated(&field.annotation)))
                    $(field.description.as_deref().map(documentation))
                    $['\r']
                )
        }
    } else {
        quote! {
            $name = $typed_dict($(quoted(name)), {
                $(for field in fields => $(Value::from(field.key).to_string()): $(presence(field, evaluated(name, &field.annotation))),$['\r'])
            }$keywords)
            $documented
        }
    }
}

fn is_plain(key: &str) -> bool {
    is_identifier(key) && key.starts_with(char::is_lowercase) && !matches!(key, "bool" | "dict" | "float" | "int" | "list" | "str") && !python_identifier(key).ends_with('_')
}

fn documentation(text: &str) -> String { docstring(&text.replace('\\', r"\\").replace('"', r#"\""#)) }

// --- [TYPES]

fn evaluated(owner: &str, annotation: &Type<'_>) -> python::Tokens {
    let quotes = annotation.declaration().filter(|name| *name <= owner).map(|_| "\"");
    quote!($quotes$(annotated(annotation))$quotes)
}

fn annotated(annotation: &Type<'_>) -> python::Tokens {
    match annotation {
        Type::Scalar(scalar) => quote!($(name(*scalar))),
        Type::Constant(value) => literal(&constant(value)),
        Type::Word { word, .. } => literal(&Value::from(*word).to_string()),
        Type::List(item) => quote!(list[$(annotated(item))]),
        Type::Map(value) => quote!(dict[str, $(annotated(value))]),
        Type::Nullable(value) => quote!($(annotated(value)) | None),
        Type::Named(name) => quote!($name),
    }
}

const fn name(scalar: Scalar) -> &'static str {
    match scalar {
        Scalar::String => "str",
        Scalar::Number => "float",
        Scalar::Integer => "int",
        Scalar::Boolean => "bool",
        Scalar::Null => "None",
    }
}

fn literal(values: &str) -> python::Tokens { quote!($(python::import("typing", "Literal"))[$values]) }

fn constant(value: &SettingValue) -> String {
    match value {
        SettingValue::Text(text) => Value::from(text.as_str()).to_string(),
        SettingValue::Integer(number) => number.to_string(),
        SettingValue::Boolean(flag) => AsUpperCamelCase(flag.to_string()).to_string(),
    }
}
