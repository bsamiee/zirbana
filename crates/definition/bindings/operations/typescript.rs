use itertools::Itertools;

use crate::operations::Module;
use crate::typescript::{Spelling, member, object, text};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn file(Module { header, constant: [constant, value], types, operations }: &Module<'_>) -> String {
    let spelling = Spelling { json: "JsonValue" };
    let rows = operations.iter().map(|(name, input, output)| {
        let exchange = [("input", input), ("output", output)].map(|(side, annotation)| member(side, None, true, &spelling.annotation(annotation)));
        member(name, None, true, &object(&exchange))
    });
    let rows = rows.collect_vec();
    let operations = rows.first().map_or_default(|_| format!("\nexport interface Operations {}\n", object(&rows)));
    let json = "export type JsonValue = null | boolean | number | bigint | string | readonly JsonValue[] | { readonly [key: string]: JsonValue };";
    let divider = format!("{:-<90}", "// --- [TYPES] ");
    format!("// {header}\n\nexport const {constant} = {};\n\n{divider}\n\n{json}\n\n{}{operations}", text(value), spelling.declarations(types))
}
