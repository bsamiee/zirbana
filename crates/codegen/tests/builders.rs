//! The TypeScript builder generator over descriptions it refuses: each refusal names the builder and field at fault, or the path of a shape it cannot read.

use serde_json::json;
use zirbana_codegen::typescript::builders::source;
use zirbana_codegen::{CodegenError, Fault};

#[test]
fn positional_field_the_shape_lacks_is_refused_by_name() {
    let description = json!({
        "description": "One backend.",
        "properties": { "schema": { "description": "Release.", "type": "string", "x-zirbana": { "fill": "version" } } },
        "x-zirbana": { "builder": "backend", "module": "zirbana", "positional": ["backend"] },
    });
    let refused = source(&description).map(|_| ()).map_err(|error| match error {
        CodegenError::Field { builder, field, fault } => Ok((builder, field, fault)),
        other => Err(other.to_string()),
    });
    assert_eq!(refused, Err(Ok(("backend".to_owned(), "backend".to_owned(), Fault::Absent))), "the builder, and the positional field no property holds");
}

#[test]
fn field_neither_positional_nor_filled_is_refused_by_name() {
    let description = json!({
        "description": "One backend.",
        "properties": {
            "backend": { "description": "Name.", "type": "string" },
            "region": { "description": "Region.", "type": "string" },
            "schema": { "description": "Release.", "type": "string", "x-zirbana": { "fill": "version" } },
        },
        "x-zirbana": { "builder": "backend", "module": "zirbana", "positional": ["backend"] },
    });
    let refused = source(&description).map(|_| ()).map_err(|error| match error {
        CodegenError::Field { builder, field, fault } => Ok((builder, field, fault)),
        other => Err(other.to_string()),
    });
    assert_eq!(refused, Err(Ok(("backend".to_owned(), "region".to_owned(), Fault::Unfilled))), "the builder, and the field no argument and no kernel value fills");
}

#[test]
fn shape_no_generator_reads_is_refused_at_its_path() {
    let description = json!({
        "description": "One backend.",
        "properties": {
            "backend": { "description": "Name.", "type": "string" },
            "schema": { "description": "Release.", "type": "string", "x-zirbana": { "fill": "version", "default": "0.0.0" } },
        },
        "x-zirbana": { "builder": "backend", "module": "zirbana", "positional": ["backend"] },
    });
    let refused = source(&description).map(|_| ()).map_err(|error| match error {
        CodegenError::Shape { source } => Ok(source.path().to_string()),
        other => Err(other.to_string()),
    });
    assert_eq!(refused, Err(Ok("properties.schema.x-zirbana.default".to_owned())), "an extension key no generator reads yet");
}
