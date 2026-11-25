//! Each member's `machine` form as data (slice S3 of `docs/research/phase-06-plan.md`): the command, variables, user, port, volume, `ready`, and
//! uploaded files of every container a development part runs, PostgreSQL with its `PgBouncer`, Valkey as a cache and as a stream, and SeaweedFS,
//! so one function turns an instance and the secrets the store kept for it into each container's create body, which prints none of them.
//!
//! Expected values are literals of decisions 259 to 269, 452, 453, 493, and 494 of `DESIGN.md` section 16 as amended on 2026-11-24, and of each
//! member's own source at its pinned release, cited where a test reads it. No container runs here.

use core::iter;
use core::str::Utf8Error;
use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::{prop_assert, prop_assert_eq, prop_assert_ne, proptest};
use rstest::rstest;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::{Category, Machine, Member, Server, machine, secrets};
use zirbana_types::{Generated, Keep, Name, Ready, Refusal};

/// The instance's generated password, 32 letters and digits (decision 286).
const PASSWORD: &str = "k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0";

/// SeaweedFS's admin key and secret, each 32 letters and digits, and its key-encryption key, 32 bytes as 64 hex digits (decisions 266 and 286).
const ACCESS_KEY_ID: &str = "AK7m2Qx9Zr4Vt1Lp8Wc3Nb6Hd5Fs0Gy";
const SECRET_ACCESS_KEY: &str = "Sk1n6Bm3Vc8Xz0Lk5Jh2Gf7Dd4Sa9Qw";
const KEY_ENCRYPTION_KEY: &str = "3f9a0c47e1b25d86a4c0f17e93b2d58c6e0a1f4b7c29d83e5f60a7b1c4d92e08";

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
    [(Generated::Password, password), (Generated::AccessKeyId, ACCESS_KEY_ID), (Generated::SecretAccessKey, SECRET_ACCESS_KEY), (Generated::KeyEncryptionKey, KEY_ENCRYPTION_KEY)]
        .into_iter()
        .map(|(secret, text)| (secret, text.into()))
        .collect()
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

/// Plan gap 04.3 rows 03 and 04: each server listens on its image's port and keeps its data at one volume path, PostgreSQL at its image's
/// `VOLUME` (docker-library/postgres `19/trixie/Dockerfile:200`), Valkey at `--dir /data` (decision 262), and SeaweedFS at `-dir=/data`
/// (decision 265).
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres, 5432, "/var/lib/postgresql")]
#[case::cache(Category::Cache, Member::Valkey, 6379, "/data")]
#[case::stream(Category::Stream, Member::Valkey, 6379, "/data")]
#[case::key_value(Category::KeyValue, Member::Valkey, 6379, "/data")]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs, 8333, "/data")]
fn server_listens_on_its_images_port_and_keeps_its_data_at_one_volume(#[case] category: Category, #[case] member: Member, #[case] port: u16, #[case] volume: &str) -> Outcome {
    let Machine { server, pooler: _ } = machine_of(category, member, PASSWORD)?;
    assert_eq!((server.port.get(), server.volume), (port, Some(volume)), "{category:?} of {member:?}");
    Ok(())
}

/// Decisions 259, 260 as amended, and 261: each server is ready by the probe its decision writes, in the writer's own form, waiting 60 seconds.
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres, r#"{"exec":["pg_isready","--host=127.0.0.1","--port=5432"]}"#)]
#[case::cache(Category::Cache, Member::Valkey, r#"{"exec":["valkey-cli","-e","ping"]}"#)]
#[case::stream(Category::Stream, Member::Valkey, r#"{"exec":["valkey-cli","-e","ping"]}"#)]
#[case::key_value(Category::KeyValue, Member::Valkey, r#"{"exec":["valkey-cli","-e","ping"]}"#)]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs, r#"{"http":":8333/healthz"}"#)]
fn server_is_ready_by_the_probe_its_decision_writes(#[case] category: Category, #[case] member: Member, #[case] ready: &str) -> Outcome {
    assert_eq!(Some(machine_of(category, member, PASSWORD)?.server.ready), stated(ready)?, "{category:?} of {member:?}: {ready}");
    Ok(())
}

/// Decisions 267 and 269: a server runs as its image's own user, each entrypoint dropping to it (`docker-entrypoint.sh` of postgres and
/// valkey-container, SeaweedFS 4.55 `docker/entrypoint.sh:10-36`), where `PgBouncer` alone states one.
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres)]
#[case::cache(Category::Cache, Member::Valkey)]
#[case::stream(Category::Stream, Member::Valkey)]
#[case::key_value(Category::KeyValue, Member::Valkey)]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs)]
fn server_runs_as_its_images_own_user(#[case] category: Category, #[case] member: Member) -> Outcome {
    assert_eq!(machine_of(category, member, PASSWORD)?.server.user, None, "{category:?} of {member:?}");
    Ok(())
}

/// Decisions 260 and 268: PostgreSQL takes its superuser's password as `POSTGRES_PASSWORD` and Valkey its admin password as `VALKEYCLI_AUTH` for
/// its probe, and neither holds another variable, the image's `POSTGRES_USER` being `postgres` already.
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres, "POSTGRES_PASSWORD")]
#[case::cache(Category::Cache, Member::Valkey, "VALKEYCLI_AUTH")]
#[case::stream(Category::Stream, Member::Valkey, "VALKEYCLI_AUTH")]
#[case::key_value(Category::KeyValue, Member::Valkey, "VALKEYCLI_AUTH")]
fn server_holds_its_password_in_the_one_variable_its_decision_names(#[case] category: Category, #[case] member: Member, #[case] name: &str) -> Outcome {
    let server = machine_of(category, member, PASSWORD)?.server;
    assert_eq!(variables(&server), BTreeMap::from([(name, PASSWORD)]), "{category:?} of {member:?}");
    Ok(())
}

/// Decision 266: SeaweedFS takes its admin key as `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` and its key-encryption key as `WEED_S3_SSE_KEK`,
/// which 4.55 decodes as 64 hex digits (`weed/s3api/s3_sse_s3.go:474`, `:485-492`), and no other variable.
#[test]
fn seaweedfs_holds_its_admin_key_and_its_key_encryption_key() -> Outcome {
    let want = BTreeMap::from([("AWS_ACCESS_KEY_ID", ACCESS_KEY_ID), ("AWS_SECRET_ACCESS_KEY", SECRET_ACCESS_KEY), ("WEED_S3_SSE_KEK", KEY_ENCRYPTION_KEY)]);
    assert_eq!(variables(&machine_of(Category::ObjectStorage, Member::Seaweedfs, PASSWORD)?.server), want);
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

/// Decisions 260, 266, and 268: PostgreSQL and Valkey read their password alone, and SeaweedFS its admin key, its admin secret, and its
/// key-encryption key, each of which the store draws once for an instance (decision 286).
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres, &[Generated::Password])]
#[case::cache(Category::Cache, Member::Valkey, &[Generated::Password])]
#[case::stream(Category::Stream, Member::Valkey, &[Generated::Password])]
#[case::key_value(Category::KeyValue, Member::Valkey, &[Generated::Password])]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs, &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey])]
fn each_form_names_the_secrets_its_decisions_give_its_containers(#[case] category: Category, #[case] member: Member, #[case] want: &[Generated]) {
    assert_eq!(secrets(category, member), Some(want), "{category:?} of {member:?}");
}

/// A record that lost one secret a form reads gives that form no containers, never a server holding an empty or another secret.
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres)]
#[case::cache(Category::Cache, Member::Valkey)]
#[case::stream(Category::Stream, Member::Valkey)]
#[case::key_value(Category::KeyValue, Member::Valkey)]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs)]
fn a_form_under_secrets_lacking_one_it_reads_has_no_containers(#[case] category: Category, #[case] member: Member) -> Outcome {
    for lacked in secrets(category, member).ok_or(Failure::Unformed)? {
        let mut held = kept(PASSWORD);
        held.remove(lacked);
        let formed = machine(category, member, &Name::try_new(INSTANCE)?, &held);
        assert!(formed.is_none(), "{category:?} of {member:?} without {lacked:?}: {formed:?}");
    }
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

/// Decisions 263, 264, and 267: a cache instance and a stream instance run one image with one probe, port, folder, user, variable, and file, and
/// differ in their settings alone.
#[test]
fn cache_and_stream_instances_differ_in_their_settings_alone() -> Outcome {
    /// What a category does not decide of a Valkey server.
    fn fixed(server: &Server) -> (u16, Option<&str>, &Ready, Option<&str>, BTreeMap<&str, &str>, Vec<(&str, &[u8])>) {
        let uploads = server.uploads.iter().map(|upload| (upload.path, upload.bytes.expose_secret())).collect();
        (server.port.get(), server.volume, &server.ready, server.user, variables(server), uploads)
    }
    let (cache, stream) = (machine_of(Category::Cache, Member::Valkey, PASSWORD)?.server, machine_of(Category::Stream, Member::Valkey, PASSWORD)?.server);
    assert_eq!(fixed(&cache), fixed(&stream), "what a category does not decide");
    assert_ne!(argv(&cache), argv(&stream), "the settings of decisions 263 and 264");
    Ok(())
}

/// Decisions 265 and 454 as amended: SeaweedFS runs one node serving S3 on 8333 with these flags and no other, under `server`, the image
/// entrypoint's own case, which passes `-dir=/data`, `-volume.max=0`, and `-master.volumeSizeLimitMB=1024` where the command holds none
/// (SeaweedFS 4.55 `docker/entrypoint.sh:116-122`), since `weed server` runs as `weed weed server` (`docker/entrypoint.sh:152-153`);
/// `-s3.allowedOrigins` keeps its `*` and `-metricsPort` its 0 by their absence.
#[test]
fn seaweedfs_runs_one_node_with_the_flags_of_decision_265_alone() -> Outcome {
    let server = machine_of(Category::ObjectStorage, Member::Seaweedfs, PASSWORD)?.server;
    let words = argv(&server);
    let want =
        BTreeSet::from(["-ip=127.0.0.1", "-ip.bind=0.0.0.0", "-s3", "-s3.port=8333", "-volume.preStopSeconds=1", "-master.telemetry=false", "-s3.autoCreateBucket=false", "-s3.iam.readOnly=false"]);
    let (head, flags) = words.split_at(1.min(words.len()));
    assert_eq!((head, flags.iter().copied().collect::<BTreeSet<_>>(), flags.len()), (&["server"][..], want, 8), "{words:?}");
    Ok(())
}

// --- [FILES]

/// Decision 452: files are uploaded for Valkey's ACL file and `PgBouncer`'s two alone, so no other server receives one.
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres, 0)]
#[case::cache(Category::Cache, Member::Valkey, 1)]
#[case::stream(Category::Stream, Member::Valkey, 1)]
#[case::key_value(Category::KeyValue, Member::Valkey, 1)]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs, 0)]
fn server_receives_the_files_decision_452_names_and_no_other(#[case] category: Category, #[case] member: Member, #[case] count: usize) -> Outcome {
    assert_eq!(machine_of(category, member, PASSWORD)?.server.uploads.len(), count, "{category:?} of {member:?}");
    Ok(())
}

/// Decisions 262, 452, and 493: Valkey's ACL file sits at `/data/users.acl`, owned by the image's `valkey`, holding the default user alone under the
/// SHA-256 of the instance's password, its line ended by a newline.
#[rstest]
fn valkey_acl_file_holds_the_default_user_alone_under_the_digest_of_its_password(#[values(Category::Cache, Category::KeyValue, Category::Stream)] category: Category) -> Outcome {
    /// Uid and gid of `valkey`: `groupadd -r -g 999 valkey`, `useradd -r -g valkey -u 999 valkey` (valkey-container `9.2/debian/Dockerfile:92-93`).
    const VALKEY: (u32, u32) = (999, 999);
    /// The file under `PASSWORD`, whose SHA-256 in lowercase hex is, by hand, `printf '%s' 'k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0' | shasum -a 256`.
    const ACL: &str = "user default on #9f0a4b7e543c9cafd85b719bf7a989310a2902053ea6c7fcdad4600143cabede ~* &* +@all\n";
    assert_eq!(files(&machine_of(category, Member::Valkey, PASSWORD)?.server)?, BTreeSet::from([("/data/users.acl", VALKEY, ACL)]), "{category:?}");
    Ok(())
}

// --- [PGBOUNCER]

/// Decision 269: PostgreSQL alone runs `PgBouncer` beside its server.
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres, true)]
#[case::cache(Category::Cache, Member::Valkey, false)]
#[case::stream(Category::Stream, Member::Valkey, false)]
#[case::key_value(Category::KeyValue, Member::Valkey, false)]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs, false)]
fn postgres_alone_runs_a_pooler(#[case] category: Category, #[case] member: Member, #[case] pooled: bool) -> Outcome {
    assert_eq!(machine_of(category, member, PASSWORD)?.pooler.is_some(), pooled, "{category:?} of {member:?}");
    Ok(())
}

/// Decisions 269 and 452: `PgBouncer` runs as user `postgres`, since it refuses root, on 6432, ready once that port accepts, with no volume and no
/// variable, its configuration reaching it in its two files.
#[test]
fn pgbouncer_runs_as_postgres_on_6432_with_no_volume_and_no_variable() -> Outcome {
    let pooler = machine_of(Category::RelationalDatabase, Member::Postgres, PASSWORD)?.pooler.ok_or(Failure::Unpooled)?;
    assert_eq!((pooler.user, pooler.port.get(), pooler.volume, variables(&pooler)), (Some("postgres"), 6432, None, BTreeMap::new()));
    assert_eq!(Some(pooler.ready), stated(r#"{"tcp":6432}"#)?, "decision 269's `{{ tcp: 6432 }}`");
    Ok(())
}

/// Decisions 269, 452, and 494: `PgBouncer` runs `pgbouncer` over `/etc/pgbouncer/pgbouncer.ini`, and receives it and
/// `/etc/pgbouncer/userlist.txt`, each owned by the image's `postgres`, holding exactly the bytes of plan gap 04.3 row 15.
#[test]
fn pgbouncer_reads_its_two_files_of_decision_494_owned_by_postgres() -> Outcome {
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

/// Decision 538: a form printed through `Debug`, as a failed assertion or a log line prints it, shows no secret it was given in any form, its
/// text, a digest, or an encoding, in a variable, an argument, or a file, so two forms apart in every secret alone print alike.
#[rstest]
#[case::postgres(Category::RelationalDatabase, Member::Postgres)]
#[case::cache(Category::Cache, Member::Valkey)]
#[case::stream(Category::Stream, Member::Valkey)]
#[case::key_value(Category::KeyValue, Member::Valkey)]
#[case::seaweedfs(Category::ObjectStorage, Member::Seaweedfs)]
fn a_form_printed_is_alike_whatever_secrets_it_reads(#[case] category: Category, #[case] member: Member) -> Outcome {
    /// SeaweedFS's other admin key and secret, written by hand in the form of decision 286, and another key-encryption key, by
    /// `secrets.token_hex(32)` once.
    const OTHER: [(Generated, &str); 3] = [
        (Generated::AccessKeyId, "Zq5Wd0Mn7Kx2Rb9Ct4Lv1Hs8Gp3Fy6Ja"),
        (Generated::SecretAccessKey, "Ty8Pw3Ne6Rk1Vm4Xb9Lq2Hc7Js0Gd5Fe"),
        (Generated::KeyEncryptionKey, "807a17f4de925ee096f0dcfbb2b94429ec79743b42fec70dc183324506702650"),
    ];
    let name = Name::try_new(INSTANCE)?;
    let other = iter::chain([(Generated::Password, "Pn6Ys1Kd8Wq3Mz0Vb5Rt2Hx9Lc4Gf7Ju")], OTHER).map(|(secret, text)| (secret, text.into())).collect();
    let printed = |secrets: &BTreeMap<Generated, SecretString>| machine(category, member, &name, secrets).map(|formed| format!("{formed:?}")).ok_or(Failure::Unformed);
    assert_eq!(printed(&kept(PASSWORD))?, printed(&other)?, "{category:?} of {member:?}, every secret apart");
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
