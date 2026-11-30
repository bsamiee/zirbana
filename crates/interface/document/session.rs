use nutype::nutype;
use serde_with::{DeserializeFromStr, SerializeDisplay};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const FIXTURE: &str = "fixture";

// --- [MODELS] --------------------------------------------------------------------------

#[nutype(validate(not_empty), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr, SerializeDisplay))]
pub struct Label(String);
