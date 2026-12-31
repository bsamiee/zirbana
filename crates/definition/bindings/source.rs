use genco::{Tokens, lang::Lang};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub fn format_source<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn format_line<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_string().expect("generated source has balanced tokens")
}
