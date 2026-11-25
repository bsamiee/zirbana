//! Valkey as a cache: bounded at 512 MB, evicting any key, with no snapshot and no append-only file (decision 263).

use std::collections::BTreeMap;

use secrecy::SecretString;
use zirbana_types::{Generated, Name};

use crate::Machine;

/// A cache instance's server, which holds nothing it cannot rebuild.
pub(crate) fn machine(_: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    crate::valkey::machine(&["--maxmemory", "512mb", "--maxmemory-policy", "allkeys-lru", "--save", "", "--appendonly", "no"], secrets)
}
