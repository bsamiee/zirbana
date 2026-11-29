use itertools::Itertools as _;
use serde::{Deserialize, Serialize};

use crate::VariableName;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Generated {
    Password,
    AccessKeyId,
    SecretAccessKey,
    KeyEncryptionKey,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Secret {
    #[display("secret `{_0}`")]
    Named(VariableName),
    #[display("credential {}", _0.iter().format_with(", or ", |set, write_set| write_set(&set.iter().format_with(" with ", |name, write_name| write_name(&format_args!("`{name}`"))))))]
    Credential(&'static [&'static [&'static str]]),
}
