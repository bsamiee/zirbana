use core::{iter, ops::RangeInclusive};

use itertools::Itertools;
use serde_json::Value;
use zirbana::resource::message::Scalar;

use crate::names::{is_identifier, unreserved};
use crate::types::{Body, Declaration, Field, Others, Shape, Type, Types, Union};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SAFE_INTEGERS: RangeInclusive<i128> = 1 - (1 << f64::MANTISSA_DIGITS)..=(1 << f64::MANTISSA_DIGITS) - 1;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Spelling {
    pub json: &'static str,
}

impl Spelling {
    pub fn annotation(self, annotation: &Type) -> String { self.spelled(annotation, &str::to_owned) }

    pub fn declarations(self, types: &Types) -> String {
        let declared = types.declarations.iter().filter(|(name, _)| wrapper(types, name).is_none()).map(|(name, Declaration { description, body })| {
            let target = if body.is_generic() { format!("{name}<T>") } else { name.clone() };
            let content = self.body(types, body, &|name| self.declared(types, name));
            let declared = if body.fields().is_some() { format!("interface {target} {content}") } else { format!("type {target} = {content};") };
            format!("{}export {declared}\n", documentation("", description.as_deref()))
        });
        declared.collect_vec().join("\n")
    }

    fn declared(self, types: &Types, name: &str) -> String { wrapper(types, name).map_or_else(|| name.to_owned(), |body| self.body(types, body, &|name| self.declared(types, name))) }

    pub(crate) fn spelled(self, annotation: &Type, named: &impl Fn(&str) -> String) -> String {
        annotation.render(&|shape| match shape {
            Shape::Any => self.json.to_owned(),
            Shape::Scalar(Scalar::Integer(integer)) if !integer.is_within(&SAFE_INTEGERS) => "number | bigint".to_owned(),
            Shape::Scalar(Scalar::Number | Scalar::Integer(_)) => "number".to_owned(),
            Shape::Scalar(Scalar::Boolean) => "boolean".to_owned(),
            Shape::Scalar(Scalar::Null) => "null".to_owned(),
            Shape::Scalar(Scalar::String) | Shape::Formatted(_) => "string".to_owned(),
            Shape::Constants(values) => values.iter().map(literal).join(" | "),
            Shape::Word { word, .. } => text(&word.text),
            Shape::List { item, is_filled: false } => format!("ReadonlyArray<{item}>"),
            Shape::List { item, is_filled: true } => format!("readonly [{item}, ...ReadonlyArray<{item}>]"),
            Shape::OneOrMany(item) => format!("{item} | ReadonlyArray<{item}>"),
            Shape::Tuple { items, .. } => format!("readonly [{}]", items.join(", ")),
            Shape::Map { names: Some(names), values } => format!("{{ readonly [key in {}]?: {values} }}", named(&names)),
            Shape::Map { names: None, values } => format!("{{ readonly [key: string]: {values} }}"),
            Shape::Nullable(value) => format!("{value} | null"),
            Shape::Named(name) => named(&name),
            Shape::Applied { name, argument } => format!("{}<{argument}>", named(&name)),
            Shape::Parameter => "T".to_owned(),
        })
    }

    pub(crate) fn body(self, types: &Types, body: &Body, named: &impl Fn(&str) -> String) -> String {
        match body {
            Body::Alias(target) | Body::Recursive(target) => self.spelled(target, named),
            Body::Words { words, is_open } => words.iter().map(|word| text(&word.text)).chain(is_open.then(|| any_text("string"))).join(" | "),
            Body::Union(Union { cases, .. }) => {
                let members = cases.iter().map(|case| (self.spelled(&case.annotation, named), &case.annotation)).collect_vec();
                let is_word = |annotation: &Type| annotation.declared().and_then(|name| types.declarations.get(name)).is_some_and(|own| matches!(own.body, Body::Words { .. }));
                let has_words = members.iter().any(|(member, annotation)| member.starts_with('"') || is_word(annotation));
                let is_text = |annotation: &Type| matches!(types.resolved(annotation).0, Shape::Scalar(Scalar::String) | Shape::Formatted(_));
                members.into_iter().map(|(member, annotation)| if has_words && is_text(annotation) { any_text(&member) } else { member }).unique().join(" | ")
            }
            Body::Record { fields, others } => {
                let members = fields.iter().map(|Field { key, description, is_required, is_deprecated, annotation, .. }| {
                    let description = iter::chain(description.as_deref(), is_deprecated.then_some("@deprecated")).join(" ");
                    member(key, Some(description.as_str()), *is_required, &self.spelled(annotation, named))
                });
                object(&members.chain(self.index_signature(fields, others, named)).collect_vec())
            }
        }
    }

    fn index_signature(self, fields: &[Field], others: &Others, named: &impl Fn(&str) -> String) -> Option<String> {
        let value = match (others, fields) {
            (Others::Typed(value), _) => self.spelled(value, named),
            (Others::Refused, []) => "never".to_owned(),
            (Others::Allowed, []) => "unknown".to_owned(),
            (Others::Refused | Others::Allowed, _) => return None,
        };
        let absent = fields.iter().any(|field| !field.is_required).then(|| "undefined".to_owned());
        let types = iter::once(value).chain(fields.iter().map(|field| self.spelled(&field.annotation, named))).chain(absent);
        Some(format!("readonly [key: string]: {}", types.unique().join(" | ")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn wrapper<'types>(types: &'types Types, name: &str) -> Option<&'types Body> {
    let Declaration { description: None, body } = types.declarations.get(name)? else { return None };
    let is_part = types.union_of(name).is_some_and(|(union, _)| name.starts_with(union)) && !types.roots.iter().filter_map(Type::declared).any(|root| root == name);
    Some(body).filter(|body| is_part && !body.is_generic() && matches!(body.fields(), Some([Field { description: None, .. }])))
}

// --- [LAYOUT]

pub fn documentation(indentation: &str, text: Option<&str>) -> String {
    let lines = text.unwrap_or_default().lines().map(|line| line.replace("*/", r"*\/")).collect_vec();
    match lines.as_slice() {
        [] => String::new(),
        [line] => format!("{indentation}/** {line} */\n"),
        lines => format!("{indentation}/**\n{}{indentation} */\n", lines.iter().map(|line| format!("{}\n", format!("{indentation} * {line}").trim_end())).join("")),
    }
}

pub(crate) fn object(members: &[String]) -> String {
    const LONGEST_LINE: usize = 100;
    let line = members.join("; ");
    if line.len() <= LONGEST_LINE && !line.contains('\n') { format!("{{ {line} }}") } else { format!("{{\n{}\n}}", indented(&members.iter().map(|member| format!("{member};")).join("\n"))) }
}

pub(crate) fn member(key: &str, description: Option<&str>, is_required: bool, value: &str) -> String {
    format!("{}readonly {}{}: {value}", documentation("", description), literal_key(key), if is_required { "" } else { "?" })
}

pub(crate) fn indented(text: &str) -> String { text.lines().map(|line| if line.is_empty() { String::new() } else { format!("    {line}") }).join("\n") }

// --- [NAMES]

pub fn identifier(name: String) -> String {
    const RESERVED: &str = "arguments await break case catch class const continue debugger default delete do else enum eval export extends false finally for function if implements import in \
        instanceof interface let new null package private protected public return static super switch this throw true try typeof var void while with yield";
    unreserved(name, RESERVED, |name| format!("{name}_"))
}

// --- [LITERALS]

pub fn text(value: &str) -> String {
    let spelled = |letter: char| match letter {
        '"' | '\\' => format!("\\{letter}"),
        _ if letter.is_control() => format!("\\u{:04X}", u32::from(letter)),
        _ => letter.to_string(),
    };
    format!("\"{}\"", value.chars().map(spelled).join(""))
}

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

fn any_text(text: &str) -> String { format!("({text} & Record<never, never>)") }
