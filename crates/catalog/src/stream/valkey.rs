//! Valkey as a stream: bounded at 1 GB, evicting nothing, appending each second, with no snapshot (decision 264).

use std::collections::BTreeMap;

use secrecy::SecretString;
use zirbana_types::{Generated, Name};

use crate::Machine;

/// A stream instance's server, which refuses a write past its bound in place of evicting one.
pub(crate) fn machine(_: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    crate::valkey::machine(&["--appendonly", "yes", "--appendfsync", "everysec", "--maxmemory-policy", "noeviction", "--maxmemory", "1gb", "--save", ""], secrets)
}
