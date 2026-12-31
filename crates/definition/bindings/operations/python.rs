use core::iter;
use std::collections::BTreeMap;

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::ToShoutySnakeCase;
use itertools::Itertools;

use crate::python::{Spelling, blocks};
use crate::source::format_source;
use crate::types::{Type, Types};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RESERVED: &[&str] = &["Final", "Generic", "JsonValue", "Literal", "NotRequired", "Operation", "TypedDict", "TypeVar"];

const JSON: &str = "type JsonValue = bool | int | float | str | list[JsonValue] | dict[str, JsonValue] | None";

const SPELLING: Spelling = Spelling { json: "JsonValue", is_deferred: true };

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn operations(types: &Types, operations: &BTreeMap<&str, (Type, Type)>, progress_prefix: &str) -> String {
    let (variable, constant) = (&python::import("typing", "TypeVar"), &python::import("typing", "Final"));
    let runtime: [python::Tokens; 3] = [
        quote!($JSON),
        quote! {
            _Input = $variable($(quoted("_Input")))
            _Output_co = $variable($(quoted("_Output_co")), covariant=True)
        },
        quote! {
            @$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True)
            class Operation($(python::import("typing", "Generic"))[_Input, _Output_co]):
                name: str
        },
    ];
    let constants = operations.iter().map(|(name, (input, output))| (name.to_shouty_snake_case(), SPELLING.annotation(input), SPELLING.annotation(output), *name)).collect_vec();
    let exports = types.declarations.keys().cloned().chain(constants.iter().map(|(constant, ..)| constant.clone())).chain(["JsonValue", "Operation"].map(str::to_owned));
    let exports = exports.sorted().collect_vec();
    let requests: [python::Tokens; 2] = [
        quote! {
            _PROGRESS_PREFIX = $(quoted(progress_prefix))
            $(for (name, input, output, operation) in constants => $name: $constant[Operation[$input, $output]] = Operation($(quoted(operation)))$['\r'])
        },
        quote! {
            __all__ = [
                $(for name in exports => $(quoted(name)),$['\r'])
            ]
        },
    ];
    let header = "\"\"\"Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.\"\"\"";
    format!("{header}\n\n{}", format_source(&blocks(runtime.into_iter().chain(SPELLING.declarations(types)).chain(requests))))
}

pub(super) fn protocol(types: &Types, header: &str, identity: &str) -> String {
    let opening: [python::Tokens; 2] = [quote!(PROTOCOL = $(quoted(identity))), quote!($JSON)];
    let body = blocks(opening.into_iter().chain(SPELLING.declarations(types)).chain(iter::once(quote!(__all__ = ()))));
    format!("\"\"\"{header}\"\"\"\n\n{}", format_source(&body))
}
