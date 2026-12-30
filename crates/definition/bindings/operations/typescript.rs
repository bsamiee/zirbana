use std::collections::BTreeMap;

use itertools::Itertools;

use super::declarations;
use crate::declarations::{Body, Catalog, Declaration, Type, Usage, quoted};
use crate::typescript::{Spelling, block, comment, property};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RESERVED: &[&str] = &["JsonValue", "LiteralUnion", "Operations", "ReadonlyArray", "Record"];

const JSON: &str = "export type JsonValue = null | boolean | number | bigint | string | readonly JsonValue[] | { readonly [key: string]: JsonValue };\n\n";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn operations(catalog: &Catalog<'_>, operations: &BTreeMap<&str, (Type, Type)>, progress_prefix: &str) -> String {
    let [request, report] = [Usage::Request, Usage::Report].map(|usage| Spelling { catalog, module: None, usage });
    let rows =
        operations.iter().map(|(name, (input, output))| format!("readonly {}: {{ readonly input: {}; readonly output: {} }}", property(name), request.annotation(input), report.annotation(output)));
    let prefix = progress_prefix.encode_utf16().map(|unit| format!(r"\u{unit:04X}")).join("");
    format!(
        "// Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.\
            \n\n// --- [OPERATIONS] ----------------------------------------------------------------------\n\nexport const PROGRESS_PREFIX = \"{prefix}\";\
            \n\n{JSON}/** Word of a report. An engine newer than this SDK can send one that `Word` leaves out. */\
            \nexport type LiteralUnion<Word extends string> = Word | (string & Record<never, never>);\
            \n\n{}\n\nexport interface Operations {}\n",
        rendered(catalog),
        block(&rows.collect::<Vec<_>>())
    )
}

pub(super) fn protocol(catalog: &Catalog<'_>, header: &str, identity: &str) -> String {
    let messages = rendered(catalog);
    let json = if messages.contains("JsonValue") { JSON } else { "" };
    let divider = "// --- [PROTOCOL] ------------------------------------------------------------------------";
    format!("// {header}\n\n{divider}\n\nexport const protocol = {};\n\n{json}{messages}\n", quoted(identity))
}

fn rendered(catalog: &Catalog<'_>) -> String {
    declarations(catalog, |name, Declaration { description, body, .. }, usage| {
        let spelling = Spelling { catalog, module: None, usage };
        let target = if catalog.is_parameterized(name) { format!("{name}<T>") } else { name.to_owned() };
        let declared = match body {
            Body::Record(fields) if !fields.is_empty() => format!("interface {target} {}", block(&spelling.members(fields))),
            body => format!("type {target} = {};", spelling.body(body)),
        };
        format!("{}export {declared}", comment(description.unwrap_or_default()))
    })
}
