use core::str::Utf8Error;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::{prop_assert, prop_assert_eq, prop_assert_ne, proptest};
use rstest::rstest;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::{Category, Machine, Member, Server, machine, secrets};
use zirbana_types::{Generated, Keep, Name, Ready, Refusal};

const PASSWORD: &str = "k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0";

const INSTANCE: &str = "main";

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

type Outcome = Result<(), Failure>;

fn kept(password: &str) -> BTreeMap<Generated, SecretString> {
    const SEAWEEDFS: [(Generated, &str); 3] = [
        (Generated::AccessKeyId, "AK7m2Qx9Zr4Vt1Lp8Wc3Nb6Hd5Fs0Gy"),
        (Generated::SecretAccessKey, "Sk1n6Bm3Vc8Xz0Lk5Jh2Gf7Dd4Sa9Qw"),
        (Generated::KeyEncryptionKey, "3f9a0c47e1b25d86a4c0f17e93b2d58c6e0a1f4b7c29d83e5f60a7b1c4d92e08"),
    ];
    iter::chain([(Generated::Password, password)], SEAWEEDFS).map(|(secret, text)| (secret, text.into())).collect()
}

fn machine_of(category: Category, member: Member, password: &str) -> Result<Machine, Failure> { machine(category, member, &Name::try_new(INSTANCE)?, &kept(password)).ok_or(Failure::Unformed) }

fn argv(server: &Server) -> Vec<&str> { server.command.iter().map(String::as_str).collect() }

fn variables(server: &Server) -> BTreeMap<&str, &str> { server.env.iter().map(|(name, value)| (*name, value.expose_secret())).collect() }

fn pairs<'words>(words: &[&'words str], head: usize) -> Option<BTreeSet<(&'words str, &'words str)>> {
    let (chunks, rest) = words.get(head..)?.as_chunks::<2>();
    rest.is_empty().then(|| chunks.iter().map(|[flag, value]| (*flag, *value)).collect())
}

fn stated(ready: &str) -> Result<Option<Ready>, Failure> { Ok(serde_path_to_error::deserialize::<_, Keep>(&mut serde_json::Deserializer::from_str(&format!(r#"{{"ready":{ready}}}"#)))?.ready) }

fn files(server: &Server) -> Result<BTreeSet<(&str, (u32, u32), &str)>, Utf8Error> {
    server.uploads.iter().map(|upload| Ok((upload.path, (upload.uid, upload.gid), core::str::from_utf8(upload.bytes.expose_secret())?))).collect()
}

// --- [SERVER]

const ACL: &[(&str, (u32, u32), &str)] = &[("/data/users.acl", (999, 999), "user default on #9f0a4b7e543c9cafd85b719bf7a989310a2902053ea6c7fcdad4600143cabede ~* &* +@all\n")];

const PING: &str = r#"{"exec":["valkey-cli","-e","ping"]}"#;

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

#[rstest]
#[case::rustfs(Category::ObjectStorage, Member::Rustfs)]
#[case::queue(Category::Queue, Member::Postgres)]
#[case::stream(Category::Stream, Member::Valkey)]
fn category_and_member_with_no_instance_form_have_no_containers_and_read_no_secret(#[case] category: Category, #[case] member: Member) -> Outcome {
    let formed = machine(category, member, &Name::try_new(INSTANCE)?, &kept(PASSWORD));
    assert!(formed.is_none() && secrets(category, member).is_none(), "{category:?} of {member:?}: {formed:?}");
    Ok(())
}

// --- [COMMANDS]

#[test]
fn postgres_runs_its_images_server_with_the_settings_of_decision_268_alone() -> Outcome {
    let server = machine_of(Category::RelationalDatabase, Member::Postgres, PASSWORD)?.server;
    let words = argv(&server);
    let want = BTreeSet::from([("-c", "shared_preload_libraries=pg_stat_statements,auto_explain,pg_textsearch"), ("-c", "auto_explain.log_min_duration=1s")]);
    assert_eq!((words.first().copied(), pairs(&words, 1)), (Some("postgres"), Some(want)), "{words:?}");
    Ok(())
}

#[rstest]
#[case::cache(Category::Cache, &[("--maxmemory", "512mb"), ("--maxmemory-policy", "allkeys-lru"), ("--save", ""), ("--appendonly", "no")])]
#[case::key_value(Category::KeyValue, &[("--appendonly", "yes"), ("--appendfsync", "everysec"), ("--maxmemory-policy", "noeviction"), ("--maxmemory", "1gb"), ("--save", "")])]
fn valkey_runs_the_settings_of_its_category(#[case] category: Category, #[case] settings: &[(&str, &str)]) -> Outcome {
    let server = machine_of(category, Member::Valkey, PASSWORD)?.server;
    let words = argv(&server);
    let want = iter::chain([("--aclfile", "/data/users.acl"), ("--dir", "/data")], settings.iter().copied()).collect::<BTreeSet<_>>();
    assert_eq!((words.first().copied(), pairs(&words, 1)), (Some("valkey-server"), Some(want)), "{category:?}: {words:?}");
    Ok(())
}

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

#[test]
fn pgbouncer_runs_as_postgres_on_6432_over_its_two_files_of_decision_494() -> Outcome {
    const POSTGRES: (u32, u32) = (999, 999);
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
    const AUTH: &str = "\"postgres\" \"k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0\"\n";
    let pooler = machine_of(Category::RelationalDatabase, Member::Postgres, PASSWORD)?.pooler.ok_or(Failure::Unpooled)?;
    assert_eq!((pooler.user, pooler.port.get(), pooler.volume, variables(&pooler)), (Some("postgres"), 6432, None, BTreeMap::new()), "user, port, volume, variables");
    assert_eq!(Some(&pooler.ready), stated(r#"{"tcp":6432}"#)?.as_ref(), "decision 269's `{{ tcp: 6432 }}`");
    assert_eq!(argv(&pooler), ["pgbouncer", "/etc/pgbouncer/pgbouncer.ini"], "the command reads the uploaded file");
    assert_eq!(files(&pooler)?, BTreeSet::from([("/etc/pgbouncer/pgbouncer.ini", POSTGRES, INI), ("/etc/pgbouncer/userlist.txt", POSTGRES, AUTH)]));
    Ok(())
}

#[test]
fn pgbouncer_auth_file_doubles_each_quote_of_the_password() -> Outcome {
    let pooler = machine_of(Category::RelationalDatabase, Member::Postgres, r#"k3Rq"8Zt""V1"#)?.pooler.ok_or(Failure::Unpooled)?;
    let auth = files(&pooler)?.into_iter().find_map(|(path, _, text)| (path == "/etc/pgbouncer/userlist.txt").then_some(text));
    assert_eq!(auth, Some("\"postgres\" \"k3Rq\"\"8Zt\"\"\"\"V1\"\n"));
    Ok(())
}

// --- [PROPERTIES]

proptest! {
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
