use std::collections::BTreeMap;

use secrecy::SecretString;
use zirbana_types::{Generated, Name};

use crate::Machine;

pub(crate) fn machine(_: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    crate::valkey::machine(&["--maxmemory", "512mb", "--maxmemory-policy", "allkeys-lru", "--save", "", "--appendonly", "no"], secrets)
}
