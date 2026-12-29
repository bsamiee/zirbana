use itertools::Itertools;

use super::{Catalog, Declaration, Presence, Shape, quoted};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RESERVED: &[&str] = &["JsonValue", "Operations", "Readonly", "ReadonlyArray", "Record"];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(catalog: &Catalog<'_>) -> String {
    let declarations = catalog.declarations.iter().map(|(name, body)| declaration(catalog, name, body)).format("\n\n");
    let operations = catalog
        .operations
        .iter()
        .map(|(name, (input, output))| format!("    readonly {}: {{ readonly input: {}; readonly output: {} }};", quoted(name), annotation(catalog, input), annotation(catalog, output)));
    let operations = operations.format("\n");
    let prefix = catalog.progress_prefix.encode_utf16().map(|unit| format!(r"\u{unit:04X}")).join("");
    format!(
        "// Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.\
            \n\n// --- [OPERATIONS] ----------------------------------------------------------------------\n\nexport const PROGRESS_PREFIX = \"{prefix}\";\
            \n\nexport type JsonValue = null | boolean | number | bigint | string | readonly JsonValue[] | {{ readonly [key: string]: JsonValue }};\
            \n\n{declarations}\n\nexport interface Operations {{\n{operations}\n}}\n"
    )
}

fn annotation(catalog: &Catalog<'_>, shape: &Shape) -> String {
    let nested = |item: &Shape| annotation(catalog, item);
    match shape {
        Shape::Json => "JsonValue".to_owned(),
        Shape::Null => "null".to_owned(),
        Shape::Boolean => "boolean".to_owned(),
        Shape::Integer { wide: true, .. } => "number | bigint".to_owned(),
        Shape::Integer { wide: false, .. } | Shape::Number => "number".to_owned(),
        Shape::String | Shape::Guid => "string".to_owned(),
        Shape::Literal(value) => value.to_string(),
        Shape::Parameter => "T".to_owned(),
        Shape::Reference(name) => catalog.named(name, "<T>"),
        Shape::Applied(name, item) => format!("{name}<{}>", nested(item)),
        Shape::Nullable(item) => format!("{} | null", nested(item)),
        Shape::List(item) => format!("ReadonlyArray<{}>", nested(item)),
        Shape::Tuple(items) => format!("readonly [{}]", items.iter().map(nested).format(", ")),
        Shape::Map(item) => format!("Readonly<Record<string, {}>>", nested(item)),
    }
}

fn declaration(catalog: &Catalog<'_>, name: &str, body: &Declaration) -> String {
    let target = catalog.named(name, "<T>");
    match body {
        Declaration::Record(fields) if fields.is_empty() => format!("export type {target} = Record<string, never>;"),
        Declaration::Record(fields) => {
            let properties = fields.iter().format_with("", |field, write| {
                let optional = match field.presence {
                    Presence::Required => "",
                    Presence::Optional | Presence::ExplicitNull => "?",
                };
                write(&format_args!("    readonly {}{optional}: {};\n", quoted(&field.name), annotation(catalog, &field.shape)))
            });
            format!("export interface {target} {{\n{properties}}}")
        }
        Declaration::Union(options) => {
            let (values, null) = catalog.alternatives(options);
            format!("export type {target} = {};", values.into_iter().chain(null).map(|value| annotation(catalog, value)).unique().format(" | "))
        }
        Declaration::Words(words) => format!("export type {target} = {};", words.iter().map(|word| quoted(word)).format(" | ")),
    }
}
