//! One folder per category, one file per member until its second form; bases.
//!
//! A category states the instance its shares sit on, the limit of a share's name, and its property vocabulary, and a member its image pin,
//! options, and the containers of its `machine` form, each as data the resolver, the document, and the planner read. A member's folder and file
//! enter with its first options, its pin sits in one pin file an updater bumps, and the containers of every member's `machine` form sit in one
//! function, one arm per member.
#![feature(default_field_values)]

use core::num::{NonZero, ParseIntError};
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use sha2::{Digest as _, Sha256};
use zirbana_types::{Command, ExecProbe, Http, HttpPath, HttpProbe, Name, Ready, TcpProbe};

mod bases;
mod relational_database;

pub use bases::{Base, Crate, Dotnet, Files, Package};
pub use relational_database::{Postgres, Structure};

/// A category an app requests a share of, by the rows of DESIGN 06.1 that have a first member, written as its words joined by hyphens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum Category {
    RelationalDatabase,
    ObjectStorage,
    Cache,
    /// Key-value data kept and never evicted, whose share sits on the stream instance (decision 484).
    KeyValue,
    Queue,
    Stream,
}

/// A product the catalog integrates, in one category or two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Member {
    Postgres,
    Valkey,
    Seaweedfs,
    Rustfs,
}

/// What a category states, as data the resolver and the document read.
#[derive(Debug)]
pub struct Interface {
    /// Category and member of the instance a share sits on.
    pub instance: (Category, Member),
    /// Longest name a share may hold inside its member, measured on its owner's text, or none where its member states no limit.
    pub limit: Option<usize>,
    /// Outputs every member of the category emits, each one an environment variable of an app after the name of its need.
    pub properties: &'static [&'static str],
}

/// What each category states:
/// - A share sits on an instance of its category's default member, and a queue's on the environment's PostgreSQL instance
/// - PostgreSQL cuts an identifier past `MAX_IDENTIFIER_LENGTH` bytes, so a database's owner text stops short of it by `_owner`, leaving its migrator
///   `<owner>_owner` whole (decision 327), a bucket's name holds 63 characters at most (decision 273), and pgmq refuses a queue name past 47
///   (decision 111), where the login role of each request of a queue, spelled from its own owner text, holds 63 (decisions 273 and 282)
/// - Each category gives the vocabulary of DESIGN 05 and decision 333: a queue and a stream their store, URL, and name
#[must_use]
pub const fn interface(category: Category) -> Interface {
    const DATABASE: &[&str] = &["HOST", "PORT", "USER", "PASSWORD", "DATABASE", "URL", "POOL_URL"];
    const BUCKET: &[&str] = &["ENDPOINT", "REGION", "BUCKET", "ACCESS_KEY_ID", "SECRET_ACCESS_KEY"];
    const CACHE: &[&str] = &["HOST", "PORT", "USER", "PASSWORD", "PREFIX", "URL"];
    const QUEUE: &[&str] = &["STORE", "URL", "NAME"];
    let (instance, limit, properties) = match category {
        Category::RelationalDatabase => ((category, Member::Postgres), Some(MAX_IDENTIFIER_LENGTH - "_owner".len()), DATABASE),
        Category::ObjectStorage => ((category, Member::Seaweedfs), Some(63), BUCKET),
        Category::Cache => ((category, Member::Valkey), None, CACHE),
        Category::KeyValue => ((Category::Stream, Member::Valkey), None, CACHE),
        Category::Queue => ((Category::RelationalDatabase, Member::Postgres), Some(47), QUEUE),
        Category::Stream => ((category, Member::Valkey), None, QUEUE),
    };
    Interface { instance, limit, properties }
}

/// The image a member's instance runs, by digest, as its pin file states it: one pin per product, so Valkey's serves a cache and a stream alike.
#[must_use]
pub const fn image(member: Member) -> &'static str {
    match member {
        Member::Postgres => include_str!("postgres.pin"),
        Member::Valkey => include_str!("valkey.pin"),
        Member::Seaweedfs => include_str!("seaweedfs.pin"),
        Member::Rustfs => include_str!("rustfs.pin"),
    }
    .trim_ascii_end()
}

/// The major a member's instance holds, the first number of its pin's tag, and the one major a writer's `major` names until the catalog keeps an
/// image of an older one (decision 174 and DESIGN 06.7).
///
/// # Errors
/// The text where the pin's tag opens with no whole number.
pub fn major(member: Member) -> Result<NonZero<u16>, ParseIntError> {
    let pin = image(member);
    let reference = pin.split_once('@').map_or(pin, |(reference, _)| reference);
    let tag = reference.rsplit_once(':').map_or(reference, |(_, tag)| tag);
    tag.split_once('.').map_or(tag, |(major, _)| major).parse()
}

/// Extensions no database of the member's image creates, each refused at planning by name (DESIGN 06.6 and decision 364).
///
/// `timescaledb` and `pg_search` install on no PostgreSQL 19, and `pg_cron` enters no image (decision 319).
pub const UNINSTALLABLE: [&str; 3] = ["timescaledb", "pg_search", "pg_cron"];

/// Longest identifier PostgreSQL keeps, in bytes, past which it cuts a name in silence: the longest owner text of a named queue's request, whose
/// login role takes that text (decisions 273 and 282).
pub const MAX_IDENTIFIER_LENGTH: usize = 63;

/// What the store keeps for one instance and its containers read (decisions 286 and 455).
#[derive(Debug)]
pub struct Secrets {
    /// Password of the instance's superuser or admin user.
    pub password: String,
    /// Key id of SeaweedFS's admin identity.
    pub access_key_id: String,
    /// Secret of SeaweedFS's admin identity.
    pub secret_access_key: String,
    /// SeaweedFS's key-encryption key, 32 bytes as 64 hex digits.
    pub sse_key: String,
}

/// The containers one instance of a member's `machine` form runs: its server, and `PgBouncer` beside PostgreSQL (decision 269).
#[derive(Debug)]
pub struct Machine {
    pub server: Container,
    pub pooler: Option<Container>,
}

/// A container of an instance on its member's image, as its create body states it.
#[derive(Debug)]
pub struct Container {
    /// Arguments its image's entrypoint runs.
    pub command: Command,
    /// Each variable its image reads, with its value.
    pub env: BTreeMap<String, String>,
    /// User it runs as, where none keeps its image's own.
    pub user: Option<&'static str>,
    /// Port it listens on in its network.
    pub port: NonZero<u16>,
    /// Path its kept volume mounts at.
    pub volume: Option<&'static str>,
    /// When it is ready.
    pub ready: Ready,
    /// Files put into it once created and before its first start (decision 452).
    pub uploads: Vec<Upload>,
}

/// A file put into a created container before its first start, owned by its image's user (decision 452).
#[derive(Debug)]
pub struct Upload {
    pub path: &'static str,
    pub uid: u32,
    pub gid: u32,
    pub bytes: Vec<u8>,
}

/// The containers of the instance `instance` of a member in a category, under its secrets.
///
/// None where no instance of that member in that category runs containers of its own: a key-value or a queue share sits on another category's
/// instance (decisions 109 and 484), and `RustFS` states no `machine` form yet. Each image's user that owns an uploaded file is uid and gid 999:
/// `postgres` (docker-library/postgres `19/trixie/Dockerfile:11-13`) and `valkey` (valkey-container `9.2/debian/Dockerfile:92-93`).
#[must_use]
pub fn machine(category: Category, member: Member, instance: &Name, secrets: &Secrets) -> Option<Machine> {
    const POSTGRES: NonZero<u16> = NonZero::new(5432).unwrap();
    const PGBOUNCER: NonZero<u16> = NonZero::new(6432).unwrap();
    const S3: NonZero<u16> = NonZero::new(8333).unwrap();
    const ACL: &str = "/data/users.acl";
    const INI: &str = "/etc/pgbouncer/pgbouncer.ini";
    const USERLIST: &str = "/etc/pgbouncer/userlist.txt";
    let command = |program: &str, arguments: &[&str]| -> Command { NEVec::from((program.to_owned(), arguments.iter().map(|argument| (*argument).to_owned()).collect())) };
    // Valkey's container serves a cache and a stream alike under the settings of each (decisions 260, 262 to 264, and 493).
    let valkey = |settings: &[&str]| Machine {
        server: Container {
            command: command("valkey-server", &[&["--aclfile", ACL, "--dir", "/data"], settings].concat()),
            env: BTreeMap::from([("VALKEYCLI_AUTH".to_owned(), secrets.password.clone())]),
            user: None,
            port: const { NonZero::new(6379).unwrap() },
            volume: Some("/data"),
            ready: Ready::Exec(ExecProbe { exec: command("valkey-cli", &["-e", "ping"]), .. }),
            uploads: vec![Upload { path: ACL, uid: 999, gid: 999, bytes: format!("user default on #{} ~* &* +@all\n", hex::encode(Sha256::digest(&secrets.password))).into_bytes() }],
        },
        pooler: None,
    };
    match (category, member) {
        // The image's `postgres` under decision 268's settings and 19.0's own for the rest (decision 453), ready by `pg_isready` (decision 259), and
        // `PgBouncer` as `postgres`, since it refuses root and the image's entrypoint runs any command but `postgres` as root, over its two files
        // (decisions 269 and 494).
        (Category::RelationalDatabase, Member::Postgres) => Some(Machine {
            server: Container {
                command: command(
                    "postgres",
                    &[
                        "-c",
                        "shared_preload_libraries=pg_stat_statements,auto_explain,pg_partman_bgw,pg_textsearch",
                        "-c",
                        "auto_explain.log_min_duration=1s",
                        "-c",
                        "pg_partman_bgw.dbname=queue",
                        "-c",
                        "pg_partman_bgw.role=postgres",
                        "-c",
                        "pg_partman_bgw.interval=3600",
                    ],
                ),
                env: BTreeMap::from([("POSTGRES_PASSWORD".to_owned(), secrets.password.clone())]),
                user: None,
                port: POSTGRES,
                volume: Some("/var/lib/postgresql"),
                ready: Ready::Exec(ExecProbe { exec: command("pg_isready", &["--host=127.0.0.1", &format!("--port={POSTGRES}")]), .. }),
                uploads: Vec::new(),
            },
            pooler: Some(Container {
                command: command("pgbouncer", &[INI]),
                env: BTreeMap::new(),
                user: Some("postgres"),
                port: PGBOUNCER,
                volume: None,
                ready: Ready::Tcp(TcpProbe { tcp: PGBOUNCER, .. }),
                uploads: vec![
                    Upload {
                        path: INI,
                        uid: 999,
                        gid: 999,
                        bytes: format!(
                            "[databases]
* = host={instance} port={POSTGRES}

[pgbouncer]
listen_addr = *
auth_type = scram-sha-256
auth_file = {USERLIST}
auth_user = postgres
pool_mode = transaction
ignore_startup_parameters = extra_float_digits
"
                        )
                        .into_bytes(),
                    },
                    Upload { path: USERLIST, uid: 999, gid: 999, bytes: format!("\"postgres\" \"{}\"\n", secrets.password).into_bytes() },
                ],
            }),
        }),
        (Category::Cache, Member::Valkey) => Some(valkey(&["--maxmemory", "512mb", "--maxmemory-policy", "allkeys-lru", "--save", "", "--appendonly", "no"])),
        (Category::Stream, Member::Valkey) => Some(valkey(&["--appendonly", "yes", "--appendfsync", "everysec", "--maxmemory-policy", "noeviction", "--maxmemory", "1gb", "--save", ""])),
        // One node serving S3 under decision 265's flags through its image entrypoint's own `server` case, which runs `weed` before a first word it
        // holds no case for (SeaweedFS 4.55 `docker/entrypoint.sh:116-122`, `:152-153`), its admin identity and key-encryption key from its
        // variables (decision 266), ready once its S3 port's `/healthz` answers (decision 261).
        (Category::ObjectStorage, Member::Seaweedfs) => {
            #[expect(clippy::expect_used, reason = "`/healthz` opens with `/` and holds no whitespace or control character, all `HttpPath` refuses")]
            let healthz = HttpPath::try_new("/healthz").expect("a path");
            Some(Machine {
                server: Container {
                    command: command(
                        "server",
                        &[
                            "-dir=/data",
                            "-ip=127.0.0.1",
                            "-ip.bind=0.0.0.0",
                            "-s3",
                            &format!("-s3.port={S3}"),
                            "-volume.max=0",
                            "-volume.preStopSeconds=1",
                            "-master.volumeSizeLimitMB=1024",
                            "-master.telemetry=false",
                            "-s3.autoCreateBucket=false",
                            "-s3.iam.readOnly=false",
                        ],
                    ),
                    env: BTreeMap::from([
                        ("AWS_ACCESS_KEY_ID".to_owned(), secrets.access_key_id.clone()),
                        ("AWS_SECRET_ACCESS_KEY".to_owned(), secrets.secret_access_key.clone()),
                        ("WEED_S3_SSE_KEK".to_owned(), secrets.sse_key.clone()),
                    ]),
                    user: None,
                    port: S3,
                    volume: Some("/data"),
                    ready: Ready::Http(HttpProbe { http: Http { port: Some(S3), path: healthz }, .. }),
                    uploads: Vec::new(),
                },
                pooler: None,
            })
        }
        (
            Category::RelationalDatabase | Category::ObjectStorage | Category::Cache | Category::KeyValue | Category::Queue | Category::Stream,
            Member::Postgres | Member::Valkey | Member::Seaweedfs | Member::Rustfs,
        ) => None,
    }
}
