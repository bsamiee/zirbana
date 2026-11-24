//! Each member's `machine` form as data (slice S3 of `docs/research/phase-06-plan.md`): the command, variables, user, port, volume, `ready`,
//! stop, and uploaded files of every container a development part runs, PostgreSQL with its PgBouncer, Valkey as a cache and as a stream, and
//! SeaweedFS, so one function of S5 turns a resolved instance into each container's create body.
//!
//! Interface these tests are written against, in `zirbana_catalog`, the smallest decisions [259] to [269] and [452] imply:
//! - `machine(category: Category, member: Member, instance: &Name, secrets: &Secrets) -> Machine`: the containers of one instance of a member in
//!   one category, `instance` its name of decision [270], which is the network alias of its server (decision [213])
//! - `Secrets { password: String, access_key_id: String, secret_access_key: String, sse_key: String, users: BTreeMap<String, String> }`: what the
//!   store keeps for one instance (decision [455]), each value 32 letters and digits (decision [286]), `users` each share's spelling with its password
//! - `Machine { server: Container, pooler: Option<Container> }`: PgBouncer beside PostgreSQL alone (decision [269])
//! - `Container { command: Command, environment: BTreeMap<String, String>, user: Option<String>, port: NonZero<u16>, volume: Option<&'static str>,
//!   ready: Ready, stop: Stop, uploads: Vec<Upload> }`, `Command`, `Ready`, and `Stop` of `zirbana_types`, `user` none keeping the image's own
//! - `Upload { path: String, uid: u32, gid: u32, mode: u32, bytes: Vec<u8> }`: one file put into the created, unstarted container (decision [452])
//!
//! Places the landed catalog's shape decides a test's form, each kept to one helper or one line:
//! - `secrets` builds `Secrets`, which the store of S4 may own instead, and may narrow per member, `users` leaving where gap [G2] takes option (a)
//! - `argv` reads `command` by reference, `variables` reads `environment` as pairs, and `upload` reads `path` by `&*`
//! - `Machine` may carry PgBouncer as a list of named containers in place of `pooler`, its name suffix `-pgbouncer` of decision [460] then data
//! - `Instance` of the resolver may carry `ready` and `stop` from these records (plan section 06.1 [01]), which S5 then reads in place of a call
//! - No image is read here: every container of the PostgreSQL member runs `sha256:<platform manifest digest>` of S1's pin (decision [482]), which
//!   S1's and S5's suites hold, and PgBouncer runs that same image since `pooler` belongs to the member's one record
//!
//! Gaps a decision leaves open, each a constant below set to `None` until the front agent writes the chosen literal:
//! - [G1] `PGBOUNCER_INI`, `PGBOUNCER_AUTH`: the whole bytes of PgBouncer's two files (decision [269] states four settings of eight a file needs)
//! - [G2] `ACL_WITH_SHARES`: whether the ACL file holds each share user (decisions [262], [279], [280])
//! - [G3] `SEAWEEDFS_HEAD`: the command's first words, where decision [265] writes `weed server` and the image's entrypoint takes `server`
//! - [G4] `SSE_VARIABLE`: the variable of SeaweedFS's SSE key, where decision [266] names `WEED_S3_SSE_KEK` and 4.55 reads that as 64 hex digits
//!
//! Left open, and tested nowhere here: PgBouncer's stop signal (the image's `SIGINT`, PgBouncer's safe shutdown, or `TERM`), a `machine` form
//! of RustFS, which decision [28] keeps a member with no slice reading it, and which refusal, if any, a member with no `machine` form gives.

use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::{prop_assert, prop_assert_eq, prop_assert_ne, proptest};
use rstest::rstest;
use zirbana_catalog::{Category, Container, Machine, Member, Secrets, Upload, machine};
use zirbana_types::{Keep, Name, Ready, Stop};

/// The instance's generated password, 32 letters and digits (decision [286]).
const PASSWORD: &str = "k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0";

/// SHA-256 of `PASSWORD` in lowercase hex, by hand: `printf '%s' 'k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0' | shasum -a 256`.
const PASSWORD_SHA: &str = "9f0a4b7e543c9cafd85b719bf7a989310a2902053ea6c7fcdad4600143cabede";

/// SeaweedFS's admin key and secret and its SSE key, each 32 letters and digits (decisions [266] and [286]).
const ACCESS_KEY_ID: &str = "AK7m2Qx9Zr4Vt1Lp8Wc3Nb6Hd5Fs0Gy";
const SECRET_ACCESS_KEY: &str = "Sk1n6Bm3Vc8Xz0Lk5Jh2Gf7Dd4Sa9Qw";
const SSE_KEY: &str = "Ek4r9Tq2Wy7Ui1Op6As3Df8Gh5Jk0Lz";

/// Two share users of a Valkey instance, by spelling, with their passwords: `printf '%s' '<password>' | shasum -a 256` gives
/// `a71636bc494d35a2f9a3ca1f199aa96a054c660a60b7b6464485fdaaf2f956f6` for `alpha`'s and `f9079991bef1e78dbf138f36306181124c3666d32f294623d5c2cc4781cca783` for `beta`'s.
const USERS: [(&str, &str); 2] = [("alpha", "p5Wn0Bv8Lk2Jd7Hs4Gf1Qz9Xc6Mr3Ty"), ("beta", "e2Ty7Uk4Oi9Lp1Mn6Bv3Cx8Za5Sd0Fg")];

/// Decision [262]'s default user under `PASSWORD`.
const DEFAULT_USER: &str = "user default on #9f0a4b7e543c9cafd85b719bf7a989310a2902053ea6c7fcdad4600143cabede ~* &* +@all";

/// The instance's name, not a derived one of decision [270], so a server alias written as `postgres` by hand is caught.
const INSTANCE: &str = "main";

/// Uid and gid of `postgres` in the member's base image: `groupadd -r postgres --gid=999`, `useradd -r -g postgres --uid=999`
/// (docker-library/postgres `19/trixie/Dockerfile:11-13`).
const POSTGRES_USER: (u32, u32) = (999, 999);

/// Uid and gid of `valkey`: `groupadd -r -g 999 valkey`, `useradd -r -g valkey -u 999 valkey` (valkey-container `9.2/debian/Dockerfile:92-93`).
const VALKEY_USER: (u32, u32) = (999, 999);

/// [G1] Whole bytes of `pgbouncer.ini` for instance `main`. Decision [269] fixes `pool_mode = transaction`, `auth_type = scram-sha-256`,
/// `auth_user = postgres`, and port 6432, and leaves open: the file's path, `listen_addr` (`*` or `0.0.0.0`, where unset accepts no TCP connection,
/// PgBouncer 1.26.1 `doc/config.md:33-41`), `[databases]` as one `* = host=main port=5432` fallback (`doc/config.md:1272`) or a line per database
/// share, `auth_file`'s path, `auth_query` left at its default (`doc/config.md:562-582`) or written, and `unix_socket_dir`, `/tmp` by default.
const PGBOUNCER_INI: Option<&str> = None;

/// [G1] Whole bytes of PgBouncer's auth file: `"postgres" "k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0"` and a newline, the password in plain text, which
/// `auth_user` needs to log in to the server (`doc/config.md:549-560`, `:1631-1665`), or a SCRAM secret, whose random salt no literal fixes.
const PGBOUNCER_AUTH: Option<&str> = None;

/// [G2] Whole bytes of a cache instance's ACL file under `USERS`, by option:
/// - (a) `DEFAULT_USER` and a newline alone, as decision [262] writes the file, each share user reaching it by `ACL SAVE` after the gate (decision [460])
/// - (b) That line, then `user alpha on #a71636bc494d35a2f9a3ca1f199aa96a054c660a60b7b6464485fdaaf2f956f6 resetkeys ~alpha:* resetchannels &alpha:* +@all -@admin -@dangerous`
///   and the same for `beta` under its digest, each with a newline, in the order the front agent states, as decision [279] writes a cache user
const ACL_WITH_SHARES: Option<&str> = None;

/// [G3] First words of SeaweedFS's command: `["weed", "server"]` as decision [265] writes it, which the image's entrypoint runs as `weed weed server`
/// (seaweedfs 4.55 `docker/entrypoint.sh:152-153`), or `["server"]`, its `server` case (`docker/entrypoint.sh:114-122`), or `weed server` under an
/// entrypoint the create body replaces.
const SEAWEEDFS_HEAD: Option<&[&str]> = None;

/// [G4] Variable of SeaweedFS's SSE key: `WEED_S3_SSE_KEK` of decision [266], which 4.55 decodes as 64 hex digits and refuses otherwise
/// (`weed/s3api/s3_sse_s3.go:486-492`), so a key of decision [286] needs 64 hex digits of its own, or `WEED_S3_SSE_KEY`, any text, from which
/// SeaweedFS derives its key (`weed/s3api/s3_sse_s3.go:305`, `:475`).
const SSE_VARIABLE: Option<&str> = None;

/// What the store keeps for one instance, under this password, with `USERS` as its share users.
fn secrets(password: &str) -> Secrets {
    Secrets {
        password: password.to_owned(),
        access_key_id: ACCESS_KEY_ID.to_owned(),
        secret_access_key: SECRET_ACCESS_KEY.to_owned(),
        sse_key: SSE_KEY.to_owned(),
        users: USERS.iter().map(|(spelling, password)| ((*spelling).to_owned(), (*password).to_owned())).collect(),
    }
}

/// The containers of instance `main` of a member in a category, under `PASSWORD`.
fn machine_of(category: Category, member: Member) -> Result<Machine, Box<dyn Error>> { Ok(machine(category, member, &Name::try_new(INSTANCE)?, &secrets(PASSWORD))) }

/// A container's command as words.
fn argv(container: &Container) -> Vec<&str> { (&container.command).into_iter().map(String::as_str).collect() }

/// A container's variables as pairs.
fn variables(container: &Container) -> BTreeMap<&str, &str> { container.environment.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect() }

/// The words after a command's first `head` words in pairs, in no order, or none where they do not pair: a flag and its value.
fn pairs<'a>(words: &[&'a str], head: usize) -> Option<BTreeSet<(&'a str, &'a str)>> {
    let (chunks, rest) = words.get(head..)?.as_chunks::<2>();
    rest.is_empty().then(|| chunks.iter().map(|[flag, value]| (*flag, *value)).collect())
}

/// The `ready` a writer states as this JSON, decoded as `keep` decodes it.
fn stated(ready: &str) -> Result<Option<Ready>, serde_json::Error> { Ok(serde_json::from_str::<Keep>(&format!(r#"{{"ready":{ready}}}"#))?.ready) }

/// The file of a container at a path ending in `name`, failing where it holds none or several.
fn upload<'a>(container: &'a Container, name: &str) -> Result<&'a Upload, String> {
    let found = container.uploads.iter().filter(|upload| upload.path.ends_with(name)).collect::<Vec<_>>();
    match found.as_slice() {
        [one] => Ok(one),
        [] | [_, _, ..] => Err(format!("{} uploads end with `{name}`", found.len())),
    }
}

/// `key = value` lines of an INI file by section and key, each trimmed, comments and blank lines left out.
fn ini(text: &str) -> BTreeMap<(String, String), String> {
    let mut section = String::new();
    let mut entries = BTreeMap::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with(';') && !line.starts_with('#')) {
        match (line.strip_prefix('[').and_then(|line| line.strip_suffix(']')), line.split_once('=')) {
            (Some(name), _) => name.trim().clone_into(&mut section),
            (None, Some((key, value))) => drop(entries.insert((section.clone(), key.trim().to_owned()), value.trim().to_owned())),
            (None, None) => drop(entries.insert((section.clone(), line.to_owned()), String::new())),
        }
    }
    entries
}

// --- [SERVER]

/// Plan gap [04.3][03] and [04]: each server listens on its image's port and keeps its data at one volume path, PostgreSQL at its image's `VOLUME`
/// (docker-library/postgres `19/trixie/Dockerfile:200`), Valkey at `--dir /data` (decision [262]), and SeaweedFS at `-dir=/data` (decision [265]).
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres, 5432, "/var/lib/postgresql")]
#[case::cache(Category::Cache, Member::Valkey, 6379, "/data")]
#[case::stream(Category::Stream, Member::Valkey, 6379, "/data")]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs, 8333, "/data")]
fn server_listens_on_its_images_port_and_keeps_its_data_at_one_volume(#[case] category: Category, #[case] member: Member, #[case] port: u16, #[case] volume: &str) -> Result<(), Box<dyn Error>> {
    let Machine { server, pooler: _ } = machine_of(category, member)?;
    assert_eq!((server.port.get(), server.volume.as_deref()), (port, Some(volume)), "{category:?} of {member:?}");
    Ok(())
}

/// Decisions [259], [260] as amended, and [261]: each server is ready by the probe its decision writes, in the writer's own form, waiting 60 seconds.
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres, r#"{"exec":["pg_isready","--host=127.0.0.1","--port=5432"]}"#)]
#[case::cache(Category::Cache, Member::Valkey, r#"{"exec":["valkey-cli","-e","ping"]}"#)]
#[case::stream(Category::Stream, Member::Valkey, r#"{"exec":["valkey-cli","-e","ping"]}"#)]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs, r#"{"http":":8333/healthz"}"#)]
fn server_is_ready_by_the_probe_its_decision_writes(#[case] category: Category, #[case] member: Member, #[case] ready: &str) -> Result<(), Box<dyn Error>> {
    assert_eq!(Some(machine_of(category, member)?.server.ready), stated(ready)?, "{category:?} of {member:?}: {ready}");
    Ok(())
}

/// Decision [378] and plan gap [04.3][09]: no server states a stop signal, so PostgreSQL keeps its image's `SIGINT` and Valkey and SeaweedFS Docker's
/// `TERM`, each within 10 seconds (DESIGN 08.2 row [05]), which SeaweedFS meets under `-volume.preStopSeconds=1` (decision [265]).
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres)]
#[case::cache(Category::Cache, Member::Valkey)]
#[case::stream(Category::Stream, Member::Valkey)]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs)]
fn server_keeps_its_images_stop_signal_within_ten_seconds(#[case] category: Category, #[case] member: Member) -> Result<(), Box<dyn Error>> {
    assert_eq!(machine_of(category, member)?.server.stop, serde_json::from_str::<Stop>("{}")?, "{category:?} of {member:?}");
    Ok(())
}

/// Decisions [267] and [269]: a server runs as its image's own user, each entrypoint dropping to it (`docker-entrypoint.sh` of postgres and
/// valkey-container, seaweedfs `docker/entrypoint.sh:10-36`), where PgBouncer alone states one.
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres)]
#[case::cache(Category::Cache, Member::Valkey)]
#[case::stream(Category::Stream, Member::Valkey)]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs)]
fn server_runs_as_its_images_own_user(#[case] category: Category, #[case] member: Member) -> Result<(), Box<dyn Error>> {
    assert_eq!(machine_of(category, member)?.server.user, None, "{category:?} of {member:?}");
    Ok(())
}

/// Decisions [260] and [268]: PostgreSQL takes its superuser's password as `POSTGRES_PASSWORD` and Valkey its admin password as `VALKEYCLI_AUTH`
/// for its probe, and neither holds another variable, the image's `POSTGRES_USER` being `postgres` already.
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres, "POSTGRES_PASSWORD")]
#[case::cache(Category::Cache, Member::Valkey, "VALKEYCLI_AUTH")]
#[case::stream(Category::Stream, Member::Valkey, "VALKEYCLI_AUTH")]
fn server_holds_its_password_in_the_one_variable_its_decision_names(#[case] category: Category, #[case] member: Member, #[case] name: &str) -> Result<(), Box<dyn Error>> {
    let server = machine_of(category, member)?.server;
    assert_eq!(variables(&server), BTreeMap::from([(name, PASSWORD)]), "{category:?} of {member:?}");
    Ok(())
}

/// Decision [266] with gap [G4]: SeaweedFS takes its admin key as `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` and its SSE key, and no other variable.
#[test]
fn seaweedfs_holds_its_admin_key_and_its_sse_key() -> Result<(), Box<dyn Error>> {
    let sse = SSE_VARIABLE.ok_or("gap [G4] is open: the front agent writes the variable of SeaweedFS's SSE key")?;
    let want = BTreeMap::from([("AWS_ACCESS_KEY_ID", ACCESS_KEY_ID), ("AWS_SECRET_ACCESS_KEY", SECRET_ACCESS_KEY), (sse, SSE_KEY)]);
    assert_eq!(variables(&machine_of(Category::ObjectStorage, Member::Seaweedfs)?.server), want);
    Ok(())
}

// --- [COMMANDS]

/// Decisions [268], [444], and [453]: PostgreSQL runs its image's `postgres` with each setting as `-c`, the form of the image's documentation, since
/// decision [452] uploads it no file: four preloads in this order, slow plans logged past `1s`, pg_partman's worker on database `queue` as role
/// `postgres` every 3600 seconds (pg_partman 5.5.1 `README.md`, `pg_partman_bgw.dbname`, `.role`, `.interval`), and no memory setting.
#[test]
fn postgres_runs_its_images_server_with_the_settings_of_decision_268_alone() -> Result<(), Box<dyn Error>> {
    let server = machine_of(Category::RelationalDatabase, Member::Postgres)?.server;
    let words = argv(&server);
    let want = BTreeSet::from([
        ("-c", "shared_preload_libraries=pg_stat_statements,auto_explain,pg_partman_bgw,pg_textsearch"),
        ("-c", "auto_explain.log_min_duration=1s"),
        ("-c", "pg_partman_bgw.dbname=queue"),
        ("-c", "pg_partman_bgw.role=postgres"),
        ("-c", "pg_partman_bgw.interval=3600"),
    ]);
    assert_eq!((words.first().copied(), pairs(&words, 1)), (Some("postgres"), Some(want)), "{words:?}");
    Ok(())
}

/// Decisions [262], [263], and [264]: Valkey runs `valkey-server` with its ACL file and folder on `/data`, a cache bounded at 512 MB evicting any key
/// with no snapshot and no append-only file, and a stream bounded at 1 GB evicting nothing, appending each second, with no snapshot.
#[rstest]
#[case::cache(Category::Cache, &[("--maxmemory", "512mb"), ("--maxmemory-policy", "allkeys-lru"), ("--save", ""), ("--appendonly", "no")])]
#[case::stream(Category::Stream, &[("--appendonly", "yes"), ("--appendfsync", "everysec"), ("--maxmemory-policy", "noeviction"), ("--maxmemory", "1gb"), ("--save", "")])]
fn valkey_runs_the_settings_of_its_category(#[case] category: Category, #[case] settings: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let server = machine_of(category, Member::Valkey)?.server;
    let words = argv(&server);
    let want = [("--aclfile", "/data/users.acl"), ("--dir", "/data")].into_iter().chain(settings.iter().copied()).collect::<BTreeSet<_>>();
    assert_eq!((words.first().copied(), pairs(&words, 1)), (Some("valkey-server"), Some(want)), "{category:?}: {words:?}");
    Ok(())
}

/// Decisions [263], [264], and [267]: a cache instance and a stream instance run one image with one probe, port, folder, user, and file, and differ
/// in their settings alone.
#[test]
fn cache_and_stream_instances_differ_in_their_settings_alone() -> Result<(), Box<dyn Error>> {
    /// What a category does not decide of a Valkey server.
    fn fixed(server: &Container) -> (u16, Option<&str>, &Ready, Stop, Option<&str>, BTreeMap<&str, &str>, Vec<(&str, &[u8])>) {
        let uploads = server.uploads.iter().map(|upload| (&*upload.path, upload.bytes.as_slice())).collect();
        (server.port.get(), server.volume.as_deref(), &server.ready, server.stop, server.user.as_deref(), variables(server), uploads)
    }
    let (cache, stream) = (machine_of(Category::Cache, Member::Valkey)?.server, machine_of(Category::Stream, Member::Valkey)?.server);
    assert_eq!(fixed(&cache), fixed(&stream), "what a category does not decide");
    assert_ne!(argv(&cache), argv(&stream), "the settings of decisions 263 and 264");
    Ok(())
}

/// Decisions [265] and [454] as amended, with gap [G3]: SeaweedFS runs one node serving S3 on 8333 with these flags and no other, `-s3.allowedOrigins`
/// keeping its `*` and `-metricsPort` its 0 by their absence.
#[test]
fn seaweedfs_runs_one_node_with_the_flags_of_decision_265_alone() -> Result<(), Box<dyn Error>> {
    let head = SEAWEEDFS_HEAD.ok_or("gap [G3] is open: the front agent writes the first words of SeaweedFS's command")?;
    let server = machine_of(Category::ObjectStorage, Member::Seaweedfs)?.server;
    let words = argv(&server);
    let want = BTreeSet::from([
        "-dir=/data",
        "-ip=127.0.0.1",
        "-ip.bind=0.0.0.0",
        "-s3",
        "-s3.port=8333",
        "-volume.max=0",
        "-volume.preStopSeconds=1",
        "-master.volumeSizeLimitMB=1024",
        "-master.telemetry=false",
        "-s3.autoCreateBucket=false",
        "-s3.iam.readOnly=false",
    ]);
    let (first, flags) = words.split_at(head.len().min(words.len()));
    assert_eq!((first, flags.iter().copied().collect::<BTreeSet<_>>(), flags.len()), (head, want, 11), "{words:?}");
    Ok(())
}

// --- [FILES]

/// Decision [452]: files are uploaded for Valkey's ACL file and PgBouncer's two alone, so no other server receives one.
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres, 0)]
#[case::cache(Category::Cache, Member::Valkey, 1)]
#[case::stream(Category::Stream, Member::Valkey, 1)]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs, 0)]
fn server_receives_the_files_decision_452_names_and_no_other(#[case] category: Category, #[case] member: Member, #[case] count: usize) -> Result<(), Box<dyn Error>> {
    assert_eq!(machine_of(category, member)?.server.uploads.len(), count, "{category:?} of {member:?}");
    Ok(())
}

/// Decisions [262] and [452]: Valkey's ACL file sits at `/data/users.acl`, owned by the image's `valkey` at mode 0600, holding the default user under
/// the SHA-256 of the instance's password and no share, its one line ended by a newline or not, since Valkey reads either.
#[rstest]
fn valkey_acl_file_holds_the_default_user_under_the_digest_of_its_password(#[values(Category::Cache, Category::Stream)] category: Category) -> Result<(), Box<dyn Error>> {
    let server = machine(category, Member::Valkey, &Name::try_new(INSTANCE)?, &Secrets { users: BTreeMap::new(), ..secrets(PASSWORD) }).server;
    let acl = upload(&server, "users.acl")?;
    let text = String::from_utf8(acl.bytes.clone())?;
    assert_eq!((&*acl.path, (acl.uid, acl.gid), acl.mode), ("/data/users.acl", VALKEY_USER, 0o600), "{category:?}");
    assert!(text == DEFAULT_USER || text == format!("{DEFAULT_USER}\n"), "{category:?}: {text:?}");
    assert!(text.contains(PASSWORD_SHA) && !text.contains(PASSWORD), "{category:?}: the digest stands for the password");
    Ok(())
}

/// Gap [G2] over decisions [262] and [279]: the ACL file a cache instance holding two share users receives.
#[test]
fn valkey_acl_file_of_an_instance_holding_shares() -> Result<(), Box<dyn Error>> {
    let want = ACL_WITH_SHARES.ok_or("gap [G2] is open: the front agent writes whether the ACL file holds each share user")?;
    let server = machine_of(Category::Cache, Member::Valkey)?.server;
    assert_eq!(String::from_utf8(upload(&server, "users.acl")?.bytes.clone())?, want);
    Ok(())
}

// --- [PGBOUNCER]

/// Decision [269]: PostgreSQL alone runs PgBouncer beside its server.
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres, true)]
#[case::cache(Category::Cache, Member::Valkey, false)]
#[case::stream(Category::Stream, Member::Valkey, false)]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs, false)]
fn postgres_alone_runs_a_pooler(#[case] category: Category, #[case] member: Member, #[case] pooled: bool) -> Result<(), Box<dyn Error>> {
    assert_eq!(machine_of(category, member)?.pooler.is_some(), pooled, "{category:?} of {member:?}");
    Ok(())
}

/// Decisions [269] and [452]: PgBouncer runs as user `postgres`, since it refuses root, on 6432, ready once that port accepts, with no volume and no
/// variable, its configuration reaching it in its two files.
#[test]
fn pgbouncer_runs_as_postgres_on_6432_with_no_volume_and_no_variable() -> Result<(), Box<dyn Error>> {
    let pooler = machine_of(Category::RelationalDatabase, Member::Postgres)?.pooler.ok_or("no PgBouncer")?;
    assert_eq!((pooler.user.as_deref(), pooler.port.get(), pooler.volume.as_deref(), variables(&pooler)), (Some("postgres"), 6432, None, BTreeMap::new()));
    assert_eq!(Some(pooler.ready), stated(r#"{"tcp":6432}"#)?, "decision 269's `{{ tcp: 6432 }}`");
    Ok(())
}

/// Decisions [269] and [452]: PgBouncer runs `pgbouncer` over its uploaded `pgbouncer.ini`, whose `auth_file` names its other upload, and both files
/// are owned by the image's `postgres` at mode 0600.
#[test]
fn pgbouncer_reads_its_two_uploaded_files_owned_by_postgres() -> Result<(), Box<dyn Error>> {
    let pooler = machine_of(Category::RelationalDatabase, Member::Postgres)?.pooler.ok_or("no PgBouncer")?;
    let config = upload(&pooler, "pgbouncer.ini")?;
    let entries = ini(&String::from_utf8(config.bytes.clone())?);
    let auth = entries.get(&("pgbouncer".to_owned(), "auth_file".to_owned())).ok_or("no `auth_file`")?;
    assert_eq!(argv(&pooler), ["pgbouncer", &*config.path], "the command reads the uploaded file");
    let held = pooler.uploads.iter().map(|upload| (&*upload.path, (upload.uid, upload.gid), upload.mode)).collect::<BTreeSet<_>>();
    assert_eq!(held, BTreeSet::from([(&*config.path, POSTGRES_USER, 0o600), (auth.as_str(), POSTGRES_USER, 0o600)]));
    Ok(())
}

/// Decision [269]: `pgbouncer.ini` pools by transaction, takes SCRAM, looks a client up as `postgres`, and listens on the container's network, where
/// an unset `listen_addr` accepts no TCP connection (PgBouncer 1.26.1 `doc/config.md:33-41`).
#[test]
fn pgbouncer_ini_pools_by_transaction_under_scram_as_postgres() -> Result<(), Box<dyn Error>> {
    let pooler = machine_of(Category::RelationalDatabase, Member::Postgres)?.pooler.ok_or("no PgBouncer")?;
    let entries = ini(&String::from_utf8(upload(&pooler, "pgbouncer.ini")?.bytes.clone())?);
    let setting = |key: &str| entries.get(&("pgbouncer".to_owned(), key.to_owned())).map(String::as_str);
    assert_eq!((setting("pool_mode"), setting("auth_type"), setting("auth_user")), (Some("transaction"), Some("scram-sha-256"), Some("postgres")), "{entries:?}");
    assert!(matches!(setting("listen_addr"), Some("*" | "0.0.0.0")), "{entries:?}");
    Ok(())
}

/// Decisions [213] and [269]: each database PgBouncer serves is routed to its server at the instance's network alias and port 5432.
#[test]
fn pgbouncer_routes_every_database_to_its_server_at_its_alias() -> Result<(), Box<dyn Error>> {
    let pooler = machine_of(Category::RelationalDatabase, Member::Postgres)?.pooler.ok_or("no PgBouncer")?;
    let entries = ini(&String::from_utf8(upload(&pooler, "pgbouncer.ini")?.bytes.clone())?);
    let routes = entries.iter().filter(|((section, _), _)| section == "databases").map(|(_, value)| value.split_whitespace().collect::<BTreeSet<_>>()).collect::<Vec<_>>();
    assert!(!routes.is_empty(), "no database is routed: {entries:?}");
    assert!(routes.iter().all(|route| route.contains("host=main") && route.contains("port=5432")), "{routes:?}");
    Ok(())
}

/// Gap [G1] over decision [269]: the whole bytes of PgBouncer's two files.
#[test]
fn pgbouncer_files_hold_exactly_their_chosen_bytes() -> Result<(), Box<dyn Error>> {
    let (config, auth) = PGBOUNCER_INI.zip(PGBOUNCER_AUTH).ok_or("gap [G1] is open: the front agent writes both files of PgBouncer")?;
    let pooler = machine_of(Category::RelationalDatabase, Member::Postgres)?.pooler.ok_or("no PgBouncer")?;
    let written = upload(&pooler, "pgbouncer.ini")?;
    let other = pooler.uploads.iter().find(|upload| upload.path != written.path).ok_or("no auth file")?;
    assert_eq!((String::from_utf8(written.bytes.clone())?, String::from_utf8(other.bytes.clone())?), (config.to_owned(), auth.to_owned()));
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// Decisions [260], [262], and [268]: for every generated password, PostgreSQL and Valkey hold it verbatim in their one variable, Valkey's ACL file
    /// holds its 64 hex digits and never the password, and two passwords one letter apart give two ACL files.
    #[test]
    fn every_password_reaches_its_variable_verbatim_and_its_acl_file_as_a_digest(stem in "[A-Za-z0-9]{31}") {
        let (password, other) = (format!("{stem}a"), format!("{stem}b"));
        let name = Name::try_new(INSTANCE)?;
        let shareless = |password: &str| Secrets { users: BTreeMap::new(), ..secrets(password) };
        let acl = |password: &str| machine(Category::Cache, Member::Valkey, &name, &shareless(password)).server.uploads.into_iter().map(|upload| upload.bytes).collect::<Vec<_>>();
        let postgres = machine(Category::RelationalDatabase, Member::Postgres, &name, &secrets(&password)).server;
        let valkey = machine(Category::Cache, Member::Valkey, &name, &secrets(&password)).server;
        prop_assert_eq!(variables(&postgres).get("POSTGRES_PASSWORD").copied(), Some(password.as_str()));
        prop_assert_eq!(variables(&valkey).get("VALKEYCLI_AUTH").copied(), Some(password.as_str()));
        let [file] = <[Vec<u8>; 1]>::try_from(acl(&password)).map_err(|files| proptest::test_runner::TestCaseError::fail(format!("{} ACL files", files.len())))?;
        let text = String::from_utf8(file)?;
        let digest = text.trim_end().strip_prefix("user default on #").and_then(|rest| rest.strip_suffix(" ~* &* +@all")).unwrap_or_default();
        prop_assert!(digest.len() == 64 && digest.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')), "{}", text);
        prop_assert!(!text.contains(&password), "{}", text);
        prop_assert_ne!(acl(&password), acl(&other));
    }
}
