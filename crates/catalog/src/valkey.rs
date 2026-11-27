use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use hmac_sha256::Hash;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_types::{ExecProbe, Generated, Name, Ready, Stop};

use crate::{Machine, Unit, Upload};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const PIN: &str = "ghcr.io/valkey-io/valkey:9.2.0@sha256:1c2b25b09f354c66fe994733acdf12fcfd4bdf6f3bd92b88a93a70378d884056";
pub(crate) const PORT: NonZero<u16> = NonZero::new(6379).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn cache(_: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    machine(&[("maxmemory", "512mb"), ("maxmemory-policy", "allkeys-lru"), ("save", ""), ("appendonly", "no")], secrets)
}

pub(crate) fn key_value(_: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    machine(&[("maxmemory", "1gb"), ("maxmemory-policy", "noeviction"), ("save", ""), ("appendonly", "yes"), ("appendfsync", "everysec")], secrets)
}

fn machine(settings: &[(&str, &str)], secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    const DATA: &str = "/data";
    const ACL: &str = "/data/users.acl";
    let password = secrets.get(&Generated::Password)?;
    let arguments = iter::chain(&[("aclfile", ACL), ("dir", DATA)], settings).flat_map(|&(setting, value)| [format!("--{setting}"), value.to_owned()]);
    let default = format!("user default on #{} ~* &* +@all\n", hex::encode(Hash::hash(password.expose_secret().as_bytes())));
    Some(Machine {
        units: NEVec::new(Unit {
            command: NEVec::from(("valkey-server".to_owned(), arguments.collect())),
            env: BTreeMap::from([("VALKEYCLI_AUTH", password.clone())]),
            port: PORT,
            volume: Some(DATA),
            ready: Ready::Exec(ExecProbe { exec: nev!["valkey-cli".to_owned(), "-e".to_owned(), "ping".to_owned()], .. }),
            stop: Stop { .. },
            uploads: vec![Upload { path: ACL, uid: 999, gid: 999, bytes: default.into_bytes().into() }],
            ..
        }),
    })
}
