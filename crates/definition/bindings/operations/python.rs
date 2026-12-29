use heck::ToShoutySnakeCase;
use itertools::{Either, Itertools};
use serde_json::Value;
use zirbana::names::python_identifier;

use super::{Catalog, Declaration, Field, Presence, Shape, quoted};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RESERVED: &[&str] = &["Final", "Generic", "JsonValue", "Literal", "NotRequired", "Operation", "TypedDict", "TypeVar"];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(catalog: &Catalog<'_>) -> String {
    let declarations = catalog.declarations.iter().map(|(name, body)| declaration(catalog, name, body)).format("\n\n\n");
    let operations = catalog
        .operations
        .iter()
        .map(|(name, (input, output))| format!("{}: Final[Operation[{}, {}]] = Operation({})", name.to_shouty_snake_case(), annotation(catalog, input), annotation(catalog, output), quoted(name)));
    let operations = operations.format("\n");
    let constants = catalog.operations.keys().map(|name| name.to_shouty_snake_case());
    let exports = catalog.declarations.keys().cloned().chain(constants).chain(["JsonValue".to_owned(), "Operation".to_owned()]).sorted();
    let exports = exports.map(|name| format!("    {},", quoted(&name))).format("\n");
    let prefix = quoted(catalog.progress_prefix);
    format!(
        "\"\"\"Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.\"\"\"\n\nfrom dataclasses import dataclass\
            \nfrom typing import Final, Generic, Literal, NotRequired, TypedDict, TypeVar\
            \n\ntype JsonValue = bool | int | float | str | list[JsonValue] | dict[str, JsonValue] | None\
            \n\n_Input = TypeVar(\"_Input\")\n_Output_co = TypeVar(\"_Output_co\", covariant=True)\
            \n\n\n@dataclass(frozen=True, slots=True)\nclass Operation(Generic[_Input, _Output_co]):\n    name: str\n\
            \n\n{declarations}\
            \n\n\n_PROGRESS_PREFIX = {prefix}\n{operations}\n\n__all__ = [\n{exports}\n]\n"
    )
}

fn annotation(catalog: &Catalog<'_>, shape: &Shape) -> String {
    let nested = |item: &Shape| annotation(catalog, item);
    match shape {
        Shape::Json => "JsonValue".to_owned(),
        Shape::Null => "None".to_owned(),
        Shape::Boolean => "bool".to_owned(),
        Shape::Integer { .. } => "int".to_owned(),
        Shape::Number => "float".to_owned(),
        Shape::String | Shape::Guid => "str".to_owned(),
        Shape::Literal(value) => literals([literal(value)]),
        Shape::Parameter => "T".to_owned(),
        Shape::Reference(name) => catalog.named(name, "[T]"),
        Shape::Applied(name, item) => format!("{name}[{}]", nested(item)),
        Shape::Nullable(item) => format!("{} | None", nested(item)),
        Shape::List(item) => format!("list[{}]", nested(item)),
        Shape::Tuple(items) => format!("list[{}]", items.iter().map(nested).unique().format(" | ")),
        Shape::Map(item) => format!("dict[str, {}]", nested(item)),
    }
}

fn literal(value: &Value) -> String {
    match value {
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Null => "None".to_owned(),
        Value::Number(_) | Value::String(_) | Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

fn literals(values: impl IntoIterator<Item = String>) -> String {
    let values = values.into_iter().collect_vec();
    let line = values.join(", ");
    if line.len() > 240 { format!("Literal[\n    {},\n]", values.join(",\n    ")) } else { format!("Literal[{line}]") }
}

fn declaration(catalog: &Catalog<'_>, name: &str, body: &Declaration) -> String {
    let target = catalog.named(name, "[T]");
    match body {
        Declaration::Record(fields) => record(catalog, name, &target, fields),
        Declaration::Union(options) => {
            let (values, null) = catalog.alternatives(options);
            let (constants, shapes): (Vec<_>, Vec<_>) =
                values.into_iter().partition_map(|value| if let Shape::Literal(constant) = value { Either::Left(literal(constant)) } else { Either::Right(value) });
            let constants = (!constants.is_empty()).then(|| literals(constants.into_iter().unique()));
            let members = shapes.into_iter().map(|value| annotation(catalog, value)).chain(constants).chain(null.map(|value| annotation(catalog, value)));
            format!("type {target} = {}", members.unique().format(" | "))
        }
        Declaration::Words(words) => format!("type {target} = {}", literals(words.iter().map(|word| quoted(word)))),
    }
}

fn record(catalog: &Catalog<'_>, name: &str, target: &str, fields: &[Field]) -> String {
    let annotated = |field: &Field| match field.presence {
        Presence::Required => annotation(catalog, &field.shape),
        Presence::Optional | Presence::ExplicitNull => format!("NotRequired[{}]", annotation(catalog, &field.shape)),
    };
    let (members, keywords): (Vec<&Field>, Vec<&Field>) = fields.iter().partition(|field| is_member(&field.name));
    let dictionary = |class: &str, entries: &[&Field]| {
        let properties = entries.iter().map(|field| format!("    {}: {},", quoted(&field.name), quoted(&annotated(field)))).format("\n");
        format!("{class} = TypedDict({}, {{\n{properties}\n}})", quoted(class))
    };
    let properties = members.iter().map(|field| format!("    {}: {}", field.name, annotated(field))).join("\n");
    match (fields, keywords.as_slice()) {
        ([], _) => format!("class {target}(TypedDict):\n    pass"),
        (_, []) => format!("class {target}(TypedDict):\n{properties}"),
        _ if name == target => dictionary(name, &fields.iter().collect_vec()),
        _ => {
            let base = format!("_{name}");
            format!("{}\n\n\nclass {target}({base}):\n{properties}", dictionary(&base, &keywords))
        }
    }
}

fn is_member(name: &str) -> bool {
    name.starts_with(|head: char| head == '_' || head.is_alphabetic())
        && name.chars().all(|character| character == '_' || character.is_alphanumeric())
        && !matches!(name, "False" | "None" | "True")
        && python_identifier(name) != format!("{name}_")
        && !name.starts_with("__")
}
