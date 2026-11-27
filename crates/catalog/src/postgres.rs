use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::{NESlice, NEVec, nev};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, MapAccess};
use serde_with::{SetPreventDuplicates, TryFromInto, serde_as};
use zirbana_types::{Duration, ExecProbe, ExternallyTagged, Folder, Generated, Name, Ready, Signal, Stop, Tagged, TcpProbe};

use crate::{Built, Digests, Machine, Unit, Upload};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const MAX_IDENTIFIER_LENGTH: usize = 63;

pub const EXTENSIONS: &[&str] = &[
    "amcheck",
    "autoinc",
    "bloom",
    "btree_gin",
    "btree_gist",
    "citext",
    "cube",
    "dblink",
    "dict_int",
    "dict_xsyn",
    "earthdistance",
    "file_fdw",
    "fuzzystrmatch",
    "hstore",
    "insert_username",
    "intagg",
    "intarray",
    "isn",
    "lo",
    "ltree",
    "moddatetime",
    "pageinspect",
    "pg_buffercache",
    "pg_freespacemap",
    "pg_logicalinspect",
    "pg_partman",
    "pg_prewarm",
    "pg_stash_advice",
    "pg_stat_statements",
    "pg_surgery",
    "pg_textsearch",
    "pg_trgm",
    "pg_visibility",
    "pg_walinspect",
    "pgcrypto",
    "pgrowlocks",
    "pgstattuple",
    "plpgsql",
    "postgis",
    "postgis_raster",
    "postgis_sfcgal",
    "postgis_topology",
    "postgres_fdw",
    "refint",
    "seg",
    "sslinfo",
    "tablefunc",
    "tcn",
    "tsm_system_rows",
    "tsm_system_time",
    "unaccent",
    "uuid-ossp",
    "vector",
    "xml2",
];

pub const WORK: &str = include_str!("../../worker/src/postgres.sql");

pub const WORK_VERSION: i32 = include!("../../worker/src/postgres.version");

pub(crate) const PORTS: [NonZero<u16>; 2] = [NonZero::new(5432).unwrap(), NonZero::new(6432).unwrap()];

pub(crate) const BUILT: Built = Built {
    repositories: NESlice::try_from_slice(&["ghcr.io/bsamiee/zirbana-postgres:19", "docker.io/bsamiee/zirbana-postgres:19"]).unwrap(),
    base: "public.ecr.aws/docker/library/postgres:19@sha256:aaa10f7ba7328b4a221a6c3184d83eef885bd16bf1f6de864757863156b0a4d1",
    epoch: 1_795_573_162,
    platforms: &[
        (
            "linux/amd64",
            Digests { manifest: "sha256:c7182c9ecedafc144ab005e4706b00363e4159977f72769ce03e4ebb97304d56", config: "sha256:7121fc0b7ec8fee44bfc28cfaba002f03de69761b927648dda27549fe2f9cb1f" },
        ),
        (
            "linux/arm64",
            Digests { manifest: "sha256:5dc9978190a960d97093daa31428391acc282501de334a24f7b73d58063d901e", config: "sha256:5e5d54b9ac26392d794171bbdb925fe095e926adf9a174b754381bacc3283e7d" },
        ),
    ],
    dockerfile: include_str!("postgres.Dockerfile"),
};

// --- [MODELS] --------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A request of a PostgreSQL database.")]
#[serde(deny_unknown_fields)]
pub struct Postgres {
    #[schemars(description = "Extensions the database creates, each named once, from those the member's image holds.")]
    #[serde_as(deserialize_as = "SetPreventDuplicates<_>")]
    #[serde(default)]
    pub extensions: BTreeSet<String>,
    #[schemars(description = "Wanted structure of the database, written as its folder alone or with the hazards a change may carry.")]
    #[serde_as(deserialize_as = "Option<ExternallyTagged<Structure>>")]
    #[schemars(schema_with = "folder_or_structure")]
    pub structure: Option<Structure>,
}

fn folder_or_structure(generator: &mut SchemaGenerator) -> Schema {
    let (folder, structure) = (generator.subschema_for::<Folder>(), generator.subschema_for::<Structure>());
    json_schema!({ "anyOf": [folder, structure, { "type": "null" }] })
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[schemars(description = "Wanted structure of a database: a folder of SQL in its app's folder, and the hazards a change of it may carry.")]
#[serde(deny_unknown_fields)]
pub struct Structure {
    #[schemars(description = "Folder of SQL.")]
    #[serde_as(deserialize_as = "TryFromInto<PathBuf>")]
    pub folder: Folder,
    #[schemars(description = "Hazard kinds a change that loses data may carry, in the diff tool's own words.")]
    #[serde(default)]
    pub allow: Vec<String>,
}

impl<'de> Tagged<'de> for Structure {
    const EXPECTED: &'static str = "a folder of SQL, or `{ folder, allow }`";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        Folder::try_from(PathBuf::from(word)).map(|folder| Self { folder, allow: Vec::new() }).map_err(E::custom)
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Self::deserialize(MapAccessDeserializer::new(map))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn creatable(name: &str) -> bool { EXTENSIONS.binary_search(&name).is_ok() }

pub(crate) fn machine(instance: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
    const SETTINGS: [&str; 2] = ["shared_preload_libraries=pg_stat_statements,auto_explain,pg_textsearch", "auto_explain.log_min_duration=1s"];
    const INI: &str = "/etc/pgbouncer/pgbouncer.ini";
    const USERLIST: &str = "/etc/pgbouncer/userlist.txt";
    let [port, pooler] = PORTS;
    let password = secrets.get(&Generated::Password)?;
    let upload = |path, text: String| Upload { path, uid: 999, gid: 999, bytes: text.into_bytes().into() };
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
    let userlist = format!("\"postgres\" \"{}\"\n", password.expose_secret().replace('"', "\"\""));
    let server = Unit {
        command: NEVec::from(("postgres".to_owned(), SETTINGS.into_iter().flat_map(|setting| ["-c", setting]).map(str::to_owned).collect())),
        env: BTreeMap::from([("POSTGRES_PASSWORD", password.clone())]),
        port,
        volume: Some("/var/lib/postgresql"),
        ready: Ready::Exec(ExecProbe { exec: nev!["pg_isready".to_owned(), "--host=127.0.0.1".to_owned(), format!("--port={port}")], .. }),
        stop: Stop { within: Duration::from_secs(const { NonZero::new(60).unwrap() }), .. },
        ..
    };
    let pgbouncer = Unit {
        name: Some("pgbouncer"),
        command: nev!["pgbouncer".to_owned(), INI.to_owned()],
        user: Some("postgres"),
        port: pooler,
        ready: Ready::Tcp(TcpProbe { tcp: pooler, .. }),
        stop: Stop { signal: Some(Signal::Int), within: Duration::from_secs(const { NonZero::new(90).unwrap() }) },
        uploads: vec![upload(INI, ini), upload(USERLIST, userlist)],
        ..
    };
    Some(Machine { units: nev![server, pgbouncer] })
}
