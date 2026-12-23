use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use hmac_sha256::Hash;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};

use crate::catalog::{MachineForm, Member, Service, ServiceMode, Upload};
use crate::category::Category;
use crate::measure::Size;
use crate::names::Name;
use crate::process::{Probe, Ready, Stop};
use crate::secret::Generated;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(6379).unwrap();
const VOLUME: &str = "/data";
const ACL: &str = "/data/users.acl";
const BOOTSTRAP: &str = "/tmp/users.acl";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn client_auth(member: Member) -> Option<&'static str> {
    match member {
        Member::Redis => Some("REDISCLI_AUTH"),
        Member::Valkey => Some("VALKEYCLI_AUTH"),
        _ => None,
    }
}

#[must_use]
pub fn acl_password_hash(password: &SecretString) -> String { hex::encode(Hash::hash(password.expose_secret().as_bytes())) }

#[must_use]
pub const fn memory_limit(category: Category) -> Option<Size> {
    match category {
        Category::Cache => Some(memory::<false>()),
        Category::KeyValue => Some(memory::<true>()),
        _ => None,
    }
}

const fn memory<const DURABLE: bool>() -> Size { Size(const { NonZero::new(if DURABLE { 1 << 30 } else { 512 << 20 }).unwrap() }) }

pub(super) const fn form<const ENGINE: Member>(category: Category) -> Option<MachineForm> {
    let built: fn(&Name, ServiceMode, &BTreeMap<Generated, SecretString>) -> NEVec<Service> = match category {
        Category::Cache => server::<ENGINE, false>,
        Category::KeyValue => server::<ENGINE, true>,
        _ => return None,
    };
    Some(MachineForm { secrets: &[Generated::Password], volume: Some(VOLUME), probe_ports: &[PORT], ready: ready::<ENGINE>, built })
}

fn ready<const ENGINE: Member>(_: NonZero<u16>) -> Ready<NonZero<u16>> { Ready::Probe { probe: Probe::Exec(nev![format!("{ENGINE}-cli"), "-e".to_owned(), "ping".to_owned()]), .. } }

fn server<const ENGINE: Member, const DURABLE: bool>(_: &Name, _: ServiceMode, secrets: &BTreeMap<Generated, SecretString>) -> NEVec<Service> {
    let settings: &[(&str, &str)] =
        if DURABLE { &[("maxmemory-policy", "noeviction"), ("appendonly", "yes"), ("appendfsync", "everysec")] } else { &[("maxmemory-policy", "allkeys-lru"), ("appendonly", "no")] };
    let start = r#"[ -e "$1" ] || { cp -p "$2" "$1.initial" && mv "$1.initial" "$1"; }; shift 2; exec docker-entrypoint.sh "$@""#;
    let password = &secrets[&Generated::Password];
    let limit = memory::<DURABLE>().0.to_string();
    let flags = [("aclfile", ACL), ("dir", VOLUME), ("save", ""), ("databases", "1"), ("maxmemory", limit.as_str())];
    let arguments = iter::chain(flags, settings.iter().copied()).flat_map(|(setting, value)| [format!("--{setting}"), value.to_owned()]);
    let default = format!("user default on #{} ~* &* +@all\n", acl_password_hash(password));
    NEVec::new(Service {
        command: NEVec::from(("sh".to_owned(), ["-ec", start, "sh", ACL, BOOTSTRAP].into_iter().map(str::to_owned).chain([format!("{ENGINE}-server")]).chain(arguments).collect())),
        env: client_auth(ENGINE).into_iter().map(|auth| (Generated::Password, (auth, password.clone()))).collect(),
        port: PORT,
        volume: Some(VOLUME),
        ready: ready::<ENGINE>(PORT),
        stop: Stop { .. },
        uploads: vec![Upload { path: BOOTSTRAP, uid: 999, gid: 999, bytes: default.into_bytes().into() }],
        ..
    })
}
