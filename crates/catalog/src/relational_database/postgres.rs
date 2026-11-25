//! PostgreSQL, the member of the relational database category, by the options of a request of its database and the containers of its `machine`
//! form.

use core::marker::PhantomData;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::PathBuf;

use nonempty_collections::{NEVec, nev};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde::de::{self, MapAccess, Visitor as _};
use serde_with::{TryFromInto, serde_as};
use zirbana_types::{ExecProbe, ExternallyTagged, Folder, Generated, Name, Object, Ready, Tagged, TcpProbe};

use crate::{Machine, Server, Upload};

/// A request of a PostgreSQL database.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Postgres {
    /// Extensions the database installs.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Wanted structure of the database, written as its folder alone or with the hazards a change may carry.
    #[serde_as(deserialize_as = "Option<ExternallyTagged<Structure>>")]
    #[schemars(schema_with = "folder_or_structure")]
    pub structure: Option<Structure>,
}

/// Wanted structure of a database: a folder of SQL in its app's folder, and the hazards a change of it may carry.
#[serde_as]
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Structure {
    /// Folder of SQL.
    #[serde_as(deserialize_as = "TryFromInto<PathBuf>")]
    #[schemars(with = "String")]
    pub folder: Folder,
    /// Hazard kinds a change that loses data may carry, in the diff tool's own words.
    #[serde(default)]
    pub allow: Vec<String>,
}

/// The two forms a writer states a structure in, as the description shows them: its folder alone, or its fields.
fn folder_or_structure(generator: &mut SchemaGenerator) -> Schema { json_schema!({ "anyOf": [{ "type": "string" }, generator.subschema_for::<Structure>()] }) }

impl<'de> Tagged<'de> for Structure {
    const EXPECTED: &'static str = "a folder of SQL, or `{ folder, allow }`";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        Folder::try_from(PathBuf::from(word)).map(|folder| Self { folder, allow: Vec::new() }).map_err(E::custom)
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Object(PhantomData).visit_map(map)
    }
}

/// The work schema the engine installs in each database whose app names a queue or a stream (decisions 299 and 560).
///
/// It is the worker crate's own file, read here with no crate edge between them, and a stream's database holds it too.
pub const WORK: &str = include_str!("../../../worker/src/postgres.sql");

/// The version of the work schema `WORK` writes in `zirbana.self`, which the engine installs and reads back (decision 560).
pub const WORK_VERSION: i32 = 1;

/// Ports PostgreSQL and `PgBouncer` listen on in their network.
pub(crate) const PORTS: [NonZero<u16>; 2] = [NonZero::new(5432).unwrap(), NonZero::new(6432).unwrap()];

/// The image's `postgres` under decision 268's settings and 19.0's own for the rest (decision 453), ready by `pg_isready` (decision 259), and
/// `PgBouncer` as `postgres`, since it refuses root and the image's entrypoint runs any command but `postgres` as root, over its two files
/// (decisions 269 and 494).
///
/// Each file is owned by `postgres`, uid and gid 999 (docker-library/postgres `19/trixie/Dockerfile:11-13`), and the password's every `"` is
/// doubled in the auth file, as `PgBouncer` reads a field (`PgBouncer` 1.26.1 `doc/config.md:1643`).
pub(crate) fn machine(instance: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    const INI: &str = "/etc/pgbouncer/pgbouncer.ini";
    const USERLIST: &str = "/etc/pgbouncer/userlist.txt";
    let [port, pooler] = PORTS;
    let password = secrets.get(&Generated::Password)?;
    let ini = format!(
        "[databases]
* = host={instance} port={port}

[pgbouncer]
listen_addr = *
auth_type = scram-sha-256
auth_file = {USERLIST}
auth_user = postgres
pool_mode = transaction
ignore_startup_parameters = extra_float_digits
"
    );
    let settings = ["shared_preload_libraries=pg_stat_statements,auto_explain,pg_textsearch", "auto_explain.log_min_duration=1s"];
    Some(Machine {
        server: Server {
            command: NEVec::from(("postgres".to_owned(), settings.into_iter().flat_map(|setting| ["-c", setting]).map(str::to_owned).collect())),
            env: BTreeMap::from([("POSTGRES_PASSWORD", password.clone())]),
            user: None,
            port,
            volume: Some("/var/lib/postgresql"),
            ready: Ready::Exec(ExecProbe { exec: nev!["pg_isready".to_owned(), "--host=127.0.0.1".to_owned(), format!("--port={port}")], .. }),
            uploads: Vec::new(),
        },
        pooler: Some(Server {
            command: nev!["pgbouncer".to_owned(), INI.to_owned()],
            env: BTreeMap::new(),
            user: Some("postgres"),
            port: pooler,
            volume: None,
            ready: Ready::Tcp(TcpProbe { tcp: pooler, .. }),
            uploads: vec![
                Upload { path: INI, uid: 999, gid: 999, bytes: ini.into_bytes().into() },
                Upload { path: USERLIST, uid: 999, gid: 999, bytes: format!("\"postgres\" \"{}\"\n", password.expose_secret().replace('"', "\"\"")).into_bytes().into() },
            ],
        }),
    })
}
