//! Valkey, the member of the cache, key-value, and stream categories, by what both its forms share: one image, port, folder, probe, variable,
//! and ACL file.

use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use hmac_sha256::Hash;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_types::{ExecProbe, Generated, Ready};

use crate::{Machine, Server, Upload};

/// Port a Valkey server listens on in its network.
pub(crate) const PORT: NonZero<u16> = NonZero::new(6379).unwrap();

/// The server of a Valkey instance under the settings of its category (decisions 260, 262 to 264, and 493).
///
/// Its ACL file holds the default user alone under the SHA-256 of its password and is owned by `valkey`, uid and gid 999 (valkey-container
/// `9.2/debian/Dockerfile:92-93`), and `-e` makes its probe fail under `-LOADING`, `-NOAUTH`, and `WRONGPASS`.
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
