use std::collections::BTreeMap;

use heck::ToShoutySnakeCase;
use itertools::Itertools;

use super::declarations;
use crate::declarations::{Catalog, Type, Usage, quoted};
use crate::python::Spelling;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RESERVED: &[&str] = &["Final", "Generic", "JsonValue", "Literal", "NotRequired", "Operation", "TypedDict", "TypeVar"];

const JSON: &str = "type JsonValue = bool | int | float | str | list[JsonValue] | dict[str, JsonValue] | None\n\n";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn operations(catalog: &Catalog<'_>, operations: &BTreeMap<&str, (Type, Type)>, progress_prefix: &str) -> String {
    let [request, report] = [Usage::Request, Usage::Report].map(|usage| Spelling { catalog, package: "", module: None, usage });
    let rows = operations
        .iter()
        .map(|(name, (input, output))| format!("{}: Final[Operation[{}, {}]] = Operation({})", name.to_shouty_snake_case(), request.annotation(input), report.annotation(output), quoted(name)));
    let constants = operations.keys().map(|name| name.to_shouty_snake_case());
    let exports = catalog.declarations.keys().cloned().chain(constants).chain(["JsonValue".to_owned(), "Operation".to_owned()]).sorted();
    let exports = exports.map(|name| format!("    {},", quoted(&name))).join("\n");
    format!(
        "\"\"\"Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.\"\"\"\n\nfrom dataclasses import dataclass\
            \nfrom typing import Final, Generic, Literal, NotRequired, TypedDict, TypeVar\
            \n\n{JSON}_Input = TypeVar(\"_Input\")\n_Output_co = TypeVar(\"_Output_co\", covariant=True)\
            \n\n\n@dataclass(frozen=True, slots=True)\nclass Operation(Generic[_Input, _Output_co]):\n    name: str\n\
            \n\n{}\n\n_PROGRESS_PREFIX = {}\n{}\n\n__all__ = [\n{exports}\n]\n",
        rendered(catalog),
        quoted(progress_prefix),
        rows.format("\n")
    )
}

pub(super) fn protocol(catalog: &Catalog<'_>, header: &str, identity: &str) -> String {
    let messages = rendered(catalog);
    let json = if messages.contains("JsonValue") { JSON } else { "" };
    let imports = ["Literal", "NotRequired", "TypedDict"].into_iter().filter(|name| messages.contains(name)).join(", ");
    format!("\"\"\"{header}\"\"\"\n\nfrom typing import {imports}\n\nPROTOCOL = {}\n\n{json}\n{messages}\n\n__all__ = ()\n", quoted(identity))
}

fn rendered(catalog: &Catalog<'_>) -> String {
    declarations(catalog, |name, own, usage| {
        let spelling = Spelling { catalog, package: "", module: None, usage };
        spelling.declaration(name, own.description.unwrap_or_default(), &own.body, &str::to_owned)
    })
}
