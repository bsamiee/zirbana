use core::iter;

use itertools::Itertools;
use serde_json::Value;
use zirbana::resource::message::Scalar;

use super::{literal, literal_key};
use crate::messages::{Body, Declaration, Field, Others, Type};
use crate::variables::Variables;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(variables: &Variables<'_>) -> String {
    let declarations = variables.messages.declarations.iter().map(|(name, declaration)| declared(name, declaration)).join("\n");
    format!("// {}\n/* eslint-disable */\n\n{declarations}", variables.heading("Messages"))
}

fn declared(name: &str, Declaration { description, body }: &Declaration<'_>) -> String {
    let declaration = match body {
        Body::Record { fields, others } => format!("interface {name} {{\n{}}}", fields.iter().map(member).chain(index_signature(fields, others)).join("")),
        Body::Words(words) => format!("type {name} = {};", words.iter().map(|word| Value::from(word.text)).join(" | ")),
        Body::Union { members, .. } => format!("type {name} = {};", members.iter().map(annotated).join(" | ")),
        Body::Alias(target) => format!("type {name} = {};", annotated(target)),
    };
    format!("{}export {declaration}\n", documentation("", description.as_deref()))
}

fn member(Field { key, description, is_required, annotation }: &Field<'_>) -> String {
    format!("{}    readonly {}{}: {};\n", documentation("    ", description.as_deref()), literal_key(key), if *is_required { "" } else { "?" }, annotated(annotation))
}

fn index_signature(fields: &[Field<'_>], others: &Others<'_>) -> Option<String> {
    let value = match (others, fields) {
        (Others::Typed(value), _) => annotated(value),
        (Others::Refused, []) => "never".to_owned(),
        (Others::Allowed, []) => "unknown".to_owned(),
        (Others::Refused | Others::Allowed, _) => return None,
    };
    let absent = fields.iter().any(|field| !field.is_required).then(|| "undefined".to_owned());
    let types = iter::once(value).chain(fields.iter().map(|field| annotated(&field.annotation))).chain(absent);
    Some(format!("    readonly [key: string]: {};\n", types.unique().join(" | ")))
}

fn annotated(annotation: &Type<'_>) -> String {
    match annotation {
        Type::Scalar(scalar) => name(*scalar).to_owned(),
        Type::Constant(value) => literal(value),
        Type::Word { word, .. } => Value::from(*word).to_string(),
        Type::List(item) => format!("ReadonlyArray<{}>", annotated(item)),
        Type::Map(value) => format!("{{ readonly [key: string]: {} }}", annotated(value)),
        Type::Nullable(value) => format!("{} | null", annotated(value)),
        Type::Named(name) => name.clone(),
    }
}

const fn name(scalar: Scalar) -> &'static str {
    match scalar {
        Scalar::String => "string",
        Scalar::Number => "number",
        Scalar::Integer => "number | bigint",
        Scalar::Boolean => "boolean",
        Scalar::Null => "null",
    }
}

fn documentation(indentation: &str, text: Option<&str>) -> String { text.map_or_default(|text| format!("{indentation}/** {} */\n", text.replace("*/", r"*\/"))) }
