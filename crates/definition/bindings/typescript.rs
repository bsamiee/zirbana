use core::{convert, iter, ops::RangeInclusive};

use itertools::Itertools;
use serde_json::Value;
use zirbana::resource::message::Scalar;

use crate::names::is_identifier;
use crate::types::{Body, Declaration, Field, Others, Shape, Type, Types, Union};

// --- [VALUES] --------------------------------------------------------------------------

const ANY_TEXT: &str = "(string & Record<never, never>)";

const SAFE_INTEGERS: RangeInclusive<i128> = 1 - (1 << f64::MANTISSA_DIGITS)..=(1 << f64::MANTISSA_DIGITS) - 1;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Spelling {
    pub json: &'static str,
}

impl Spelling {
    pub fn annotation(self, annotation: &Type) -> String { annotation.render(&|shape| self.spell(shape, convert::identity)) }

    pub fn declarations(self, types: &Types) -> String { types.declarations.iter().map(|(name, declaration)| self.declared(types, name, declaration)).join("\n") }

    pub(crate) fn spell(self, shape: Shape<String>, named: impl Fn(String) -> String) -> String {
        match shape {
            Shape::Any => self.json.to_owned(),
            Shape::Scalar(Scalar::Integer(integer)) if !integer.is_within(&SAFE_INTEGERS) => "number | bigint".to_owned(),
            Shape::Scalar(Scalar::Number | Scalar::Integer(_)) => "number".to_owned(),
            Shape::Scalar(Scalar::Boolean) => "boolean".to_owned(),
            Shape::Scalar(Scalar::Null) => "null".to_owned(),
            Shape::Scalar(Scalar::String) | Shape::Formatted(_) => "string".to_owned(),
            Shape::Constants(values) => values.iter().map(literal).join(" | "),
            Shape::Word { word, .. } => text(&word),
            Shape::List { item, is_filled: false } => format!("ReadonlyArray<{item}>"),
            Shape::List { item, is_filled: true } => format!("readonly [{item}, ...ReadonlyArray<{item}>]"),
            Shape::Tuple { items, .. } => format!("readonly [{}]", items.join(", ")),
            Shape::Map { names: Some(names), values } => format!("{{ readonly [key in {}]?: {values} }}", named(names)),
            Shape::Map { names: None, values } => format!("{{ readonly [key: string]: {values} }}"),
            Shape::Nullable(value) => format!("{value} | null"),
            Shape::Named(name) => named(name),
            Shape::Applied { name, argument } => format!("{}<{argument}>", named(name)),
            Shape::Parameter => "T".to_owned(),
        }
    }

    // --- [DECLARATIONS]

    fn declared(self, types: &Types, name: &str, Declaration { description, is_generic, body }: &Declaration) -> String {
        let target = if *is_generic { format!("{name}<T>") } else { name.to_owned() };
        let declaration = match body {
            Body::Record { fields, others } => format!("interface {target} {{\n{}}}", fields.iter().map(|field| self.member(field)).chain(self.index_signature(fields, others)).join("")),
            Body::Words { words, is_open } => {
                let other = is_open.then(|| ANY_TEXT.to_owned());
                format!("type {target} = {};", words.iter().map(|word| text(&word.text)).chain(other).join(" | "))
            }
            Body::Union(Union { cases, .. }) => {
                let has_words = cases.iter().filter_map(|case| types.declarations.get(case.annotation.declared()?)).any(|own| matches!(own.body, Body::Words { .. }));
                let members = cases.iter().map(|case| match &case.annotation.0 {
                    Shape::Scalar(Scalar::String) | Shape::Formatted(_) if has_words => ANY_TEXT.to_owned(),
                    _ => self.annotation(&case.annotation),
                });
                format!("type {target} = {};", members.unique().join(" | "))
            }
            Body::Alias(aliased) => format!("type {target} = {};", self.annotation(aliased)),
        };
        format!("{}export {declaration}\n", documentation("", description.as_deref()))
    }

    fn member(self, Field { key, description, is_required, is_deprecated, annotation, .. }: &Field) -> String {
        let documented = iter::chain(description.as_deref(), is_deprecated.then_some("@deprecated")).join(" ");
        let documented = documentation("    ", Some(documented.as_str()).filter(|text| !text.is_empty()));
        format!("{documented}    readonly {}{}: {};\n", literal_key(key), if *is_required { "" } else { "?" }, self.annotation(annotation))
    }

    fn index_signature(self, fields: &[Field], others: &Others) -> Option<String> {
        let value = match (others, fields) {
            (Others::Typed(value), _) => self.annotation(value),
            (Others::Refused, []) => "never".to_owned(),
            (Others::Allowed, []) => "unknown".to_owned(),
            (Others::Refused | Others::Allowed, _) => return None,
        };
        let absent = fields.iter().any(|field| !field.is_required).then(|| "undefined".to_owned());
        let types = iter::once(value).chain(fields.iter().map(|field| self.annotation(&field.annotation))).chain(absent);
        Some(format!("    readonly [key: string]: {};\n", types.unique().join(" | ")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn documentation(indentation: &str, text: Option<&str>) -> String { text.map_or_default(|text| format!("{indentation}/** {} */\n", text.replace("*/", r"*\/"))) }

pub fn text(value: &str) -> String { Value::from(value).to_string() }

pub fn literal_key(key: &str) -> String {
    match key {
        "__proto__" => format!("[{}]", text(key)),
        _ if is_identifier(key) => key.to_owned(),
        _ => text(key),
    }
}

pub fn literal(value: &Value) -> String {
    match value {
        Value::Object(fields) => format!("{{ {} }}", fields.iter().map(|(key, value)| format!("{}: {}", literal_key(key), literal(value))).join(", ")),
        Value::Array(items) => format!("[{}]", items.iter().map(literal).join(", ")),
        Value::Number(number) if number.as_i64().map_or_else(|| number.is_u64(), |integer| integer.unsigned_abs() >= 1 << f64::MANTISSA_DIGITS) => format!("{number}n"),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => value.to_string(),
    }
}
