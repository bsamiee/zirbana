use std::collections::BTreeMap;

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::AsSnakeCase;
use zirbana_postgres::statements::Type;

use crate::queries::{Query, QueryError};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn parameter(data_type: &Type) -> &'static str {
    match (data_type.schema.as_str(), data_type.name.as_str()) {
        ("pg_catalog", "text" | "varchar" | "bpchar" | "name") => "str | None",
        ("pg_catalog", "bool") => "bool | None",
        ("pg_catalog", "int2" | "int4" | "int8") => "int | None",
        ("pg_catalog", "float4" | "float8") => "float | None",
        ("pg_catalog", "bytea") => "bytes | None",
        _ => "object",
    }
}

pub(crate) fn render(queries: &[Query<'_>]) -> Result<python::Tokens, QueryError> {
    let mut databases = BTreeMap::<String, BTreeMap<String, python::Tokens>>::new();
    for Query { resource, statement, description } in queries {
        let database = databases.entry(AsSnakeCase(resource).to_string()).or_default();
        let name = AsSnakeCase(&description.name).to_string();
        let arguments = description.parameters.iter().enumerate().map(|(index, kind)| (format!("p{}", index + 1), parameter(kind))).collect::<Vec<_>>();
        let function = quote! {
            @staticmethod
            def $(&name)($(for (key, kind) in &arguments join (, ) => $key: $(*kind))$(if !arguments.is_empty() { , / })) -> tuple[$(python::import("typing", "LiteralString")), tuple[$(if arguments.is_empty() { () } else { $(for (_, kind) in &arguments join (, ) => $(*kind)) })]]:
                return $(quoted(statement.as_str())), ($(for (key, _) in &arguments join (, ) => $key)$(if arguments.len() == 1 { , }))
        };
        if database.insert(name.clone(), function).is_some() {
            return Err(QueryError::Unsupported { resource: (*resource).to_owned(), query: description.name.clone(), reason: format!("another query already uses the Python name `{name}`") });
        }
    }
    let namespaces = databases.iter().map(|(database, functions)| {
        quote! {
            class $database:
                $(for function in functions.values() => $function$['\n'])
        }
    });
    let tokens: python::Tokens = quote! {
        class queries:
            $(for namespace in namespaces => $namespace$['\n'])
    };
    Ok(tokens)
}
