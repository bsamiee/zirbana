use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::io;

use jiff::Timestamp;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_docker_tests::{AZURITE_ACCOUNT, AZURITE_KEY, Service, azurite, docker};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{ArchiveClient, Configuration};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::pgbackrest::{
    self, AccessKey, Archive, ArchiveError, Archiving, AzureKey, AzureKeyKind, BackupKind, BaseBackup, Cluster, Fault, LocalLock, Policy, Problem, Reader, Repository, Segment, UriStyle,
};
use zirbana_postgres::replication::archive_again;
use zirbana_postgres_tests::{OwnServer, image};
use zirbana_registry::PinnedImage;

use crate::archiving::{AZURE, azure, google, s3};

// --- [VALUES] --------------------------------------------------------------------------

const ARCHIVER: [&str; 2] = ["archiver", "archiver-secret"];
const BUCKET: &str = "archives";

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Archived {
    pub(super) own: OwnServer,
    pub(super) archiving: Archiving,
    store: Service,
    locks: TempDir,
}

impl Archived {
    pub(super) async fn new(start: fn(&str, &str) -> io::Result<Service>, objective: Duration) -> Result<Self, Box<dyn Error>> {
        const DAY: Duration = Duration::from_hours(24);
        let [id, secret] = ARCHIVER;
        let store = start(id, secret)?;
        put(&store, "", &[])?;
        let key = Some(AccessKey { id: id.into(), secret: secret.into(), token: None });
        let service = pgbackrest::Service::S3 { region: "us-east-1".to_owned(), uri_style: UriStyle::Path, key };
        let endpoint = format!("http://{}:{}", store.container, store.port).parse()?;
        let repository = Repository { endpoint, bucket: BUCKET.to_owned(), service, path: "production".to_owned(), authority: None, passphrase: Some("correct horse".into()) };
        let policy = Policy { objective, every: DAY, full: 7 * DAY, keep: 14 * DAY };
        Self::of(store, Archiving { stanza: "shop.main".to_owned().try_into()?, repository, policy, .. }).await
    }

    pub(super) fn lock(&self) -> io::Result<LocalLock> { LocalLock::acquire(self.locks.path(), self.archiving.stanza.clone()) }

    pub(super) async fn back_up(&self, kind: Option<BackupKind>) -> Result<BaseBackup, Box<dyn Error>> {
        Ok(self.own.server().back_up(&self.archiving, &self.lock()?, kind).await?.ok_or("a base backup was not due or not of a writer")?)
    }

    pub(super) async fn archive(&self) -> Result<Archive, PostgresError> { self.own.server().archive(&self.archiving.stanza, &Archive::default()).await }

    async fn of(store: Service, archiving: Archiving) -> Result<Self, Box<dyn Error>> {
        let own = OwnServer::of(Configuration { image: image("postgres")?, archiving: Some(archiving.clone()), memory: const { NonZero::new(1 << 30) }, .. }).await?;
        docker(&["network", "connect", &own.docker.project.network().name, &store.container], "")?;
        Ok(Self { own, archiving, store, locks: tempfile::tempdir()? })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn put(store: &Service, path: &str, contents: &[&str]) -> io::Result<String> {
    let (network, login, url) = (format!("container:{}", store.container), ARCHIVER.join(":"), format!("http://127.0.0.1:{}/{BUCKET}{path}", store.port));
    let request = ["--fail", "--silent", "--show-error", "--aws-sigv4", "aws:amz:us-east-1:s3", "--user", &login, "--request", "PUT", &url];
    docker(&[&["run", "--rm", "--network", &network, "--entrypoint=curl", &zirbana_docker_tests::image("curl")?], &request[..], contents].concat(), "")
}

async fn archive_with(own: &OwnServer, change: &str) -> Result<(), Box<dyn Error>> {
    let former = own.value::<String>(ADMINISTRATOR, "SELECT pg_conf_load_time()::text").await?;
    own.execute(ADMINISTRATOR, &[&format!("ALTER SYSTEM {change}"), "SELECT pg_reload_conf()"]).await?;
    own.until(ADMINISTRATOR, &format!("pg_conf_load_time() > '{former}'")).await
}

async fn write_segment(own: &OwnServer) -> Result<String, sqlx::Error> {
    own.execute(ADMINISTRATOR, &["INSERT INTO sale DEFAULT VALUES"]).await?;
    own.value(ADMINISTRATOR, "SELECT pg_walfile_name(pg_switch_wal())").await
}

async fn archived(own: &OwnServer, segment: &str) -> Result<(), Box<dyn Error>> {
    own.until(ADMINISTRATOR, &format!("(SELECT coalesce(last_archived_wal, '') >= '{segment}' FROM pg_stat_archiver)")).await
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn service_account() -> Result<SecretString, Box<dyn Error>> {
    let CertifiedKey { signing_key, .. } = generate_simple_self_signed(["shop".to_owned()])?;
    let key = json!({"type": "service_account", "client_email": "archiver@shop.example", "private_key": signing_key.serialize_pem(), "token_uri": "https://oauth2.googleapis.com/token"});
    Ok(key.to_string().into())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::session_token(s3("https://s3.eu-central-1.amazonaws.com", Some(AccessKey { id: "ASIA".into(), secret: "s3cr=t".into(), token: Some("FwoG/=".into()) }))?, "s3.eu-central-1.amazonaws.com")]
#[case::instance_role(s3("https://s3.eu-central-1.amazonaws.com", None)?, "169.254.169.254")]
#[case::google_service_account(google("archives", Some(service_account()?))?, "oauth2.googleapis.com")]
#[case::google_instance(google("archives", None)?, "metadata.google.internal")]
#[case::azure_shared_key(azure(AZURE, "shop", Some(AzureKey { kind: AzureKeyKind::Shared, secret: "a2V5".into() }))?, "shop.blob.core.windows.net")]
#[case::azure_shared_access_signature(
    azure(AZURE, "shop", Some(AzureKey { kind: AzureKeyKind::SharedAccessSignature, secret: "sv=2026-06-06&sig=a%3D".into() }))?,
    "shop.blob.core.windows.net"
)]
#[case::azure_managed_identity(azure(AZURE, "shop", None)?, "169.254.169.254")]
#[tokio::test]
async fn pgbackrest_calls_the_host_that_each_store_and_login_leads_to_first(#[case] archiving: Archiving, #[case] host: &str) -> Result<(), Box<dyn Error>> {
    const DESCRIBE: &str = r#"
mkdir --parents /etc/pgbackrest
while [ $# -gt 0 ]; do printf %s "$2" >"$1"; shift 2; done
exec gosu postgres pgbackrest --stanza=shop.main --io-timeout=100ms --output=json info
"#;
    let (CertifiedKey { cert, .. }, Archiving { stanza, repository, policy, .. }) = (generate_simple_self_signed(["archives.example".to_owned()])?, archiving);
    let archiving = Archiving { stanza, repository: Repository { authority: Some(cert.pem()), passphrase: Some("correct horse".into()), ..repository }, policy, .. };
    let files = archiving.files("/var/lib/postgresql/19/docker")?;
    let arguments = files.iter().flat_map(|(path, contents)| [*path, contents.expose_secret()]).collect::<Vec<_>>();
    let image = zirbana_docker_tests::image("postgres")?;
    let described = docker(&[&["run", "--rm", "--network=none", "--entrypoint=bash", &image, "-ec", DESCRIBE, "bash"], arguments.as_slice()].concat(), "")?;
    let reader = Reader { stanza: &archiving.stanza, concurrency: const { NonZero::new(1).unwrap() }, run: async |_: &'static str, _: &[&str]| Ok(described.clone().into_bytes()) };
    assert_matches!(reader.clusters().await, Err(PostgresError::Archive(ArchiveError { fault: Fault::StoreUnreachable, .. })), "{described}");
    assert!(described.contains(&format!("'{host}")), "{host} in {described}");
    Ok(())
}

#[rstest]
#[case::rustfs(Service::rustfs)]
#[case::seaweedfs(Service::seaweedfs)]
#[tokio::test]
async fn a_store_holds_everything_a_server_wrote_and_outlives_it(#[case] start: fn(&str, &str) -> io::Result<Service>) -> Result<(), Box<dyn Error>> {
    const SALE: &str = "CREATE TABLE sale (id bigint GENERATED ALWAYS AS IDENTITY, at timestamptz DEFAULT clock_timestamp()); INSERT INTO sale DEFAULT VALUES";
    let (shop, image) = (Archived::new(start, Duration::from_mins(5)).await?, image("postgres")?);
    let Archived { own, archiving, store, .. } = &shop;
    let (server, stanza, policy, unread) = (own.server(), &archiving.stanza, &archiving.policy, Archive::default());
    assert_eq!(shop.archive().await?.clusters, [], "before the first base backup");

    let canceled = timeout(Duration::from_millis(700), shop.back_up(None)).await;
    own.docker.finished().await;
    assert_matches!(canceled, Err(_), "a base backup takes longer than its caller waited");
    let full = shop.back_up(None).await?;
    let digest = full.image.as_deref().map(str::parse::<PinnedImage>).transpose()?.map(|image| image.digest);
    assert_eq!((full.kind, digest, full.settings.contains_key("max_connections")), (BackupKind::Full, Some(image.digest.clone()), true), "{full:?}");
    own.execute(ADMINISTRATOR, &[&format!("SELECT pg_sleep_until('{}')", full.completed), SALE, "SELECT pg_sleep_until(date_trunc('second', clock_timestamp()) + interval '1 second')"]).await?;
    let written = own.value::<String>(ADMINISTRATOR, "SELECT to_json(max(at)) #>> '{}' FROM sale").await?.parse::<Timestamp>()?;
    let incremental = shop.back_up(Some(BackupKind::Incremental)).await?;
    assert_eq!((incremental.kind, server.back_up(archiving, &shop.lock()?, None).await?), (BackupKind::Incremental, None), "none is due so soon after the last one");
    let known = shop.archive().await?;
    let holds = |archive: &Archive, at: &Timestamp| archive.intervals().map(|interval| (interval.is_current, interval.instants.contains(at))).collect::<Vec<_>>();
    assert_eq!((holds(&known, &written), known.intervals().flat_map(|interval| interval.backups).collect::<Vec<_>>()), (vec![(true, true)], vec![&full, &incremental]), "{written} in {known:?}");

    archive_with(own, "SET archive_command = 'true'").await?;
    let lost = write_segment(own).await?;
    archived(own, &lost).await?;
    let archive = server.archive(stanza, &known).await?;
    assert_eq!(archive.problems(policy, Timestamp::now()).collect::<Vec<_>>(), [Problem::Elsewhere(lost.parse()?)], "the server counts a segment as archived that went nowhere");
    assert_eq!(holds(&archive, &written), [(false, true)]);
    archive_with(own, "RESET archive_command").await?;
    archived(own, &write_segment(own).await?).await?;
    let archive = server.archive(stanza, &known).await?;
    assert_matches!(archive.problems(policy, Timestamp::now()).collect::<Vec<_>>().as_slice(), [Problem::Gap { after, before }] if after.number + 2 == before.number, "without {lost}");
    archive_again(&mut own.login(own.port, ADMINISTRATOR, ADMINISTRATOR).await?, lost.parse::<Segment>()?.start()).await?;
    own.until(ADMINISTRATOR, "NOT EXISTS (SELECT FROM pg_ls_archive_statusdir() WHERE name LIKE '%.ready')").await?;
    assert_eq!(server.archive(stanza, &known).await?.problems(policy, Timestamp::now()).collect::<Vec<_>>(), []);

    let started = async || own.value::<String>(ADMINISTRATOR, "SELECT pg_postmaster_start_time()::text").await;
    let (before, with) = (started().await?, |archiving: Archiving| Configuration { archiving: Some(archiving), ..own.configuration.clone() });
    let another = archiving.repository.clone().try_map(|_| Ok::<_, PostgresError>("another-secret".into()))?;
    let refused = Archiving { repository: Repository { passphrase: archiving.repository.passphrase.clone(), ..another }, ..archiving.clone() };
    Box::pin(server.run(&with(refused))).await?;
    assert_matches!(shop.archive().await, Err(PostgresError::Archive(ArchiveError { fault: Fault::StoreRefused, .. })));
    let waiting = write_segment(own).await?;
    own.until(ADMINISTRATOR, "(SELECT coalesce(last_failed_time > coalesce(last_archived_time, '-infinity'), false) FROM pg_stat_archiver)").await?;
    Box::pin(server.run(&with(archiving.clone()))).await?;
    archived(own, &waiting).await?;
    assert_eq!(started().await?, before, "a changed login restarted the server");
    let known = server.archive(stanza, &known).await?;
    let confirmed = known.writer.and_then(|writer| writer.archived_through).ok_or("a writer did not say until when it is archived")?;

    docker(&["stop", &own.container()], "")?;
    let network = own.docker.project.network().name;
    let client = ArchiveClient { docker: &own.docker, image: &image, archiving, network_mode: Some(&network) };
    assert_eq!(client.expire(&shop.lock()?).await?, [], "within `keep`");
    let backups = |clusters: &[Cluster]| clusters.iter().flat_map(|cluster| cluster.backups.clone()).collect::<Vec<_>>();
    let (alone, reviewed) = (client.archive(&unread).await?, client.archive(&known).await?);
    assert_eq!((backups(&alone.clusters), holds(&alone, &written)), (backups(&known.clusters), vec![(false, true)]), "{written} in {alone:?}");
    assert_eq!(holds(&reviewed, &confirmed), [(false, true)], "what the server had confirmed in {reviewed:?}");

    client.verify(None).await?;
    let folder = "archive/shop.main/19-1";
    docker(&["start", &own.container()], "")?;
    let listed = docker(&["exec", "--user=postgres", &own.container(), "pgbackrest", "--stanza=shop.main", "repo-ls", "--recurse", folder], "")?;
    let segment = listed.lines().find(|path| path.contains('/') && path.ends_with("zst")).ok_or("the store lists no segment")?;
    put(store, &format!("/production/{folder}/{segment}"), &["--data-binary", "damaged"])?;
    assert_matches!(client.verify(None).await, Err(PostgresError::Archive(ArchiveError { fault: Fault::Damaged, .. })));
    Ok(())
}

#[tokio::test]
async fn an_account_at_azure_takes_base_backups_and_wal_once_the_archiver_lets_go_of_the_stanza() -> Result<(), Box<dyn Error>> {
    const HELD: &str = r#"
mkdir --parents /tmp/pgbackrest
exec 9>>"/tmp/pgbackrest/$1-archive-1.lock"
flock 9
touch /tmp/held
sleep 2
"#;
    let (service, _blobs) = azurite(BUCKET).await?;
    let key = AzureKey { kind: AzureKeyKind::Shared, secret: AZURITE_KEY.into() };
    let archiving = azure(&format!("http://{}:{}", service.container, service.port), AZURITE_ACCOUNT, Some(key))?;
    let shop = Archived::of(service, archiving).await?;
    let container = shop.own.container();
    docker(&["exec", "--detach", "--user=postgres", &container, "bash", "-c", HELD, "bash", &shop.archiving.stanza.to_string()], "")?;
    docker(&["exec", &container, "timeout", "60", "sh", "-c", "until test -e /tmp/held; do sleep 0.1; done"], "")?;
    let (full, incremental) = (shop.back_up(None).await?, shop.back_up(Some(BackupKind::Incremental)).await?);
    let archive = shop.archive().await?;
    let intervals = archive.intervals().map(|interval| (interval.is_current, interval.backups)).collect::<Vec<_>>();
    assert_eq!(intervals, [(true, vec![&full, &incremental])], "{archive:?}");
    Ok(())
}
