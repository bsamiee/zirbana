// --- [CONSTANTS] -----------------------------------------------------------------------

pub const API: &str = "https://api.cloudflare.com/client/v4";

pub const REGION: &str = "auto";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn endpoint(account: &str) -> String { format!("https://{account}.r2.cloudflarestorage.com") }
