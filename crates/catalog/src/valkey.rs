use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use hmac_sha256::Hash;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_types::{ExecProbe, Generated, Ready};

use crate::{Machine, Server, Upload};

pub(crate) const PORT: NonZero<u16> = NonZero::new(6379).unwrap();

pub(crate) fn machine(settings: &[&str], secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    const ACL: &str = "/data/users.acl";
    let password = secrets.get(&Generated::Password)?;
    let arguments = iter::chain(&["--aclfile", ACL, "--dir", "/data"], settings).map(|argument| (*argument).to_owned());
    Some(Machine {
        server: Server {
            command: NEVec::from(("valkey-server".to_owned(), arguments.collect())),
            env: BTreeMap::from([("VALKEYCLI_AUTH", password.clone())]),
            user: None,
            port: PORT,
            volume: Some("/data"),
            ready: Ready::Exec(ExecProbe { exec: nev!["valkey-cli".to_owned(), "-e".to_owned(), "ping".to_owned()], .. }),
            uploads: vec![Upload {
                path: ACL,
                uid: 999,
                gid: 999,
                bytes: format!("user default on #{} ~* &* +@all\n", hex::encode(Hash::hash(password.expose_secret().as_bytes()))).into_bytes().into(),
            }],
        },
        pooler: None,
    })
}
