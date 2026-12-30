use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;

use jiff::Timestamp;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, PgPool};
use tokio::time::timeout;
use zirbana_docker_tests::{AZURITE_ACCOUNT, AZURITE_KEY, Service, azurite, docker};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{ArchiveClient, Configuration};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::pgbackrest::{Archive, ArchiveError, Archiving, AzureLogin, BackupKind, Cluster, Fault, GoogleLogin, LocalLock, Policy, Problem, Reader, Repository, S3Login, Store, UriStyle};
use zirbana_postgres_tests::{OwnServer, archive_in, image, options, until};
use zirbana_registry::PinnedImage;

// --- [VALUES] --------------------------------------------------------------------------

const OBJECTIVE: Duration = Duration::from_mins(5);

const DESCRIBE: &str = r#"
mkdir --parents /etc/pgbackrest
while [ $# -gt 0 ]; do printf %s "$2" >"$1"; shift 2; done
exec gosu postgres pgbackrest --stanza=shop.main --io-timeout=100ms --output=json info
"#;

const ARCHIVER: &str = r#"
mkdir --parents /tmp/pgbackrest
exec 9>>"/tmp/pgbackrest/$1-archive-1.lock"
flock 9
touch /tmp/held
sleep 2
"#;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn archive_with(pool: &PgPool, change: &str) -> Result<(), Box<dyn Error>> {
    let former = sqlx::query_scalar::<_, String>("SELECT pg_conf_load_time()::text").fetch_one(pool).await?;
    sqlx::raw_sql(AssertSqlSafe(format!("ALTER SYSTEM {change}"))).execute(pool).await?;
    sqlx::raw_sql("SELECT pg_reload_conf()").execute(pool).await?;
    until(pool, format!("pg_conf_load_time() > '{former}'")).await
}

async fn write_segment(pool: &PgPool) -> Result<String, Box<dyn Error>> {
    sqlx::raw_sql("INSERT INTO sale DEFAULT VALUES").execute(pool).await?;
    Ok(sqlx::query_scalar::<_, String>("SELECT pg_walfile_name(pg_switch_wal())").fetch_one(pool).await?)
}

async fn archived(pool: &PgPool, segment: &str) -> Result<(), Box<dyn Error>> { until(pool, format!("(SELECT coalesce(last_archived_wal, '') >= '{segment}' FROM pg_stat_archiver)")).await }

fn s3(login: S3Login) -> Result<Store, Box<dyn Error>> {
    Ok(Store::S3 { endpoint: "https://s3.eu-central-1.amazonaws.com".parse()?, region: "eu-central-1".to_owned(), bucket: "archives".to_owned(), uri_style: UriStyle::Host, login })
}

fn google(login: GoogleLogin) -> Result<Store, Box<dyn Error>> { Ok(Store::Google { endpoint: "https://storage.googleapis.com".parse()?, bucket: "archives".to_owned(), login }) }

fn azure(login: AzureLogin) -> Result<Store, Box<dyn Error>> {
    Ok(Store::Azure { endpoint: "https://shop.blob.core.windows.net".parse()?, account: "shop".to_owned(), container: "archives".to_owned(), login })
}

fn service_account() -> Result<GoogleLogin, Box<dyn Error>> {
    let CertifiedKey { signing_key, .. } = generate_simple_self_signed(["shop".to_owned()])?;
    let key = json!({"type": "service_account", "client_email": "archiver@shop.example", "private_key": signing_key.serialize_pem(), "token_uri": "https://oauth2.googleapis.com/token"});
    Ok(GoogleLogin::ServiceAccount(key.to_string().into()))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::session_token(s3(S3Login::AccessKey { id: "ASIA".into(), secret: "s3cr=t".into(), token: Some("FwoG/=".into()) })?)]
#[case::instance_role(s3(S3Login::InstanceRole)?)]
#[case::google_service_account(google(service_account()?)?)]
#[case::google_instance(google(GoogleLogin::Instance)?)]
#[case::azure_shared_key(azure(AzureLogin::SharedKey("a2V5".into()))?)]
#[case::azure_shared_access_signature(azure(AzureLogin::SharedAccessSignature("sv=2026-06-06&sig=a%3D".into()))?)]
#[case::azure_managed_identity(azure(AzureLogin::ManagedIdentity)?)]
#[tokio::test]
async fn pgbackrest_takes_the_options_of_each_store_and_login_up_to_the_connection(#[case] store: Store) -> Result<(), Box<dyn Error>> {
    let CertifiedKey { cert, .. } = generate_simple_self_signed(["archives.example".to_owned()])?;
    let repository = Repository { store, path: "production".to_owned(), authority: Some(cert.pem()), passphrase: Some("correct horse".into()) };
    let policy = Policy { objective: OBJECTIVE, every: Duration::from_hours(24), full: Duration::from_hours(7 * 24), keep: Duration::from_hours(14 * 24) };
    let archiving = Archiving { stanza: "shop.main".to_owned().try_into()?, repository, policy, .. };
    let files = archiving.files("/var/lib/postgresql/19/docker")?;
    let arguments = files.iter().flat_map(|(path, contents)| [*path, contents.expose_secret()]).collect::<Vec<_>>();
    let image = zirbana_docker_tests::image("postgres")?;
    let described = docker(&[&["run", "--rm", "--network=none", "--entrypoint=bash", &image, "-ec", DESCRIBE, "bash"], arguments.as_slice()].concat(), "")?;
    let reader = Reader { stanza: &archiving.stanza, concurrency: const { NonZero::new(1).unwrap() }, run: async |_: &'static str, _: &[&str]| Ok(described.clone().into_bytes()) };
    assert_matches!(reader.clusters().await, Err(PostgresError::Archive(ArchiveError { fault: Fault::StoreUnreachable, .. })), "{described}");
    Ok(())
}

#[rstest]
#[case::rustfs(Service::rustfs)]
#[case::seaweedfs(Service::seaweedfs)]
#[tokio::test]
async fn a_store_holds_everything_a_server_wrote_and_outlives_it(#[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Box<dyn Error>> {
    let (store, archiving) = archive_in(start, OBJECTIVE)?;
    let (image, own, folder) = (image("postgres")?, OwnServer::archived(&store, &archiving).await?, tempfile::tempdir()?);
    let (server, stanza, policy, network) = (own.server(), &archiving.stanza, &archiving.policy, own.project.network().name);
    let lock = LocalLock::acquire(folder.path(), stanza.clone())?;
    let unread = Archive::default();
    let pool = PgPoolOptions::new().max_connections(1).connect_with(options(own.ports[0], ADMINISTRATOR, &own.password, ADMINISTRATOR)).await?;
    assert_eq!(server.archive(stanza, &unread).await?.clusters, [], "before the first base backup");

    let canceled = timeout(Duration::from_millis(700), server.back_up(&archiving, &lock, None)).await;
    own.docker.finished().await;
    assert_matches!(canceled, Err(_), "a base backup takes longer than its caller waited");
    let full = server.back_up(&archiving, &lock, None).await?.ok_or("a writer took no base backup")?;
    let digest = full.image.as_deref().map(str::parse::<PinnedImage>).transpose()?.map(|image| image.digest);
    assert_eq!((full.kind, digest, full.settings.contains_key("max_connections")), (BackupKind::Full, Some(image.digest.clone()), true), "{full:?}");
    let write =
        format!("SELECT pg_sleep_until('{}'); CREATE TABLE sale (id bigint GENERATED ALWAYS AS IDENTITY, at timestamptz DEFAULT clock_timestamp()); INSERT INTO sale DEFAULT VALUES", full.completed);
    sqlx::raw_sql(AssertSqlSafe(write)).execute(&pool).await?;
    sqlx::raw_sql("SELECT pg_sleep_until(date_trunc('second', clock_timestamp()) + interval '1 second')").execute(&pool).await?;
    let written = sqlx::query_scalar::<_, String>("SELECT to_json(max(at)) #>> '{}' FROM sale").fetch_one(&pool).await?.parse::<Timestamp>()?;
    let incremental = server.back_up(&archiving, &lock, Some(BackupKind::Incremental)).await?.ok_or("a writer took no second base backup")?;
    assert_eq!(server.back_up(&archiving, &lock, None).await?, None, "none is due so soon after the last one");
    let known = server.archive(stanza, &unread).await?;
    let reached = known.intervals().map(|interval| (interval.is_current, interval.instants.contains(&written), interval.backups)).collect::<Vec<_>>();
    assert_eq!((incremental.kind, reached), (BackupKind::Incremental, vec![(true, true, vec![&full, &incremental])]), "{written} in {known:?}");

    archive_with(&pool, "SET archive_command = 'true'").await?;
    let lost = write_segment(&pool).await?;
    archived(&pool, &lost).await?;
    let archive = server.archive(stanza, &known).await?;
    assert_eq!(archive.problems(policy, Timestamp::now()).collect::<Vec<_>>(), [Problem::Elsewhere(lost.parse()?)], "the server counts a segment as archived that went nowhere");
    assert_eq!(archive.intervals().map(|interval| (interval.is_current, interval.instants.contains(&written))).collect::<Vec<_>>(), [(false, true)]);
    archive_with(&pool, "RESET archive_command").await?;
    archived(&pool, &write_segment(&pool).await?).await?;
    let archive = server.archive(stanza, &known).await?;
    assert_matches!(archive.problems(policy, Timestamp::now()).collect::<Vec<_>>().as_slice(), [Problem::Gap { after, before }] if after.number + 2 == before.number, "without {lost}");
    assert_eq!((server.push_missing_wal(stanza).await?, server.push_missing_wal(stanza).await?), (vec![lost], vec![]));
    let archive = server.archive(stanza, &known).await?;
    assert_eq!(archive.problems(policy, Timestamp::now()).collect::<Vec<_>>(), []);

    let started = "SELECT pg_postmaster_start_time()::text";
    let before = sqlx::query_scalar::<_, String>(started).fetch_one(&pool).await?;
    let with = |archiving: Archiving| Configuration { archiving: Some(archiving), ..own.configuration(&BTreeMap::new()) };
    let refused = archiving.repository.clone().try_map(|_| Ok::<_, PostgresError>("another-secret".into()))?;
    Box::pin(server.run(&with(Archiving { repository: Repository { passphrase: archiving.repository.passphrase.clone(), ..refused }, ..archiving.clone() }))).await?;
    assert_matches!(server.archive(stanza, &unread).await, Err(PostgresError::Archive(ArchiveError { fault: Fault::StoreRefused, .. })));
    let waiting = write_segment(&pool).await?;
    until(&pool, "(SELECT coalesce(last_failed_time > coalesce(last_archived_time, '-infinity'), false) FROM pg_stat_archiver)").await?;
    Box::pin(server.run(&with(archiving.clone()))).await?;
    archived(&pool, &waiting).await?;
    assert_eq!(sqlx::query_scalar::<_, String>(started).fetch_one(&pool).await?, before, "a changed login restarted the server");
    let known = server.archive(stanza, &known).await?;
    let confirmed = known.writer.and_then(|writer| writer.archived_through).ok_or("a writer did not say until when it is archived")?;

    pool.close().await;
    docker(&["stop", &own.container()], "")?;
    let client = ArchiveClient { docker: &own.docker, namespace: &own.project.namespace, image: &image, archiving: &archiving, network_mode: Some(&network) };
    assert_eq!(client.expire(&lock).await?, [], "within `keep`");
    let backups = |clusters: &[Cluster]| clusters.iter().flat_map(|cluster| cluster.backups.clone()).collect::<Vec<_>>();
    let ends = |archive: &Archive| archive.intervals().map(|interval| (interval.is_current, interval.instants.contains(&written), interval.instants.contains(&confirmed))).collect::<Vec<_>>();
    let (alone, reviewed) = (client.archive(&unread).await?, client.archive(&known).await?);
    assert_eq!((backups(&alone.clusters), ends(&alone)), (backups(&known.clusters), vec![(false, true, false)]), "{written} in {alone:?}");
    assert_eq!(ends(&reviewed), [(false, true, true)], "{confirmed} in {reviewed:?}");

    client.verify(None).await?;
    let folder = "archive/shop.main/19-1";
    docker(&["start", &own.container()], "")?;
    let listed = docker(&["exec", "--user=postgres", &own.container(), "pgbackrest", "--stanza=shop.main", "repo-ls", "--recurse", folder], "")?;
    let segment = listed.lines().find(|path| path.contains('/') && std::path::Path::new(path).extension().is_some_and(|extension| extension == "zst")).ok_or("the store lists no segment")?;
    let (network, url) = (format!("container:{}", store.container), format!("http://127.0.0.1:{}/archives/production/{folder}/{segment}", store.port));
    let request = ["--fail", "--silent", "--show-error", "--aws-sigv4", "aws:amz:us-east-1:s3", "--user", "archiver:archiver-secret", "--request", "PUT", "--data-binary", "damaged", &url];
    docker(&[&["run", "--rm", "--network", &network, "--entrypoint=curl", &zirbana_docker_tests::image("curl")?], &request[..]].concat(), "")?;
    assert_matches!(client.verify(None).await, Err(PostgresError::Archive(ArchiveError { fault: Fault::Damaged, .. })));
    Ok(())
}

#[tokio::test]
async fn an_account_at_azure_takes_base_backups_and_wal_once_the_archiver_lets_go_of_the_stanza() -> Result<(), Box<dyn Error>> {
    let (service, _blobs) = azurite("archives").await?;
    let login = AzureLogin::SharedKey(AZURITE_KEY.into());
    let store = Store::Azure { endpoint: format!("http://{}:{}", service.container, service.port).parse()?, account: AZURITE_ACCOUNT.to_owned(), container: "archives".to_owned(), login };
    let policy = Policy { objective: OBJECTIVE, every: Duration::from_hours(24), full: Duration::from_hours(7 * 24), keep: Duration::from_hours(14 * 24) };
    let archiving = Archiving { stanza: "shop.main".to_owned().try_into()?, repository: Repository { store, path: "production".to_owned(), authority: None, passphrase: None }, policy, .. };
    let (own, folder) = (OwnServer::archived(&service, &archiving).await?, tempfile::tempdir()?);
    let (server, lock) = (own.server(), LocalLock::acquire(folder.path(), archiving.stanza.clone())?);
    docker(&["exec", "--detach", "--user=postgres", &own.container(), "bash", "-c", ARCHIVER, "bash", &archiving.stanza.to_string()], "")?;
    docker(&["exec", &own.container(), "timeout", "60", "sh", "-c", "until test -e /tmp/held; do sleep 0.1; done"], "")?;
    let backups = [server.back_up(&archiving, &lock, None).await?, server.back_up(&archiving, &lock, Some(BackupKind::Incremental)).await?];
    let archive = server.archive(&archiving.stanza, &Archive::default()).await?;
    let intervals = archive.intervals().map(|interval| (interval.is_current, interval.backups.into_iter().cloned().map(Some).collect::<Vec<_>>())).collect::<Vec<_>>();
    assert_eq!(intervals, [(true, backups.to_vec())], "{archive:?}");
    let (image, network) = (image("postgres")?, own.project.network().name);
    let client = ArchiveClient { docker: &own.docker, namespace: &own.project.namespace, image: &image, archiving: &archiving, network_mode: Some(&network) };
    assert_eq!(client.expire(&lock).await?, [], "within `keep`");
    client.verify(None).await?;
    Ok(())
}
