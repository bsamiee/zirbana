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
    let (runtime, requests, exports): (Vec<_>, Vec<_>, Vec<_>) = operations.first().map_or_default(|_| {
        let (variable, constant_type) = (&python::import("typing", "TypeVar"), &python::import("typing", "Final"));
        let runtime = vec![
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
        let requests = operations.iter().map(|(name, input, output)| {
            let (input, output) = (spelling.annotation(input), spelling.annotation(output));
            quote!($(name.to_shouty_snake_case()): $constant_type[Operation[$input, $output]] = Operation($(quoted(*name))))
        });
        let names = operations.iter().map(|(name, ..)| name.to_shouty_snake_case()).chain(types.declarations.keys().cloned()).chain(["JsonValue", "Operation"].map(str::to_owned));
        (runtime, vec![quote!($(for request in requests => $request$['\r']))], names.sorted().map(|name| quote!($(quoted(name)))).collect())
    });
    let opening: [python::Tokens; 2] = [quote!($(*constant) = $(quoted(*value))), quote!(type JsonValue = bool | int | float | str | list[JsonValue] | dict[str, JsonValue] | None)];
    let blocks = blocks(opening.into_iter().chain(runtime).chain(spelling.declarations(types)).chain(requests).chain([listed(&quote!(__all__ = $("[")), &exports, "]")]));
    format!("\"\"\"{header}\"\"\"\n\n{}", format_source(&blocks))
}
