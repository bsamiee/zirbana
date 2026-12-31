use schemars::JsonSchema;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(JsonSchema)]
#[expect(dead_code, reason = "A case reads the schema alone")]
pub(crate) struct Status {
    is_full: bool,
}
