//! Valkey as kept key-value data: bounded at 1 GB, evicting nothing, appending each second, with no snapshot (decisions 264, 484, and 568).

use std::collections::BTreeMap;

use secrecy::SecretString;
use zirbana_types::{Generated, Name};

use crate::Machine;

/// A key-value instance's server, which refuses a write past its bound in place of evicting one.
pub(crate) fn machine(_: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    crate::valkey::machine(&["--appendonly", "yes", "--appendfsync", "everysec", "--maxmemory-policy", "noeviction", "--maxmemory", "1gb", "--save", ""], secrets)
}
