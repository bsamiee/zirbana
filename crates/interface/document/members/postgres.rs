use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::{NESlice, NEVec, nev};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use secrecy::{ExposeSecret as _, SecretString};
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, MapAccess};
use serde::{Deserialize, Serialize};
use serde_with::{SetPreventDuplicates, TryFromInto, serde_as};
use strum::{IntoStaticStr, VariantArray};

use crate::tagged::ExternallyTagged;
use crate::{Digests, Duration, Folder, Generated, ImageBuild, Name, Probe, Ready, Service, ServiceMode, Signal, Stop, Tagged, Upload};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, strum::Display, IntoStaticStr, VariantArray)]
#[schemars(description = "An extension a database creates, from those the member's image holds.")]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Extension {
    Amcheck,
    Autoinc,
    Bloom,
    BtreeGin,
    BtreeGist,
    Citext,
    Cube,
    Dblink,
    DictInt,
    DictXsyn,
    Earthdistance,
    FileFdw,
    Fuzzystrmatch,
    Hstore,
    InsertUsername,
    Intagg,
    Intarray,
    Isn,
    Lo,
    Ltree,
    Moddatetime,
    Pageinspect,
    PgBuffercache,
    PgFreespacemap,
    PgLogicalinspect,
    PgPartman,
    PgPrewarm,
    PgStashAdvice,
    PgStatStatements,
    PgSurgery,
    PgTextsearch,
    PgTrgm,
    PgVisibility,
    PgWalinspect,
    Pgcrypto,
    Pgrowlocks,
    Pgstattuple,
    Plpgsql,
    Postgis,
    PostgisRaster,
    PostgisSfcgal,
    PostgisTopology,
    PostgresFdw,
    Refint,
    Seg,
    Sslinfo,
    Tablefunc,
    Tcn,
    TsmSystemRows,
    TsmSystemTime,
    Unaccent,
    #[serde(rename = "uuid-ossp")]
    #[strum(serialize = "uuid-ossp")]
    UuidOssp,
    Vector,
    Xml2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum EngineRole {
    Migrator,
    Mover,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const ENGINE_ROLE_SUFFIX: usize = {
    let (mut longest, mut rest) = (0, EngineRole::VARIANTS);
    while let [role, others @ ..] = rest {
        longest = if suffix(*role).len() > longest { suffix(*role).len() } else { longest };
        rest = others;
    }
    longest
};

pub const MAX_IDENTIFIER_LENGTH: usize = 63;

pub const LIMITS: &str = "/etc/pgbouncer/limits.ini";

pub const USER: (u32, u32) = (999, 999);

pub const POOLER: &str = "pgbouncer";

pub(crate) const VOLUME: &str = "/var/lib/postgresql";

pub(crate) const PORTS: [NonZero<u16>; 2] = [NonZero::new(5432).unwrap(), NonZero::new(6432).unwrap()];

pub(crate) const IMAGE_BUILD: ImageBuild = ImageBuild {
    repositories: NESlice::try_from_slice(&["ghcr.io/bsamiee/zirbana-postgres:19", "docker.io/bsamiee/zirbana-postgres:19"]).unwrap(),
    base: "public.ecr.aws/docker/library/postgres:19@sha256:4ea94de574c17f0372722806c949757050fbb1cd7648410fe45d6bba275cc00e",
    toolchain: "public.ecr.aws/docker/library/golang:1.27.4-trixie@sha256:430985542100b871e108ccc00e8dcc5eef08ca14ee5825e98ebf563d8ffec4ee",
    epoch: 1_795_573_162,
    platforms: &[
        (
            "linux/amd64",
            Digests { manifest: "sha256:8861bc5cfce36aee1de7334e0da8d38308f2c34dcccf34504bd8cdf3eb5b8ea3", config: "sha256:73ed998932db8bb6ecddebd31f1e9c575399092261c12aeedc1819c2c44171b7" },
        ),
        (
            "linux/arm64",
            Digests { manifest: "sha256:755d520751736ab91b11267775e410f24948bbe988d299516cb9a14459d8dee3", config: "sha256:88bec614e6fed81446f601e5f73de9c6608b919cb53c5706b93b46850407e11a" },
        ),
    ],
    dockerfile: include_str!("postgres.Dockerfile"),
};

// --- [MODELS] --------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A request of a PostgreSQL database.")]
#[serde(deny_unknown_fields)]
pub struct Postgres {
    #[schemars(description = "Extensions the database creates, each named once.")]
    #[serde_as(deserialize_as = "SetPreventDuplicates<_>")]
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub extensions: BTreeSet<Extension>,
    #[schemars(description = "Wanted structure of the database, written as its folder alone or with the hazards a change may carry.")]
    #[serde_as(deserialize_as = "Option<ExternallyTagged<Structure>>")]
    #[schemars(schema_with = "folder_or_structure")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structure: Option<Structure>,
}

fn folder_or_structure(generator: &mut SchemaGenerator) -> Schema {
    let (folder, structure) = (generator.subschema_for::<Folder>(), generator.subschema_for::<Structure>());
    json_schema!({ "anyOf": [folder, structure, { "type": "null" }] })
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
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
pub fn engine_role(spelling: &str, role: EngineRole) -> String { format!("{spelling}{}", suffix(role)) }

const fn suffix(role: EngineRole) -> &'static str {
    match role {
        EngineRole::Migrator => "_owner",
        EngineRole::Mover => "_mover",
    }
}

pub(crate) fn services(instance: &Name, serving: ServiceMode, secrets: &BTreeMap<Generated, SecretString>) -> NEVec<Service> {
    const SETTINGS: [&str; 2] = ["shared_preload_libraries=pg_stat_statements,auto_explain,pg_textsearch", "auto_explain.log_min_duration=1s"];
    const UNKEPT: [&str; 3] = ["fsync=off", "synchronous_commit=off", "full_page_writes=off"];
    const INI: &str = "/etc/pgbouncer/pgbouncer.ini";
    const USERLIST: &str = "/etc/pgbouncer/userlist.txt";
    let [port, pooler] = PORTS;
    let password = &secrets[&Generated::Password];
    let unkept: &[&str] = match serving {
        ServiceMode::Deployed => &[],
        ServiceMode::Fixture => &UNKEPT,
    };
    let upload = |path, text: String| Upload { path, uid: USER.0, gid: USER.1, bytes: text.into_bytes().into() };
    let ini = format!(
        "[databases]
* = host={instance} port={port}

[pgbouncer]
listen_addr = *
auth_type = scram-sha-256
auth_file = {USERLIST}
auth_user = postgres
auth_dbname = postgres
pool_mode = transaction
ignore_startup_parameters = extra_float_digits
%include {LIMITS}
"
    );
    let settings = iter::chain(SETTINGS, unkept.iter().copied()).flat_map(|setting| ["-c", setting]).map(str::to_owned);
    let userlist = format!("\"postgres\" \"{}\"\n", password.expose_secret().replace('"', "\"\""));
    let server = Service {
        command: NEVec::from(("postgres".to_owned(), settings.collect())),
        env: BTreeMap::from([(Generated::Password, ("POSTGRES_PASSWORD", password.clone()))]),
        port,
        volume: Some(VOLUME),
        ready: Ready::Probe {
            probe: Probe::Exec(nev![
                "psql".to_owned(),
                "--host=/var/run/postgresql".to_owned(),
                format!("--port={port}"),
                "--username=postgres".to_owned(),
                "--no-align".to_owned(),
                "--tuples-only".to_owned(),
                "--command=select 1 / (current_setting('listen_addresses') <> '')::int".to_owned()
            ]),
            ..
        },
        stop: Stop { within: Duration::from_secs(const { NonZero::new(60).unwrap() }), .. },
        ..
    };
    let pgbouncer = Service {
        name: Some(POOLER),
        command: nev!["sh".to_owned(), "-c".to_owned(), format!("ulimit -n \"$(ulimit -Hn)\" && exec pgbouncer {INI}")],
        user: Some("postgres"),
        port: pooler,
        ready: Ready::Probe { probe: Probe::Tcp(pooler), .. },
        stop: Stop { signal: Some(Signal::Int), within: Duration::from_secs(const { NonZero::new(90).unwrap() }) },
        uploads: vec![upload(INI, ini), upload(USERLIST, userlist), upload(LIMITS, String::new())],
        ..
    };
    nev![server, pgbouncer]
}
