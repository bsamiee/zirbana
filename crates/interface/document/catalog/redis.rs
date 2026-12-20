use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use hmac_sha256::Hash;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};

use crate::catalog::{MachineForm, Member, Service, ServiceMode, Upload};
use crate::category::Category;
use crate::names::Name;
use crate::process::{Probe, Ready, Stop};
use crate::secret::Generated;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(6379).unwrap();
const VOLUME: &str = "/data";

// --- [OPERATIONS] ----------------------------------------------------------------------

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
    let settings: &[(&str, &str)] = match DURABLE {
        true => &[("maxmemory", "1gb"), ("maxmemory-policy", "noeviction"), ("appendonly", "yes"), ("appendfsync", "everysec")],
        false => &[("maxmemory", "512mb"), ("maxmemory-policy", "allkeys-lru"), ("appendonly", "no")],
    };
    let auth = match ENGINE {
        Member::Redis => "REDISCLI_AUTH",
        _ => "VALKEYCLI_AUTH",
    };
    const ACL: &str = "/data/users.acl";
    const BOOTSTRAP: &str = "/tmp/users.acl";
    let start = r#"[ -e "$1" ] || { cp -p "$2" "$1.initial" && mv "$1.initial" "$1"; }; shift 2; exec docker-entrypoint.sh "$@""#;
    let password = &secrets[&Generated::Password];
    let arguments = iter::chain(&[("aclfile", ACL), ("dir", VOLUME), ("save", ""), ("databases", "1")], settings).flat_map(|&(setting, value)| [format!("--{setting}"), value.to_owned()]);
    let default = format!("user default on #{} ~* &* +@all\n", hex::encode(Hash::hash(password.expose_secret().as_bytes())));
    NEVec::new(Service {
        command: NEVec::from(("sh".to_owned(), ["-ec", start, "sh", ACL, BOOTSTRAP].into_iter().map(str::to_owned).chain([format!("{ENGINE}-server")]).chain(arguments).collect())),
        env: BTreeMap::from([(Generated::Password, (auth, password.clone()))]),
        port: PORT,
        volume: Some(VOLUME),
        ready: ready::<ENGINE>(PORT),
        stop: Stop { .. },
        uploads: vec![Upload { path: BOOTSTRAP, uid: 999, gid: 999, bytes: default.into_bytes().into() }],
        ..
    })
}
