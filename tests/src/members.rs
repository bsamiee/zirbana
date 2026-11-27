use core::assert_matches;
use core::str::Utf8Error;
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::{Machine, Member, Server, digest, machine, secrets};
use zirbana_types::{Category, Generated, Keep, Name, Ready, Refusal};

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome = Result<(), Failure>;

// --- [CONSTANTS] -----------------------------------------------------------------------

const INSTANCE: &str = "main";

const HELD: [(Generated, &str); 4] = [
    (Generated::Password, r#"k3Rq"8Zt""V1"#),
    (Generated::AccessKeyId, "AK7m2Qx9Zr4Vt1Lp8Wc3Nb6Hd5Fs0Gy"),
    (Generated::SecretAccessKey, "Sk1n6Bm3Vc8Xz0Lk5Jh2Gf7Dd4Sa9Qw"),
    (Generated::KeyEncryptionKey, "3f9a0c47e1b25d86a4c0f17e93b2d58c6e0a1f4b7c29d83e5f60a7b1c4d92e08"),
];

const OTHER: [(Generated, &str); 4] = [
    (Generated::Password, "Pn6Ys1Kd8Wq3Mz0Vb5Rt2Hx9Lc4Gf7Ju"),
    (Generated::AccessKeyId, "Zq5Wd0Mn7Kx2Rb9Ct4Lv1Hs8Gp3Fy6Ja"),
    (Generated::SecretAccessKey, "Ty8Pw3Ne6Rk1Vm4Xb9Lq2Hc7Js0Gd5Fe"),
    (Generated::KeyEncryptionKey, "807a17f4de925ee096f0dcfbb2b94429ec79743b42fec70dc183324506702650"),
];

const VALKEY: &[(&str, Generated)] = &[("VALKEYCLI_AUTH", Generated::Password)];

const ACL: &[(&str, (u32, u32), &str)] = &[("/data/users.acl", (999, 999), "user default on #836958c35677a974a648ed7d50c05c2e3e0813182fb5baa6802fae31861cf99e ~* &* +@all\n")];

const PING: &str = r#"{"exec":["valkey-cli","-e","ping"]}"#;

// --- [ERRORS] --------------------------------------------------------------------------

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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn kept(secrets: [(Generated, &str); 4]) -> BTreeMap<Generated, SecretString> { secrets.into_iter().map(|(secret, text)| (secret, text.into())).collect() }

fn stated(ready: &str) -> Result<Option<Ready>, Failure> { Ok(serde_path_to_error::deserialize::<_, Keep>(&mut serde_json::Deserializer::from_str(&format!(r#"{{"ready":{ready}}}"#)))?.ready) }

fn files(server: &Server) -> Result<BTreeSet<(&str, (u32, u32), &str)>, Utf8Error> {
    server.uploads.iter().map(|upload| Ok((upload.path, (upload.uid, upload.gid), core::str::from_utf8(upload.bytes.expose_secret())?))).collect()
}

// --- [SERVERS] -------------------------------------------------------------------------

#[rstest]
#[case::postgres(
    (Category::RelationalDatabase, Member::Postgres),
    (5432, "/var/lib/postgresql"),
    r#"{"exec":["pg_isready","--host=127.0.0.1","--port=5432"]}"#,
    &[("POSTGRES_PASSWORD", Generated::Password)],
    "shared_preload_libraries=pg_stat_statements,auto_explain,pg_textsearch",
    &[],
    true
)]
#[case::cache((Category::Cache, Member::Valkey), (6379, "/data"), PING, VALKEY, "allkeys-lru", ACL, false)]
#[case::key_value((Category::KeyValue, Member::Valkey), (6379, "/data"), PING, VALKEY, "noeviction", ACL, false)]
#[case::seaweedfs(
    (Category::ObjectStorage, Member::Seaweedfs),
    (8333, "/data"),
    r#"{"http":":8333/healthz"}"#,
    &[("AWS_ACCESS_KEY_ID", Generated::AccessKeyId), ("AWS_SECRET_ACCESS_KEY", Generated::SecretAccessKey), ("WEED_S3_SSE_KEK", Generated::KeyEncryptionKey)],
    "-s3.port=8333",
    &[],
    false
)]
fn each_form_runs_its_own_server_over_the_secrets_it_draws_and_prints_none(
    #[case] (category, member): (Category, Member),
    #[case] (port, volume): (u16, &str),
    #[case] ready: &str,
    #[case] read: &[(&str, Generated)],
    #[case] argument: &str,
    #[case] uploads: &[(&str, (u32, u32), &str)],
    #[case] pooled: bool,
) -> Outcome {
    let (name, held) = (Name::try_new(INSTANCE)?, kept(HELD));
    let Machine { server, pooler } = machine(category, member, &name, &held).ok_or(Failure::Unformed)?;
    let variables = server.env.iter().map(|(variable, value)| (*variable, value.expose_secret())).collect::<BTreeMap<_, _>>();
    let want = read.iter().map(|(variable, secret)| Some((*variable, held.get(secret)?.expose_secret()))).collect::<Option<BTreeMap<_, _>>>();
    assert_eq!((server.port.get(), server.volume, server.user, Some(&server.ready), pooler.is_some()), (port, Some(volume), None, stated(ready)?.as_ref(), pooled), "{category} of {member}");
    assert!(server.command.iter().any(|word| word == argument), "{category} of {member} runs with `{argument}`");
    assert_eq!((Some(variables), files(&server)?), (want, uploads.iter().copied().collect()), "{category} of {member}: variables and files");
    let drawn = read.iter().map(|(_, secret)| *secret).collect::<BTreeSet<_>>();
    assert_eq!(secrets(category, member).map(|secrets| secrets.iter().copied().collect()), Some(drawn.clone()), "{category} of {member}: the secrets it draws");
    for lacked in &drawn {
        let lacking = held.iter().filter(|(secret, _)| *secret != lacked).map(|(secret, text)| (*secret, text.clone())).collect();
        assert_matches!(machine(category, member, &name, &lacking), None, "{category} of {member} without {lacked}");
    }
    let printed = |secrets: &BTreeMap<Generated, SecretString>| machine(category, member, &name, secrets).map(|formed| format!("{formed:?}")).ok_or(Failure::Unformed);
    assert_eq!(printed(&held)?, printed(&kept(OTHER))?, "{category} of {member} prints no secret, in its command or anywhere");
    Ok(())
}

#[test]
fn pgbouncer_runs_as_postgres_on_6432_routing_each_database_to_its_instance_with_each_quote_of_the_password_doubled() -> Outcome {
    const INI: &str = "/etc/pgbouncer/pgbouncer.ini";
    const POSTGRES: (u32, u32) = (999, 999);
    const ROWS: [&str; 7] = [
        "* = host=main port=5432",
        "listen_addr = *",
        "auth_type = scram-sha-256",
        "auth_file = /etc/pgbouncer/userlist.txt",
        "auth_user = postgres",
        "pool_mode = transaction",
        "ignore_startup_parameters = extra_float_digits",
    ];
    let pooler = machine(Category::RelationalDatabase, Member::Postgres, &Name::try_new(INSTANCE)?, &kept(HELD)).ok_or(Failure::Unformed)?.pooler.ok_or(Failure::Unpooled)?;
    let command = pooler.command.iter().map(String::as_str).collect::<Vec<_>>();
    assert_eq!((pooler.user, pooler.port.get(), pooler.volume, Some(&pooler.ready), command), (Some("postgres"), 6432, None, stated(r#"{"tcp":6432}"#)?.as_ref(), vec!["pgbouncer", INI]));
    let files = files(&pooler)?;
    assert!(files.contains(&("/etc/pgbouncer/userlist.txt", POSTGRES, "\"postgres\" \"k3Rq\"\"8Zt\"\"\"\"V1\"\n")), "the auth file doubles each quote: {files:?}");
    let ini = files.iter().find_map(|(path, owner, text)| (*path == INI && *owner == POSTGRES).then(|| text.lines().collect::<BTreeSet<_>>()));
    assert!(ini.is_some_and(|lines| ROWS.iter().all(|row| lines.contains(row))), "the ini holds each stated row: {files:?}");
    Ok(())
}

// --- [NO_FORM] -------------------------------------------------------------------------

#[rstest]
#[case::member_with_no_form_yet(Category::ObjectStorage, Member::Rustfs)]
#[case::category_served_inside_another_categorys_server(Category::Queue, Member::Postgres)]
fn pair_the_catalog_forms_no_server_for_runs_none_and_draws_no_secret(#[case] category: Category, #[case] member: Member) -> Outcome {
    assert_matches!((machine(category, member, &Name::try_new(INSTANCE)?, &kept(HELD)), secrets(category, member)), (None, None), "{category} of {member}");
    Ok(())
}

// --- [DIGESTS] -------------------------------------------------------------------------

#[rstest]
#[case::tag_and_digest(
    "ghcr.io/valkey-io/valkey:9.2.0@sha256:1c2b25b09f354c66fe994733acdf12fcfd4bdf6f3bd92b88a93a70378d884056",
    Some("sha256:1c2b25b09f354c66fe994733acdf12fcfd4bdf6f3bd92b88a93a70378d884056")
)]
#[case::digest_on_a_registry_port(
    "127.0.0.1:5000/studio/portfolio@sha256:5dc9978190a960d97093daa31428391acc282501de334a24f7b73d58063d901e",
    Some("sha256:5dc9978190a960d97093daa31428391acc282501de334a24f7b73d58063d901e")
)]
#[case::tag_alone_on_a_registry_port("127.0.0.1:5000/studio/portfolio:latest", None)]
fn image_reference_yields_the_digest_after_its_at_sign_and_none_without_one(#[case] reference: &str, #[case] want: Option<&str>) {
    assert_eq!(digest(reference), want, "{reference}");
}
