use heck::ToShoutySnakeCase;
use itertools::Itertools;
use serde_json::Value;
use zirbana::names::python_identifier;

use super::{Catalog, Declaration, Field, Presence, Shape, quoted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Syntax {
    TypeScript,
    Python,
}

impl Syntax {
    fn generic(self, name: &str, arguments: &str) -> String {
        match self {
            Self::TypeScript => format!("{name}<{arguments}>"),
            Self::Python => format!("{name}[{arguments}]"),
        }
    }

    fn named(self, catalog: &Catalog<'_>, name: &str) -> String { catalog.parameterized.get(name).map_or_else(|| name.to_owned(), |parameterized| self.generic(parameterized, "T")) }

    fn shape(self, catalog: &Catalog<'_>, shape: &Shape) -> String {
        let nested = |item: &Shape| self.shape(catalog, item);
        match (self, shape) {
            (_, Shape::Json) => "JsonValue".to_owned(),
            (Self::TypeScript, Shape::Null) => "null".to_owned(),
            (Self::Python, Shape::Null) => "None".to_owned(),
            (Self::TypeScript, Shape::Boolean) => "boolean".to_owned(),
            (Self::Python, Shape::Boolean) => "bool".to_owned(),
            (Self::TypeScript, Shape::Integer { wide: true, .. }) => "number | bigint".to_owned(),
            (Self::TypeScript, Shape::Integer { wide: false, .. } | Shape::Number) => "number".to_owned(),
            (Self::Python, Shape::Integer { .. }) => "int".to_owned(),
            (Self::Python, Shape::Number) => "float".to_owned(),
            (Self::TypeScript, Shape::String | Shape::Guid) => "string".to_owned(),
            (Self::Python, Shape::String | Shape::Guid) => "str".to_owned(),
            (_, Shape::Parameter) => "T".to_owned(),
            (_, Shape::Literal(value)) => self.literals([self.literal(value)]),
            (_, Shape::Reference(name)) => self.named(catalog, name),
            (_, Shape::Applied(name, item)) => self.generic(name, &nested(item)),
            (_, Shape::Nullable(item)) => format!("{} | {}", nested(item), nested(&Shape::Null)),
            (Self::TypeScript, Shape::Map(item)) => format!("Readonly<Record<string, {}>>", nested(item)),
            (Self::Python, Shape::Map(item)) => format!("dict[str, {}]", nested(item)),
            (Self::TypeScript, Shape::List(item)) => self.generic("ReadonlyArray", &nested(item)),
            (Self::Python, Shape::List(item)) => self.generic("list", &nested(item)),
            (Self::TypeScript, Shape::Tuple(items)) => format!("readonly [{}]", items.iter().map(nested).join(", ")),
            (Self::Python, Shape::Tuple(items)) => self.generic("list", &items.iter().map(nested).unique().join(" | ")),
        }
    }

    fn literal(self, value: &Value) -> String {
        match (self, value) {
            (Self::Python, Value::Bool(true)) => "True".to_owned(),
            (Self::Python, Value::Bool(false)) => "False".to_owned(),
            (Self::Python, Value::Null) => "None".to_owned(),
            _ => value.to_string(),
        }
    }

    fn literals(self, values: impl IntoIterator<Item = String>) -> String {
        let mut values = values.into_iter();
        match self {
            Self::TypeScript => values.join(" | "),
            Self::Python => {
                let values = values.collect_vec();
                let arguments = values.join(", ");
                match arguments.len() {
                    0..=240 => self.generic("Literal", &arguments),
                    _ => format!("Literal[\n    {},\n]", values.join(",\n    ")),
                }
            }
        }
    }

    fn union(self, catalog: &Catalog<'_>, options: &[Shape]) -> String {
        let without_null = options.iter().map(|option| match option {
            Shape::Nullable(inner) => inner.as_ref(),
            other => other,
        });
        let broad_text = without_null.clone().any(|option| text_width(catalog, option) == Some(true));
        let null = options.iter().any(|option| matches!(option, Shape::Nullable(_) | Shape::Null)).then_some(&Shape::Null);
        let (literals, shapes): (Vec<_>, Vec<_>) =
            without_null.filter(|option| !matches!(option, Shape::Null) && (!broad_text || text_width(catalog, option).is_none())).partition_map(|option| match (self, option) {
                (Self::Python, Shape::Literal(value)) => itertools::Either::Left(value),
                _ => itertools::Either::Right(option),
            });
        broad_text
            .then_some(&Shape::String)
            .into_iter()
            .chain(shapes)
            .map(|option| self.shape(catalog, option))
            .chain((!literals.is_empty()).then(|| self.literals(literals.into_iter().unique().map(|value| self.literal(value)))))
            .chain(null.map(|option| self.shape(catalog, option)))
            .unique()
            .join(" | ")
    }

    fn declare(self, catalog: &Catalog<'_>, name: &str, body: &Declaration) -> String {
        let target = self.named(catalog, name);
        let shape = |value: &Shape| self.shape(catalog, value);
        let alias = |defined: String| match self {
            Self::TypeScript => format!("export type {target} = {defined};"),
            Self::Python => format!("type {target} = {defined}"),
        };
        match body {
            Declaration::Record(fields) => match (self, fields.as_slice()) {
                (Self::TypeScript, []) => format!("export type {target} = Record<string, never>;"),
                (Self::TypeScript, members) => {
                    let properties = members
                        .iter()
                        .map(|field| {
                            let optional = match field.presence {
                                Presence::Required => "",
                                Presence::Optional | Presence::ExplicitNull => "?",
                            };
                            format!("    readonly {}{optional}: {};\n", quoted(&field.name), shape(&field.shape))
                        })
                        .join("");
                    format!("export interface {target} {{\n{properties}}}")
                }
                (Self::Python, _) => python_record(name, &target, fields, shape),
            },
            Declaration::Union(options) => alias(self.union(catalog, options)),
            Declaration::Words(words) => alias(self.literals(words.iter().map(|word| quoted(word)))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn typescript(catalog: &Catalog<'_>) -> String {
    let syntax = Syntax::TypeScript;
    let declarations = catalog.declarations.iter().map(|(name, body)| syntax.declare(catalog, name, body)).format("\n\n");
    let operations = catalog
        .operations
        .iter()
        .map(|(name, (input, output))| format!("    readonly {}: {{ readonly input: {}; readonly output: {} }};", quoted(name), syntax.shape(catalog, input), syntax.shape(catalog, output)))
        .format("\n");
    let prefix = catalog.progress_prefix.encode_utf16().map(|unit| format!(r"\u{unit:04X}")).join("");
    format!(
        "// --- [OPERATIONS] ----------------------------------------------------------------------\n\nexport const PROGRESS_PREFIX = \"{prefix}\";\
            \n\nexport type JsonValue = null | boolean | number | bigint | string | readonly JsonValue[] | {{ readonly [key: string]: JsonValue }};\
            \n\n{declarations}\n\nexport interface Operations {{\n{operations}\n}}\n"
    )
}

pub(super) fn python(catalog: &Catalog<'_>) -> String {
    let syntax = Syntax::Python;
    let declarations = catalog.declarations.iter().map(|(name, body)| syntax.declare(catalog, name, body)).format("\n\n\n");
    let operations = catalog
        .operations
        .iter()
        .map(|(name, (input, output))| format!("{}: Final[Operation[{}, {}]] = Operation({})", name.to_shouty_snake_case(), syntax.shape(catalog, input), syntax.shape(catalog, output), quoted(name)))
        .format("\n");
    let exports = catalog
        .declarations
        .keys()
        .cloned()
        .chain(catalog.operations.keys().map(|name| name.to_shouty_snake_case()))
        .chain(["JsonValue".to_owned(), "Operation".to_owned()])
        .sorted()
        .map(|name| format!("    {},", quoted(&name)))
        .format("\n");
    let prefix = quoted(catalog.progress_prefix);
    format!(
        "\"\"\"Inputs, results and progress of engine operations.\"\"\"\n\nfrom dataclasses import dataclass\
            \nfrom typing import Final, Generic, Literal, NotRequired, TypedDict, TypeVar\
            \n\ntype JsonValue = bool | int | float | str | list[JsonValue] | dict[str, JsonValue] | None\
            \n\n_Input = TypeVar(\"_Input\")\n_Output_co = TypeVar(\"_Output_co\", covariant=True)\
            \n\n\n@dataclass(frozen=True, slots=True)\nclass Operation(Generic[_Input, _Output_co]):\n    name: str\n\
            \n\n{declarations}\
            \n\n\n_PROGRESS_PREFIX = {prefix}\n{operations}\n\n__all__ = [\n{exports}\n]\n"
    )
}

fn text_width(catalog: &Catalog<'_>, shape: &Shape) -> Option<bool> {
    match shape {
        Shape::String | Shape::Guid => Some(true),
        Shape::Literal(Value::String(_)) => Some(false),
        Shape::Reference(name) => match &catalog.declarations[name] {
            Declaration::Words(_) => Some(false),
            Declaration::Union(options) => options.iter().map(|option| text_width(catalog, option)).try_fold(false, |wide, option| option.map(|option| wide || option)),
            Declaration::Record(_) => None,
        },
        _ => None,
    }
}

fn python_record(name: &str, target: &str, fields: &[Field], shape: impl Fn(&Shape) -> String) -> String {
    let annotation = |field: &Field| match field.presence {
        Presence::Required => shape(&field.shape),
        Presence::Optional | Presence::ExplicitNull => format!("NotRequired[{}]", shape(&field.shape)),
    };
    let (members, keywords): (Vec<&Field>, Vec<&Field>) = fields.iter().partition(|field| python_field(&field.name));
    let dictionary = |class: &str, entries: &[&Field]| {
        let properties = entries.iter().map(|field| format!("    {}: {},", quoted(&field.name), quoted(&annotation(field)))).format("\n");
        format!("{class} = TypedDict({}, {{\n{properties}\n}})", quoted(class))
    };
    let properties = members.iter().map(|field| format!("    {}: {}", field.name, annotation(field))).format("\n");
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

fn python_field(name: &str) -> bool {
    name.starts_with(|head: char| head == '_' || head.is_alphabetic())
        && name.chars().all(|character| character == '_' || character.is_alphanumeric())
        && !matches!(name, "False" | "None" | "True")
        && python_identifier(name) != format!("{name}_")
        && !name.starts_with("__")
}
