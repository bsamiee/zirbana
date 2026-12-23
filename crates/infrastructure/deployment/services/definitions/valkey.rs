use core::num::NonZero;
use std::collections::BTreeMap;

use hmac_sha256::Hash;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Probe, Ready, Stop};
use zirbana::service::ServiceKind;
use zirbana_docker::containers::files::Upload;
use zirbana_placement::catalog::{Generated, Member, memory_limit};

use super::ServiceDefinition;

// --- [VALUES] --------------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(6379).unwrap();

const VOLUME: &str = "/data";
const ACL: &str = "/data/users.acl";
const BOOTSTRAP: &str = "/tmp/users.acl";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn services(member: Member, category: ServiceKind, secrets: &BTreeMap<Generated, SecretString>) -> NEVec<ServiceDefinition> {
    let settings: &[(&str, &str)] = match category {
        ServiceKind::KeyValue => &[("maxmemory-policy", "noeviction"), ("appendonly", "yes"), ("appendfsync", "everysec")],
        _ => &[("maxmemory-policy", "allkeys-lru"), ("appendonly", "no")],
    };
    let start = r#"[ -e "$1" ] || { cp -p "$2" "$1.initial" && mv "$1.initial" "$1"; }; shift 2; exec docker-entrypoint.sh "$@""#;
    let password = &secrets[&Generated::Password];
    let limit = memory_limit(category).map(|limit| ("maxmemory", limit.0.to_string()));
    let flags = [("aclfile", ACL), ("dir", VOLUME), ("save", ""), ("databases", "1")];
    let arguments =
        flags.into_iter().chain(limit.as_ref().map(|(name, value)| (*name, value.as_str()))).chain(settings.iter().copied()).flat_map(|(setting, value)| [format!("--{setting}"), value.to_owned()]);
    let default = format!("user default on #{} ~* &* +@all\n", acl_password_hash(password));
    NEVec::new(ServiceDefinition {
        command: NEVec::from(("sh".to_owned(), ["-ec", start, "sh", ACL, BOOTSTRAP].into_iter().map(str::to_owned).chain([format!("{member}-server")]).chain(arguments).collect())),
        env: client_auth(member).into_iter().map(|auth| (Generated::Password, (auth, password.clone()))).collect(),
        port: PORT,
        volume: Some(VOLUME),
        ready: ready(member),
        stop: Stop { .. },
        uploads: vec![Upload { path: BOOTSTRAP.to_owned(), uid: 999, gid: 999, bytes: default.into_bytes().into(), .. }],
        ..
    })
}

pub(super) fn ready(member: Member) -> Ready<NonZero<u16>> { Ready::Probe { probe: Probe::Exec(nev![format!("{member}-cli"), "-e".to_owned(), "ping".to_owned()]), .. } }

#[must_use]
pub const fn client_auth(member: Member) -> Option<&'static str> {
    match member {
        Member::Redis => Some("REDISCLI_AUTH"),
        Member::Valkey => Some("VALKEYCLI_AUTH"),
        _ => None,
    }
}

fn acl_password_hash(password: &SecretString) -> String { hex::encode(Hash::hash(password.expose_secret().as_bytes())) }
