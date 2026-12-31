use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::ToShoutySnakeCase;
use itertools::Itertools;

use crate::operations::Module;
use crate::python::{Spelling, blocks, listed};
use crate::source::format_source;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn file(Module { header, constant: [constant, value], types, operations }: &Module<'_>) -> String {
    let spelling = Spelling { json: "JsonValue", is_deferred: true, .. };
    let (variable, constant_type) = (&python::import("typing", "TypeVar"), &python::import("typing", "Final"));
    let constants = operations.iter().map(|(name, input, output)| {
        let (input, output) = (spelling.annotation(input), spelling.annotation(output));
        quote!($(name.to_shouty_snake_case()): $constant_type[Operation[$input, $output]] = Operation($(quoted(*name))))
    });
    let requests = operations.first().map(|_| quote!($(for constant in constants => $constant$['\r'])));
    let runtime = operations.first().map(|_| {
        [
            quote! {
                _Input = $variable($(quoted("_Input")))
                _Output_co = $variable($(quoted("_Output_co")), covariant=True)
            },
            quote! {
                @$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True)
                class Operation($(python::import("typing", "Generic"))[_Input, _Output_co]):
                    name: str
            },
        ]
    });
    let exports = operations.iter().map(|(name, ..)| name.to_shouty_snake_case()).chain(operations.first().map(|_| "Operation".to_owned()));
    let exports = operations.first().map_or_default(|_| types.declarations.keys().cloned().chain(["JsonValue".to_owned()]).chain(exports).sorted().map(|name| quote!($(quoted(name)))).collect_vec());
    let opening: [python::Tokens; 2] = [quote!($(*constant) = $(quoted(*value))), quote!(type JsonValue = bool | int | float | str | list[JsonValue] | dict[str, JsonValue] | None)];
    let blocks = blocks(opening.into_iter().chain(runtime.into_iter().flatten()).chain(spelling.declarations(types)).chain(requests).chain([listed(&quote!(__all__ = $("[")), &exports, "]")]));
    format!("\"\"\"{header}\"\"\"\n\n{}", format_source(&blocks))
}
