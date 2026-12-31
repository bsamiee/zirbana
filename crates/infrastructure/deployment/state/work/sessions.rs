use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use zirbana::reference::Address;

use super::Rewrite;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(transparent)]
pub struct Parts(pub BTreeSet<Address>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(transparent)]
pub struct HostEffects(pub BTreeMap<HostAction, Vec<String>>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Rewrite, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum HostAction {
    Add,
    #[display("let Docker reach")]
    AllowRegistry,
    #[display("ask for the rights of root to see whether Docker reaches")]
    CheckRegistry,
    #[display("blocked by supervisor overrides")]
    Overridden,
    #[display("change networks of")]
    Connect,
    Create,
    #[display("edit and start")]
    Edit,
    Install,
    #[display("planned once its programs are installed")]
    Prepare,
    Probe,
    Pull,
    Recreate,
    Reload,
    Remove,
    Restart,
    Settle,
    Start,
    #[display("stop and install")]
    StopAndInstall,
    Update,
    #[display("update files of")]
    Upload,
}
