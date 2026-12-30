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
pub enum HostAction {
    #[display("add")]
    Add,
    #[display("let Docker reach")]
    AllowRegistry,
    #[display("ask for the rights of root to see whether Docker reaches")]
    CheckRegistry,
    #[display("blocked by supervisor overrides")]
    Overridden,
    #[display("change networks of")]
    Connect,
    #[display("create")]
    Create,
    #[display("edit and start")]
    Edit,
    #[display("install")]
    Install,
    #[display("planned once its programs are installed")]
    Prepare,
    #[display("probe")]
    Probe,
    #[display("pull")]
    Pull,
    #[display("recreate")]
    Recreate,
    #[display("reload")]
    Reload,
    #[display("remove")]
    Remove,
    #[display("restart")]
    Restart,
    #[display("settle")]
    Settle,
    #[display("start")]
    Start,
    #[display("stop and install")]
    StopAndInstall,
    #[display("update")]
    Update,
    #[display("update files of")]
    Upload,
}
