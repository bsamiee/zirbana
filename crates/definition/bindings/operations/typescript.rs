use std::collections::BTreeMap;

use itertools::Itertools;

use crate::types::{Type, Types};
use crate::typescript::{Spelling, literal_key, text};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RESERVED: &[&str] = &["JsonValue", "Operations", "ReadonlyArray", "Record"];

const JSON: &str = "export type JsonValue = null | boolean | number | bigint | string | readonly JsonValue[] | { readonly [key: string]: JsonValue };";

const SPELLING: Spelling = Spelling { json: "JsonValue" };

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn operations(types: &Types, operations: &BTreeMap<&str, (Type, Type)>, progress_prefix: &str) -> String {
    let rows = operations
        .iter()
        .map(|(name, (input, output))| format!("    readonly {}: {{ readonly input: {}; readonly output: {} }};\n", literal_key(name), SPELLING.annotation(input), SPELLING.annotation(output)));
    let prefix = progress_prefix.encode_utf16().map(|unit| format!(r"\u{unit:04X}")).join("");
    format!(
        "// Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.\
            \n\n// --- [OPERATIONS] ----------------------------------------------------------------------\n\nexport const PROGRESS_PREFIX = \"{prefix}\";\
            \n\n{JSON}\n\n{}\nexport interface Operations {{\n{}}}\n",
        SPELLING.declarations(types),
        rows.format("")
    )
}

pub(super) fn protocol(types: &Types, header: &str, identity: &str) -> String {
    let divider = "// --- [PROTOCOL] ------------------------------------------------------------------------";
    format!("// {header}\n\n{divider}\n\nexport const protocol = {};\n\n{JSON}\n\n{}", text(identity), SPELLING.declarations(types))
}
