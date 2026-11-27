use std::collections::BTreeMap;

use secrecy::SecretString;
use zirbana_types::{Generated, Name};

use crate::Machine;

pub(crate) fn machine(_: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    crate::valkey::machine(&["--appendonly", "yes", "--appendfsync", "everysec", "--maxmemory-policy", "noeviction", "--maxmemory", "1gb", "--save", ""], secrets)
}
