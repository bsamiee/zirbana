use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use hmac_sha256::Hash;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};

use crate::{Generated, Name, Probe, Ready, Service, ServiceMode, Stop, Upload};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const PIN: &str = "ghcr.io/valkey-io/valkey:9.2.1@sha256:169567d6288e5f08aa141847c0c3e0864a32e727682ca6f052a20567c7103ef8";
pub(crate) const PORT: NonZero<u16> = NonZero::new(6379).unwrap();
pub(crate) const VOLUME: &str = "/data";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn cache(_: &Name, _: ServiceMode, secrets: &BTreeMap<Generated, SecretString>) -> NEVec<Service> {
    server(&[("maxmemory", "512mb"), ("maxmemory-policy", "allkeys-lru"), ("save", ""), ("appendonly", "no")], secrets)
}

pub(crate) fn key_value(_: &Name, _: ServiceMode, secrets: &BTreeMap<Generated, SecretString>) -> NEVec<Service> {
    server(&[("maxmemory", "1gb"), ("maxmemory-policy", "noeviction"), ("save", ""), ("appendonly", "yes"), ("appendfsync", "everysec")], secrets)
}

pub(super) fn ready(_: NonZero<u16>) -> Ready<NonZero<u16>> { Ready::Probe { probe: Probe::Exec(nev!["valkey-cli".to_owned(), "-e".to_owned(), "ping".to_owned()]), .. } }

fn server(settings: &[(&str, &str)], secrets: &BTreeMap<Generated, SecretString>) -> NEVec<Service> {
    const ACL: &str = "/data/users.acl";
    const BOOTSTRAP: &str = "/tmp/users.acl";
    let start = r#"[ -e "$1" ] || { cp -p "$2" "$1.initial" && mv "$1.initial" "$1"; }; shift 2; exec docker-entrypoint.sh "$@""#;
    let password = &secrets[&Generated::Password];
    let arguments = iter::chain(&[("aclfile", ACL), ("dir", VOLUME)], settings).flat_map(|&(setting, value)| [format!("--{setting}"), value.to_owned()]);
    let default = format!("user default on #{} ~* &* +@all\n", hex::encode(Hash::hash(password.expose_secret().as_bytes())));
    NEVec::new(Service {
        command: NEVec::from(("sh".to_owned(), ["-ec", start, "sh", ACL, BOOTSTRAP, "valkey-server"].into_iter().map(str::to_owned).chain(arguments).collect())),
        env: BTreeMap::from([(Generated::Password, ("VALKEYCLI_AUTH", password.clone()))]),
        port: PORT,
        volume: Some(VOLUME),
        ready: ready(PORT),
        stop: Stop { .. },
        uploads: vec![Upload { path: BOOTSTRAP, uid: 999, gid: 999, bytes: default.into_bytes().into() }],
        ..
    })
}
