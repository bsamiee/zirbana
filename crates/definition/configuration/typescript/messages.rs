use core::{iter, ops::RangeInclusive};

use itertools::Itertools;
use zirbana::resource::message::Scalar;

use super::{documentation, literal_key, schema_literal, text};
use crate::messages::{Body, Declaration, Field, Others, Type, Types, Union};

// --- [VALUES] --------------------------------------------------------------------------

const JSON: &str = "object | string | number | bigint | boolean | null";

const SAFE_INTEGERS: RangeInclusive<i128> = 1 - (1 << f64::MANTISSA_DIGITS)..=(1 << f64::MANTISSA_DIGITS) - 1;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn declarations(types: &Types) -> String { types.declarations.iter().map(|(name, declaration)| declared(name, declaration)).join("\n") }

fn declared(name: &str, Declaration { description, body }: &Declaration) -> String {
    let declaration = match body {
        Body::Record { fields, others } => format!("interface {name} {{\n{}}}", fields.iter().map(member).chain(index_signature(fields, others)).join("")),
        Body::Words { words, is_open } => {
            let other = is_open.then(|| "(string & {})".to_owned());
            format!("type {name} = {};", words.iter().map(|word| text(&word.text)).chain(other).join(" | "))
        }
        Body::Union(Union { cases, .. }) => format!("type {name} = {};", cases.iter().map(|case| annotated(&case.annotation)).unique().join(" | ")),
        Body::Alias(target) => format!("type {name} = {};", annotated(target)),
    };
    format!("{}export {declaration}\n", documentation("", description.as_deref()))
}

fn member(Field { key, description, is_required, is_deprecated, annotation }: &Field) -> String {
    let documented = iter::chain(description.as_deref(), is_deprecated.then_some("@deprecated")).join(" ");
    let documented = documentation("    ", Some(documented.as_str()).filter(|text| !text.is_empty()));
    format!("{documented}    readonly {}{}: {};\n", literal_key(key), if *is_required { "" } else { "?" }, annotated(annotation))
}

fn index_signature(fields: &[Field], others: &Others) -> Option<String> {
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

pub(super) fn annotated(annotation: &Type) -> String {
    match annotation {
        Type::Any => JSON.to_owned(),
        Type::Scalar(scalar) => name(*scalar).to_owned(),
        Type::Constants(values) => values.iter().map(schema_literal).join(" | "),
        Type::Word { word, .. } => text(word),
        Type::List(item) => format!("ReadonlyArray<{}>", annotated(item)),
        Type::Map { names: Some(names), values } => format!("{{ readonly [key in {names}]?: {} }}", annotated(values)),
        Type::Map { names: None, values } => format!("{{ readonly [key: string]: {} }}", annotated(values)),
        Type::Tuple { items, .. } => format!("readonly [{}]", items.iter().map(annotated).join(", ")),
        Type::Nullable(value) => format!("{} | null", annotated(value)),
        Type::Named(name) => name.clone(),
    }
}

fn name(scalar: Scalar) -> &'static str {
    match scalar {
        Scalar::String => "string",
        Scalar::Integer(integer) if !integer.is_within(&SAFE_INTEGERS) => "number | bigint",
        Scalar::Number | Scalar::Integer(_) => "number",
        Scalar::Boolean => "boolean",
        Scalar::Null => "null",
    }
}
