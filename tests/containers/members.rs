use core::assert_matches;
use core::num::NonZero;
use core::str::Utf8Error;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::process::{Probe, Ready, Signal};
use zirbana::errors::Refusal;
use zirbana::names::Name;
use zirbana::service::ServiceKind;
use zirbana_deployment::services::definitions::{self, ServiceDefinition, ServiceMode};
use zirbana_placement::catalog::{Generated, Member, ports, requirements};

// --- [CONSTANTS] -----------------------------------------------------------------------

const INSTANCE: &str = "main";

const HELD: [(Generated, &str); 4] = [
    (Generated::Password, r#"k3Rq"8Zt""V1"#),
    (Generated::AccessKeyId, "AK7m2Qx9Zr4Vt1Lp8Wc3Nb6Hd5Fs0Gy"),
    (Generated::SecretAccessKey, "Sk1n6Bm3Vc8Xz0Lk5Jh2Gf7Dd4Sa9Qw"),
    (Generated::KeyEncryptionKey, "3f9a0c47e1b25d86a4c0f17e93b2d58c6e0a1f4b7c29d83e5f60a7b1c4d92e08"),
];

const VALKEY: &[(&str, Generated)] = &[("VALKEYCLI_AUTH", Generated::Password)];

const ACL: &[(&str, (u32, u32), &str)] = &[("/tmp/users.acl", (999, 999), "user default on #836958c35677a974a648ed7d50c05c2e3e0813182fb5baa6802fae31861cf99e ~* &* +@all\n")];

const PING: &str = r#"{"exec":["valkey-cli","-e","ping"]}"#;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Probe(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Text(#[from] Utf8Error),
    #[error("the catalog states no `machine` requirements of this member in this category")]
    Unformed,
    #[error("the requirements lacks a secret it draws: {0:?}")]
    Unkept(NEVec<Generated>),
    #[error("PostgreSQL runs no second unit")]
    Unpooled,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn kept(secrets: [(Generated, &str); 4]) -> BTreeMap<Generated, SecretString> { secrets.into_iter().map(|(secret, text)| (secret, text.into())).collect() }

fn files(unit: &ServiceDefinition) -> Result<BTreeSet<(&str, (u32, u32), &str)>, Utf8Error> {
    unit.uploads.iter().map(|upload| Ok((upload.path.as_str(), (upload.uid, upload.gid), core::str::from_utf8(upload.bytes.expose_secret())?))).collect()
}

// --- [UNITS] ---------------------------------------------------------------------------

#[rstest]
#[case::postgres(
    (ServiceKind::RelationalDatabase, Member::Postgres),
    &[(None, 5432, None, 60), (Some("pgbouncer"), 6432, Some(Signal::Int), 90)],
    (
        "/var/lib/postgresql",
        None
    ),
    &[("POSTGRES_PASSWORD", Generated::Password)],
    &[],
    "listen_addresses=*",
    &[]
)]
#[case::cache((ServiceKind::Cache, Member::Valkey), &[(None, 6379, None, 10)], ("/data", Some(PING)), VALKEY, &[], "allkeys-lru", ACL)]
#[case::key_value((ServiceKind::KeyValue, Member::Valkey), &[(None, 6379, None, 10)], ("/data", Some(PING)), VALKEY, &[], "noeviction", ACL)]
#[case::seaweedfs(
    (ServiceKind::ObjectStorage, Member::Seaweedfs),
    &[(None, 8333, None, 10)],
    ("/data", Some(r#"{"http":":8333/healthz"}"#)),
    &[("AWS_ACCESS_KEY_ID", Generated::AccessKeyId), ("AWS_SECRET_ACCESS_KEY", Generated::SecretAccessKey), ("WEED_S3_SSE_KEK", Generated::KeyEncryptionKey)],
    &[("WEED_MASTER_VOLUME_GROWTH_COPY_1", "1")],
    "-s3.port=8333",
    &[]
)]
fn each_form_starts_its_units_in_order_its_server_over_the_secrets_it_draws_and_prints_none(
    #[case] (category, member): (ServiceKind, Member),
    #[case] units: &[(Option<&str>, u16, Option<Signal>, i64)],
    #[case] (volume, ready): (&str, Option<&str>),
    #[case] read: &[(&str, Generated)],
    #[case] plain: &[(&str, &str)],
    #[case] argument: &str,
    #[case] uploads: &[(&str, (u32, u32), &str)],
) -> Result<(), Failure> {
    const OTHER: [(Generated, &str); 4] = [
        (Generated::Password, "Pn6Ys1Kd8Wq3Mz0Vb5Rt2Hx9Lc4Gf7Ju"),
        (Generated::AccessKeyId, "Zq5Wd0Mn7Kx2Rb9Ct4Lv1Hs8Gp3Fy6Ja"),
        (Generated::SecretAccessKey, "Ty8Pw3Ne6Rk1Vm4Xb9Lq2Hc7Js0Gd5Fe"),
        (Generated::KeyEncryptionKey, "807a17f4de925ee096f0dcfbb2b94429ec79743b42fec70dc183324506702650"),
    ];
    let (name, held, stated) = (Name::try_new(INSTANCE)?, kept(HELD), requirements(category, member).ok_or(Failure::Unformed)?);
    let formed = definitions::services((category, member), &name, ServiceMode::Deployed, &held).map_err(Failure::Unkept)?.ok_or(Failure::Unformed)?;
    let started = formed.iter().map(|unit| (unit.name, unit.port.get(), unit.stop.signal, unit.stop.within.seconds())).collect::<Vec<_>>();
    assert_eq!(started, units, "{category} of {member}: startup order, service port, stop signal and grace");
    let published = ports(member).iter().map(|port| port.get()).collect::<Vec<_>>();
    assert_eq!(published, units.iter().map(|(_, port, _, _)| *port).collect::<Vec<_>>(), "{category} of {member}: one published port per unit, in unit order");
    let server = formed.first();
    let variables = server.env.iter().map(|(&secret, (variable, value))| (secret, *variable, value.expose_secret())).collect::<BTreeSet<_>>();
    let want = read.iter().map(|(variable, secret)| Some((*secret, *variable, held.get(secret)?.expose_secret()))).collect::<Option<BTreeSet<_>>>();
    match ready {
        Some(written) => assert_eq!(server.ready, written.parse::<Ready<NonZero<u16>>>()?),
        None => assert_matches!(&server.ready, Ready::Probe { probe: Probe::Exec(args), .. } if args.first() == "psql" && args.iter().any(|arg| arg == "--host=/var/run/postgresql")),
    }
    assert_eq!((server.volume, server.user), (Some(volume), None), "{category} of {member}: its server's volume and user");
    assert_eq!(server.variables, plain, "{category} of {member}: environment settings independent of credentials");
    assert!(server.command.iter().any(|word| word == argument), "{category} of {member} runs with `{argument}`");
    assert_eq!((Some(variables), files(server)?), (want, uploads.iter().copied().collect()), "{category} of {member}: variables and files");
    let drawn = read.iter().map(|(_, secret)| *secret).collect::<BTreeSet<_>>();
    assert_eq!(stated.secrets.iter().copied().collect::<BTreeSet<_>>(), drawn, "{category} of {member}: the secrets it draws");
    let lacking = held.iter().filter(|&(secret, _)| !drawn.contains(secret)).map(|(&secret, text)| (secret, text.clone())).collect();
    assert_matches!(
        definitions::services((category, member), &name, ServiceMode::Deployed, &lacking), Err(missing) if missing.iter().copied().collect::<BTreeSet<_>>() == drawn,
        "{category} of {member} names every secret it lacks"
    );
    let printed =
        |secrets: &BTreeMap<Generated, SecretString>| definitions::services((category, member), &name, ServiceMode::Deployed, secrets).map(|shown| format!("{shown:?}")).map_err(Failure::Unkept);
    assert_eq!(printed(&held)?, printed(&kept(OTHER))?, "{category} of {member} prints no secret, in its command or anywhere");
    Ok(())
}

#[test]
fn pgbouncer_runs_as_postgres_at_its_hard_file_limit_routing_each_database_to_its_instance_and_including_its_limits() -> Result<(), Failure> {
    const INI: &str = "/etc/pgbouncer/pgbouncer.ini";
    const LIMITS: &str = "/etc/pgbouncer/limits.ini";
    const POSTGRES: (u32, u32) = (999, 999);
    const ROWS: [&str; 8] = [
        "listen_addr = *",
        "auth_type = scram-sha-256",
        "auth_file = /etc/pgbouncer/userlist.txt",
        "auth_user = postgres",
        "auth_dbname = postgres",
        "admin_users = postgres",
        "pool_mode = transaction",
        "ignore_startup_parameters = extra_float_digits",
    ];
    let units =
        definitions::services((ServiceKind::RelationalDatabase, Member::Postgres), &Name::try_new(INSTANCE)?, ServiceMode::Deployed, &kept(HELD)).map_err(Failure::Unkept)?.ok_or(Failure::Unformed)?;
    let pgbouncer = units.get(1).ok_or(Failure::Unpooled)?;
    let command = pgbouncer.command.iter().map(String::as_str).collect::<Vec<_>>();
    assert_matches!(&pgbouncer.ready, Ready::Probe { probe: Probe::Exec(args), .. }
        if args.first() == "psql" && ["--host=127.0.0.1", "--port=6432", "--username=postgres", "--set=ON_ERROR_STOP=1"]
            .into_iter().all(|option| args.iter().any(|argument| argument == option)));
    let raised = vec!["sh", "-c", "ulimit -n \"$(ulimit -Hn)\" && exec pgbouncer /etc/pgbouncer/pgbouncer.ini"];
    assert_eq!((pgbouncer.user, pgbouncer.volume, command), (Some("postgres"), None, raised), "the pooler raises its soft file limit to its hard one");
    let files = files(pgbouncer)?;
    assert!(files.contains(&("/etc/pgbouncer/userlist.txt", POSTGRES, "\"postgres\" \"k3Rq\"\"8Zt\"\"\"\"V1\"\n")), "the auth file doubles each quote: {files:?}");
    assert!(files.contains(&(LIMITS, POSTGRES, "")), "an empty limits file is there at the first start, which a missing include fails: {files:?}");
    let ini = files.iter().find_map(|&(path, owner, text)| (path == INI && owner == POSTGRES).then_some(text)).ok_or(Failure::Unpooled)?;
    let (databases, pooler) = ini.trim_end().split_once("\n[pgbouncer]\n").ok_or(Failure::Unpooled)?;
    assert_eq!(databases.trim_end(), "[databases]\n* = host=main port=5432");
    let (body, last) = pooler.rsplit_once('\n').ok_or(Failure::Unpooled)?;
    let settings = body.lines().filter_map(|line| line.split_once(" = ")).collect::<BTreeMap<_, _>>();
    for (name, expected) in ROWS.into_iter().filter_map(|line| line.split_once(" = ")) {
        assert_eq!(settings.get(name).copied(), Some(expected), "PgBouncer setting {name}");
    }
    assert_eq!(last, "%include /etc/pgbouncer/limits.ini");
    Ok(())
}
