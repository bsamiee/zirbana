//! Each member's `machine` form as data (slice S3 of `docs/research/phase-06-plan.md`): the command, variables, user, port, volume, `ready`, and
//! uploaded files of every container a development part runs, PostgreSQL with its `PgBouncer`, Valkey as a cache and as a stream, and SeaweedFS,
//! so one function turns an instance and the secrets the store kept for it into each container's create body, which prints none of them.
//!
//! Expected values are literals of decisions 259 to 269, 452, 453, 493, and 494 of `DESIGN.md` section 16 as amended on 2026-11-24, and of each
//! member's own source at its pinned release, cited where a test reads it. No container runs here.

use core::str::Utf8Error;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::{prop_assert, prop_assert_eq, prop_assert_ne, proptest};
use rstest::rstest;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::{Category, Machine, Member, Server, machine, secrets};
use zirbana_types::{Generated, Keep, Name, Ready, Refusal};

/// The instance's generated password, 32 letters and digits (decision 286).
const PASSWORD: &str = "k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0";

/// The instance's name, not a derived one of decision 270, so a server alias written as `postgres` by hand is caught.
const INSTANCE: &str = "main";

/// What fails a case before its assertions run.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Ready(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Text(#[from] Utf8Error),
    #[error("the catalog states no `machine` form of this member in this category")]
    Unformed,
    #[error("PostgreSQL runs no `PgBouncer`")]
    Unpooled,
}

/// What a test returns: nothing, or the first fault of its own arrangement.
type Outcome = Result<(), Failure>;

/// What the store keeps for one instance under this password: a secret of every word, each of its own text.
fn kept(password: &str) -> BTreeMap<Generated, SecretString> {
    /// SeaweedFS's admin key and secret, each 32 letters and digits, and its key-encryption key, 32 bytes as 64 hex digits (decisions 266 and 286).
    const SEAWEEDFS: [(Generated, &str); 3] = [
        (Generated::AccessKeyId, "AK7m2Qx9Zr4Vt1Lp8Wc3Nb6Hd5Fs0Gy"),
        (Generated::SecretAccessKey, "Sk1n6Bm3Vc8Xz0Lk5Jh2Gf7Dd4Sa9Qw"),
        (Generated::KeyEncryptionKey, "3f9a0c47e1b25d86a4c0f17e93b2d58c6e0a1f4b7c29d83e5f60a7b1c4d92e08"),
    ];
    iter::chain([(Generated::Password, password)], SEAWEEDFS).map(|(secret, text)| (secret, text.into())).collect()
}

/// The containers of instance `main` of a member in a category, under this password.
fn machine_of(category: Category, member: Member, password: &str) -> Result<Machine, Failure> { machine(category, member, &Name::try_new(INSTANCE)?, &kept(password)).ok_or(Failure::Unformed) }

/// A container's command as words.
fn argv(server: &Server) -> Vec<&str> { server.command.iter().map(String::as_str).collect() }

/// A container's variables as pairs.
fn variables(server: &Server) -> BTreeMap<&str, &str> { server.env.iter().map(|(name, value)| (*name, value.expose_secret())).collect() }

/// The words after a command's first `head` words in pairs, in no order, or none where they do not pair: a flag and its value.
fn pairs<'words>(words: &[&'words str], head: usize) -> Option<BTreeSet<(&'words str, &'words str)>> {
    let (chunks, rest) = words.get(head..)?.as_chunks::<2>();
    rest.is_empty().then(|| chunks.iter().map(|[flag, value]| (*flag, *value)).collect())
}

/// The `ready` a writer states as this JSON, decoded as `keep` decodes it.
fn stated(ready: &str) -> Result<Option<Ready>, Failure> { Ok(serde_path_to_error::deserialize::<_, Keep>(&mut serde_json::Deserializer::from_str(&format!(r#"{{"ready":{ready}}}"#)))?.ready) }

/// Each file a container receives, by its path, with its owner and its text.
fn files(server: &Server) -> Result<BTreeSet<(&str, (u32, u32), &str)>, Utf8Error> {
    server.uploads.iter().map(|upload| Ok((upload.path, (upload.uid, upload.gid), core::str::from_utf8(upload.bytes.expose_secret())?))).collect()
}

// --- [SERVER]

/// Valkey's ACL file at `/data/users.acl`, owned by the image's `valkey`, `groupadd -r -g 999 valkey`, `useradd -r -g valkey -u 999 valkey`
/// (valkey-container `9.2/debian/Dockerfile:92-93`), holding the default user alone under the SHA-256 of `PASSWORD`, by hand
/// `printf '%s' 'k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0' | shasum -a 256`, its line ended by a newline (decisions 262, 452, and 493).
const ACL: &[(&str, (u32, u32), &str)] = &[("/data/users.acl", (999, 999), "user default on #9f0a4b7e543c9cafd85b719bf7a989310a2902053ea6c7fcdad4600143cabede ~* &* +@all\n")];

/// Valkey's probe, decision 261.
const PING: &str = r#"{"exec":["valkey-cli","-e","ping"]}"#;

/// Each form's server, as the decisions of its member state it:
/// - It listens on its image's port and keeps its data at one volume path, PostgreSQL at its image's `VOLUME` (docker-library/postgres
///   `19/trixie/Dockerfile:200`), Valkey at `--dir /data` (decision 262), and SeaweedFS at `-dir=/data` (decision 265), plan gap 04.3 rows 03 and 04
/// - It is ready by the probe its decision writes, in the writer's own form, waiting 60 seconds (decisions 259, 260 as amended, and 261)
/// - It runs as its image's own user, each entrypoint dropping to it (`docker-entrypoint.sh` of postgres and valkey-container, SeaweedFS 4.55
///   `docker/entrypoint.sh:10-36`), where `PgBouncer` alone states one (decisions 267 and 269)
/// - Each secret the store draws once for its instance (decision 286) reaches it as the one variable its decision names, and no other variable:
///   PostgreSQL's superuser password as `POSTGRES_PASSWORD`, its image's `POSTGRES_USER` being `postgres` already, Valkey's admin password as
///   `VALKEYCLI_AUTH` for its probe, and SeaweedFS's admin key as `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` and its key-encryption key as
///   `WEED_S3_SSE_KEK`, which 4.55 decodes as 64 hex digits (`weed/s3api/s3_sse_s3.go:474`, `:485-492`) (decisions 260, 266, and 268)
/// - A record lacking one of those secrets gives the form no containers, never a server holding an empty or another secret
/// - It receives the files decision 452 names alone, and PostgreSQL alone runs `PgBouncer` beside it (decision 269)
/// - Printed through `Debug`, as a failed assertion or a log line prints it, it shows no secret in any form, its text, a digest, or an encoding,
///   so two forms apart in every secret alone print alike (decision 538)
#[rstest]
#[case::postgres(
    (Category::RelationalDatabase, Member::Postgres),
    5432,
    "/var/lib/postgresql",
    r#"{"exec":["pg_isready","--host=127.0.0.1","--port=5432"]}"#,
    &[("POSTGRES_PASSWORD", Generated::Password)],
    &[],
    true
)]
#[case::cache((Category::Cache, Member::Valkey), 6379, "/data", PING, &[("VALKEYCLI_AUTH", Generated::Password)], ACL, false)]
#[case::stream((Category::Stream, Member::Valkey), 6379, "/data", PING, &[("VALKEYCLI_AUTH", Generated::Password)], ACL, false)]
#[case::key_value((Category::KeyValue, Member::Valkey), 6379, "/data", PING, &[("VALKEYCLI_AUTH", Generated::Password)], ACL, false)]
#[case::seaweedfs(
    (Category::ObjectStorage, Member::Seaweedfs),
    8333,
    "/data",
    r#"{"http":":8333/healthz"}"#,
    &[("AWS_ACCESS_KEY_ID", Generated::AccessKeyId), ("AWS_SECRET_ACCESS_KEY", Generated::SecretAccessKey), ("WEED_S3_SSE_KEK", Generated::KeyEncryptionKey)],
    &[],
    false
)]
fn each_form_runs_the_server_its_decisions_state(
    #[case] (category, member): (Category, Member),
    #[case] port: u16,
    #[case] volume: &str,
    #[case] ready: &str,
    #[case] read: &[(&str, Generated)],
    #[case] uploads: &[(&str, (u32, u32), &str)],
    #[case] pooled: bool,
) -> Outcome {
    /// SeaweedFS's other admin key and secret, written by hand in the form of decision 286, and another key-encryption key, by
    /// `secrets.token_hex(32)` once.
    const OTHER: [(Generated, &str); 4] = [
        (Generated::Password, "Pn6Ys1Kd8Wq3Mz0Vb5Rt2Hx9Lc4Gf7Ju"),
        (Generated::AccessKeyId, "Zq5Wd0Mn7Kx2Rb9Ct4Lv1Hs8Gp3Fy6Ja"),
        (Generated::SecretAccessKey, "Ty8Pw3Ne6Rk1Vm4Xb9Lq2Hc7Js0Gd5Fe"),
        (Generated::KeyEncryptionKey, "807a17f4de925ee096f0dcfbb2b94429ec79743b42fec70dc183324506702650"),
    ];
    let (name, held) = (Name::try_new(INSTANCE)?, kept(PASSWORD));
    let Machine { server, pooler } = machine(category, member, &name, &held).ok_or(Failure::Unformed)?;
    let env = read.iter().map(|(variable, secret)| Some((*variable, held.get(secret)?.expose_secret()))).collect::<Option<BTreeMap<_, _>>>();
    assert_eq!((server.port.get(), server.volume, server.user, Some(&server.ready)), (port, Some(volume), None, stated(ready)?.as_ref()), "{category:?} of {member:?}: port, volume, user, ready");
    assert_eq!((Some(variables(&server)), files(&server)?, pooler.is_some()), (env, uploads.iter().copied().collect(), pooled), "{category:?} of {member:?}: variables, files, pooler");
    let drawn = read.iter().map(|(_, secret)| *secret).collect::<Vec<_>>();
    assert_eq!(secrets(category, member), Some(drawn.as_slice()), "{category:?} of {member:?}: the secrets its variables read");
    for lacked in &drawn {
        let lacking = held.iter().filter(|(secret, _)| *secret != lacked).map(|(secret, text)| (*secret, text.clone())).collect();
        assert_matches!(machine(category, member, &name, &lacking), None, "{category:?} of {member:?} without {lacked:?}");
    }
    let other = OTHER.into_iter().map(|(secret, text)| (secret, text.into())).collect();
    let printed = |secrets: &BTreeMap<Generated, SecretString>| machine(category, member, &name, secrets).map(|formed| format!("{formed:?}")).ok_or(Failure::Unformed);
    assert_eq!(printed(&held)?, printed(&other)?, "{category:?} of {member:?}, every secret apart");
    Ok(())
}

/// Plan section 06.2 row 08 and DESIGN 06.5: `RustFS`'s `machine` form waits on phase 10, and a queue's share sits on PostgreSQL's instance, so
/// neither has containers of its own or a secret for the store to draw.
#[rstest]
#[case::rustfs(Category::ObjectStorage, Member::Rustfs)]
#[case::queue(Category::Queue, Member::Postgres)]
fn category_and_member_with_no_instance_form_have_no_containers_and_read_no_secret(#[case] category: Category, #[case] member: Member) -> Outcome {
    let formed = machine(category, member, &Name::try_new(INSTANCE)?, &kept(PASSWORD));
    assert!(formed.is_none() && secrets(category, member).is_none(), "{category:?} of {member:?}: {formed:?}");
    Ok(())
}

// --- [COMMANDS]

/// Decisions 268, 444, and 453: PostgreSQL runs its image's `postgres` with each setting as `-c`, the form of the image's documentation, since
/// decision 452 uploads it no file: four preloads in this order, slow plans logged past `1s`, `pg_partman`'s worker on database `queue` as role
/// `postgres` every 3600 seconds (`pg_partman` 5.5.1 `README.md`, `pg_partman_bgw.dbname`, `.role`, `.interval`), and no memory setting.
#[test]
fn postgres_runs_its_images_server_with_the_settings_of_decision_268_alone() -> Outcome {
    let server = machine_of(Category::RelationalDatabase, Member::Postgres, PASSWORD)?.server;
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

/// Decisions 262, 263, 264, and 484: Valkey runs `valkey-server` with its ACL file and folder on `/data`, a cache bounded at 512 MB evicting any
/// key with no snapshot and no append-only file, and a stream, and kept key-value data on a server of its own, bounded at 1 GB evicting nothing,
/// appending each second, with no snapshot.
#[rstest]
#[case::cache(Category::Cache, &[("--maxmemory", "512mb"), ("--maxmemory-policy", "allkeys-lru"), ("--save", ""), ("--appendonly", "no")])]
#[case::stream(Category::Stream, &[("--appendonly", "yes"), ("--appendfsync", "everysec"), ("--maxmemory-policy", "noeviction"), ("--maxmemory", "1gb"), ("--save", "")])]
#[case::key_value(Category::KeyValue, &[("--appendonly", "yes"), ("--appendfsync", "everysec"), ("--maxmemory-policy", "noeviction"), ("--maxmemory", "1gb"), ("--save", "")])]
fn valkey_runs_the_settings_of_its_category(#[case] category: Category, #[case] settings: &[(&str, &str)]) -> Outcome {
    let server = machine_of(category, Member::Valkey, PASSWORD)?.server;
    let words = argv(&server);
    let want = iter::chain([("--aclfile", "/data/users.acl"), ("--dir", "/data")], settings.iter().copied()).collect::<BTreeSet<_>>();
    assert_eq!((words.first().copied(), pairs(&words, 1)), (Some("valkey-server"), Some(want)), "{category:?}: {words:?}");
    Ok(())
}

/// Decisions 265 and 454 as amended: SeaweedFS runs one node serving S3 on 8333 with these flags and no other, under `server`, the image
/// entrypoint's own case, which passes `-dir=/data`, `-volume.max=0`, and `-master.volumeSizeLimitMB=1024` where the command holds none
/// (SeaweedFS 4.55 `docker/entrypoint.sh:116-122`), since `weed server` runs as `weed weed server` (`docker/entrypoint.sh:152-153`);
/// `-s3.allowedOrigins=` empty, so a bucket answers a browser's preflight by its own rule alone, and `-metricsPort` keeps its 0 by its absence.
#[test]
fn seaweedfs_runs_one_node_with_the_flags_of_decision_265_alone() -> Outcome {
    let server = machine_of(Category::ObjectStorage, Member::Seaweedfs, PASSWORD)?.server;
    let words = argv(&server);
    let want = BTreeSet::from([
        "-ip=127.0.0.1",
        "-ip.bind=0.0.0.0",
        "-s3",
        "-s3.port=8333",
        "-volume.preStopSeconds=1",
        "-master.telemetry=false",
        "-s3.autoCreateBucket=false",
        "-s3.iam.readOnly=false",
        "-s3.allowedOrigins=",
    ]);
    let (head, flags) = words.split_at(1.min(words.len()));
    assert_eq!((head, flags.iter().copied().collect::<BTreeSet<_>>(), flags.len()), (&["server"][..], want, 9), "{words:?}");
    Ok(())
}

// --- [PGBOUNCER]

/// Decisions 269, 452, and 494: `PgBouncer` runs as user `postgres`, since it refuses root, on 6432, ready once that port accepts, with no volume
/// and no variable, running `pgbouncer` over `/etc/pgbouncer/pgbouncer.ini`, which it receives with `/etc/pgbouncer/userlist.txt`, each owned by
/// the image's `postgres`, holding exactly the bytes of plan gap 04.3 row 15.
#[test]
fn pgbouncer_runs_as_postgres_on_6432_over_its_two_files_of_decision_494() -> Outcome {
    /// Uid and gid of `postgres` in the member's base image: `groupadd -r postgres --gid=999`, `useradd -r -g postgres --uid=999`
    /// (docker-library/postgres `19/trixie/Dockerfile:11-13`).
    const POSTGRES: (u32, u32) = (999, 999);
    /// `pgbouncer.ini` for instance `main`: the one fallback routing every database to the server at its alias (`PgBouncer` 1.26.1
    /// `doc/config.md:1272-1283`), `listen_addr = *`, where unset accepts no TCP connection (`doc/config.md:33-41`), and `listen_port`,
    /// `auth_query`, and `max_prepared_statements` left at their defaults of 6432, a read of `pg_authid`, and 200 (`doc/config.md:43-47`,
    /// `:562-582`, `:463`).
    const INI: &str = "[databases]
* = host=main port=5432

[pgbouncer]
listen_addr = *
auth_type = scram-sha-256
auth_file = /etc/pgbouncer/userlist.txt
auth_user = postgres
pool_mode = transaction
ignore_startup_parameters = extra_float_digits
";
    /// `userlist.txt`: `postgres` and the instance's password in plain text, which `auth_user` needs to log in to the server, where a SCRAM secret
    /// logs in only beside a client's SCRAM of equal salt (`PgBouncer` 1.26.1 `doc/config.md:1631-1665`).
    const AUTH: &str = "\"postgres\" \"k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0\"\n";
    let pooler = machine_of(Category::RelationalDatabase, Member::Postgres, PASSWORD)?.pooler.ok_or(Failure::Unpooled)?;
    assert_eq!((pooler.user, pooler.port.get(), pooler.volume, variables(&pooler)), (Some("postgres"), 6432, None, BTreeMap::new()), "user, port, volume, variables");
    assert_eq!(Some(&pooler.ready), stated(r#"{"tcp":6432}"#)?.as_ref(), "decision 269's `{{ tcp: 6432 }}`");
    assert_eq!(argv(&pooler), ["pgbouncer", "/etc/pgbouncer/pgbouncer.ini"], "the command reads the uploaded file");
    assert_eq!(files(&pooler)?, BTreeSet::from([("/etc/pgbouncer/pgbouncer.ini", POSTGRES, INI), ("/etc/pgbouncer/userlist.txt", POSTGRES, AUTH)]));
    Ok(())
}

/// `PgBouncer` 1.26.1 `doc/config.md:1643`: a `"` inside a field of the auth file is written twice, so a kept password holding one still logs
/// `auth_user` in.
#[test]
fn pgbouncer_auth_file_doubles_each_quote_of_the_password() -> Outcome {
    let pooler = machine_of(Category::RelationalDatabase, Member::Postgres, r#"k3Rq"8Zt""V1"#)?.pooler.ok_or(Failure::Unpooled)?;
    let auth = files(&pooler)?.into_iter().find_map(|(path, _, text)| (path == "/etc/pgbouncer/userlist.txt").then_some(text));
    assert_eq!(auth, Some("\"postgres\" \"k3Rq\"\"8Zt\"\"\"\"V1\"\n"));
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// Decisions 260, 262, 268, and 494: for every generated password, PostgreSQL and Valkey hold it verbatim in their one variable and `PgBouncer`
    /// in its auth file, Valkey's ACL file holds its 64 hex digits and never the password, and two passwords one letter apart give two ACL files.
    #[test]
    fn every_password_reaches_its_variable_verbatim_and_its_acl_file_as_a_digest(stem in "[A-Za-z0-9]{31}") {
        let (password, other) = (format!("{stem}a"), format!("{stem}b"));
        let Machine { server: postgres, pooler } = machine_of(Category::RelationalDatabase, Member::Postgres, &password)?;
        let (valkey, beside) = (machine_of(Category::Cache, Member::Valkey, &password)?.server, machine_of(Category::Cache, Member::Valkey, &other)?.server);
        let auth = format!("\"postgres\" \"{password}\"\n");
        prop_assert_eq!(variables(&postgres).get("POSTGRES_PASSWORD").copied(), Some(password.as_str()));
        prop_assert_eq!(variables(&valkey).get("VALKEYCLI_AUTH").copied(), Some(password.as_str()));
        prop_assert!(pooler.ok_or(Failure::Unpooled)?.uploads.iter().any(|upload| upload.bytes.expose_secret() == auth.as_bytes()), "{}", password);
        let acl = files(&valkey)?;
        let hex = |digest: &str| digest.len() == 64 && digest.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        let digested = |text: &str| text.strip_prefix("user default on #").and_then(|rest| rest.strip_suffix(" ~* &* +@all\n")).is_some_and(hex);
        prop_assert!(acl.len() == 1 && acl.iter().all(|(_, _, text)| digested(text) && !text.contains(&password)), "{:?}", acl);
        prop_assert_ne!(files(&valkey)?, files(&beside)?);
    }
}
