use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use hmac_sha256::Hash;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret as _, SecretString};

use crate::{Generated, Name, Probe, Ready, Service, ServiceMode, Stop, Upload};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const PIN: &str = "ghcr.io/valkey-io/valkey:9.2.1@sha256:169567d6288e5f08aa141847c0c3e0864a32e727682ca6f052a20567c7103ef8";
pub(crate) const PORT: NonZero<u16> = NonZero::new(6379).unwrap();
pub(crate) const SECRETS: &[Generated] = &[Generated::Password];
pub(crate) const VOLUME: &str = "/data";
const SOCKET: &str = "/tmp/valkey.sock";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn cache(_: &Name, _: ServiceMode, secrets: &BTreeMap<Generated, SecretString>) -> NEVec<Service> {
    server(&[("maxmemory", "512mb"), ("maxmemory-policy", "allkeys-lru"), ("save", ""), ("appendonly", "no")], secrets)
}

pub(crate) fn key_value(_: &Name, _: ServiceMode, secrets: &BTreeMap<Generated, SecretString>) -> NEVec<Service> {
    server(&[("maxmemory", "1gb"), ("maxmemory-policy", "noeviction"), ("save", ""), ("appendonly", "yes"), ("appendfsync", "everysec")], secrets)
}

fn server(settings: &[(&str, &str)], secrets: &BTreeMap<Generated, SecretString>) -> NEVec<Service> {
    const ACL: &str = "/data/users.acl";
    let password = &secrets[&Generated::Password];
    let arguments = iter::chain(&[("aclfile", ACL), ("dir", VOLUME), ("unixsocket", SOCKET)], settings).flat_map(|&(setting, value)| [format!("--{setting}"), value.to_owned()]);
    let default = format!("user default on #{} ~* &* +@all\n", hex::encode(Hash::hash(password.expose_secret().as_bytes())));
    NEVec::new(Service {
        command: NEVec::from(("valkey-server".to_owned(), arguments.collect())),
        env: BTreeMap::from([(Generated::Password, ("VALKEYCLI_AUTH", password.clone()))]),
        port: PORT,
        volume: Some(VOLUME),
        ready: Ready::Probe { probe: Probe::Exec(nev!["valkey-cli".to_owned(), "-s".to_owned(), SOCKET.to_owned(), "-e".to_owned(), "ping".to_owned()]), .. },
        stop: Stop { .. },
        uploads: vec![Upload { path: ACL, uid: 999, gid: 999, bytes: default.into_bytes().into() }],
        ..
    })
}
