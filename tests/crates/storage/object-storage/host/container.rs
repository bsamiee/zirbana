use core::{iter, net::Ipv4Addr, num::NonZero, time::Duration};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};

use aws_sdk_s3::primitives::ByteStream;
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountTmpfsOptions, MountType};
use http::StatusCode;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana_accounts::aws_sdk::{AccessKey, write_error};
use zirbana_accounts::{Provider, ProviderError};
use zirbana_docker::{ContainerSpec, Docker, Host, Label, Namespace, Project, ProjectClient};
use zirbana_docker_tests::{Object, engine_socket, own};
use zirbana_object_storage::buckets::{BucketSpec, Versions};
use zirbana_object_storage::container::{Container, DiskSpace, ServerConfig, Storage};
use zirbana_object_storage::servers::{Desired, Engine, Management, Server};
use zirbana_object_storage::{Endpoint, REGION};

use super::Failure;

// --- [VALUES] --------------------------------------------------------------------------

const DATA: &str = "/data";

const LIMIT: Duration = Duration::from_secs(90);

const ENCRYPTION_KEY: &str = "bm90LWEtc2VjcmV0LWJ1dC0zMi1ieXRlcy1sb25nISE=";

const MEBIBYTE: u64 = 1 << 20;

// --- [FIXTURES] ------------------------------------------------------------------------

struct Started {
    docker: ProjectClient,
    name: String,
    engine: Engine,
    port: Option<NonZero<u16>>,
}

impl Started {
    async fn new(engine: Engine, settings: &[(&str, &str)], disk: Option<u64>) -> Result<Self, Failure> {
        let project = Project::new(Namespace::new("zirbana-object-storage-tests"), format!("server-{:012x}", Uuid::new_v4().as_u128() >> 80));
        own(None, &[Object::Labelled(&project.namespace.key(Label::Project), &project.name)])?;
        let encryption_key = SecretString::from(ENCRYPTION_KEY);
        let settings = settings.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
        let config = ServerConfig { engine, encryption_key: &encryption_key, storage: Storage::Disposable, settings, .. };
        let image = match engine {
            Engine::Seaweedfs => "seaweedfs",
            Engine::Rustfs => "rustfs",
        };
        let port = NonZero::new(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port());
        let spec = config.container(&project, "store", zirbana_docker_tests::image(image)?.parse()?, port)?;
        let spec = match disk {
            Some(size) => on_disk(spec, size),
            None => spec,
        };
        let docker = Docker::connect(Host::socket(engine_socket()?))?.project(&project, NonZero::<usize>::MIN);
        let name = spec.name.clone();
        Box::pin(docker.converge(&spec.into())).await?;
        Ok(Self { docker, name, engine, port })
    }

    fn container(&self) -> Container<'_> { Container { docker: &self.docker, name: &self.name, engine: self.engine, .. } }
}

fn on_disk(spec: ContainerSpec, size: u64) -> ContainerSpec {
    let options = MountTmpfsOptions { size_bytes: i64::try_from(size).ok(), mode: Some(0o1777), ..MountTmpfsOptions::default() };
    let memory = Mount { target: Some(DATA.to_owned()), typ: Some(MountType::TMPFS), tmpfs_options: Some(options), ..Mount::default() };
    let host = HostConfig { mounts: Some(vec![memory]), ..spec.body.0.host_config.unwrap_or_default() };
    ContainerSpec { body: ContainerCreateBody { host_config: Some(host), ..spec.body.0 }.into(), ..spec }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, "s3.domainName")]
#[case::rustfs(Engine::Rustfs, "RUSTFS_SERVER_DOMAINS")]
#[tokio::test]
async fn a_container_answers_below_its_domain_and_admits_its_own_root_alone_after_a_restart_too(#[case] engine: Engine, #[case] setting: &str) -> Result<(), Failure> {
    let started = Started::new(engine, &[(setting, "store.test")], None).await?;
    let (container, port) = (started.container(), started.port.ok_or("a free port")?);
    let filling = async |server: Server| {
        let desired = Desired { buckets: [("files", Management::Create(BucketSpec { public: true, ..BucketSpec::default() }))].into(), ..Desired::default() };
        server.converge(&desired, NonZero::<usize>::MIN).await?;
        server.storage().s3().put_object().bucket("files").key("row").body(ByteStream::from_static(b"contents of the row")).send().await?;
        Ok::<_, Failure>(())
    };
    container.with_server(LIMIT, filling).await?;
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port.get()))?;
    stream.set_read_timeout(Some(LIMIT))?;
    write!(stream, "GET /row HTTP/1.1\r\nhost: files.store.test\r\nconnection: close\r\n\r\n")?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    assert!(answer.ends_with("contents of the row"), "the path alone names no bucket: {answer}");

    started.docker.restart(&started.name).await?;
    let running = started.docker.container(&started.name).await?.ok_or("the container is gone")?;
    Box::pin(started.docker.wait_ready_as_recorded(&running)).await?;
    let buckets = container.with_server(LIMIT, async |server: Server| Ok::<_, Failure>(server.storage().bucket_names().await?)).await?;
    assert_eq!(buckets, ["files".to_owned()].into(), "the container keeps its root login");
    let endpoint = Endpoint::new(&format!("http://{}:{port}", Ipv4Addr::LOCALHOST), REGION);
    let guessed = Server::connect(engine, &endpoint, AccessKey { id: "Administrator", secret: "guessed", session_token: None }, LIMIT);
    let refused = guessed.storage().bucket_names().await.err().and_then(|error| error.status());
    assert_eq!(refused, Some(StatusCode::FORBIDDEN), "the name of the root is known, and its password is not");
    assert_eq!(container.encryption_key().await?.expose_secret(), ENCRYPTION_KEY, "the key that objects are encrypted with");
    Ok(())
}

#[tokio::test]
async fn a_server_deletes_what_is_older_than_the_declared_days_and_keeps_the_rest() -> Result<(), Failure> {
    const SHORT_DAYS: [(&str, &str); 4] = [("RUSTFS_ILM_DEBUG_DAY_SECS", "2"), ("RUSTFS_ILM_PROCESS_TIME", "1"), ("RUSTFS_SCANNER_CYCLE", "1"), ("RUSTFS_SCANNER_START_DELAY_SECS", "0")];
    let started = Started::new(Engine::Rustfs, &SHORT_DAYS, None).await?;
    let expiring = async |server: Server| -> Result<(), Failure> {
        let kept_for = |days| Management::Create(BucketSpec { versions: Versions::Enabled, expiration_days: NonZero::new(days), ..BucketSpec::default() });
        server.converge(&Desired { buckets: [("day", kept_for(1)), ("year", kept_for(365))].into(), ..Desired::default() }, NonZero::<usize>::MIN).await?;
        let s3 = server.storage().s3();
        for bucket in ["day", "year"] {
            s3.put_object().bucket(bucket).key("row").body(ByteStream::from_static(b"row")).send().await?;
        }
        while !s3.list_object_versions().bucket("day").send().await?.versions().is_empty() {
            sleep(Duration::from_millis(100)).await;
        }
        assert!(server.storage().head_object("year", "row", None).await?.is_some(), "an object of the same age whose bucket keeps it for longer");
        Ok(())
    };
    timeout(LIMIT, started.container().with_server(LIMIT, expiring)).await.map_err(|_| "an object is still there long after its last day")?
}

#[rstest]
#[tokio::test]
async fn a_server_that_finds_no_room_for_a_write_tells_what_is_free_on_its_disk(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Failure> {
    let started = Started::new(engine, &[], Some(256 * MEBIBYTE)).await?;
    let container = started.container();
    let write = async |key: &str, size: u64| {
        let body = ByteStream::from(iter::repeat_with(|| Uuid::new_v4().into_bytes()).flatten().take(usize::try_from(size)?).collect::<Vec<_>>());
        let writing = async |server: Server| {
            let written = server.storage().s3().put_object().bucket("files").key(key).body(body).send().await;
            Ok::<_, Failure>(written.map(drop).map_err(write_error(Provider::from(engine)))?)
        };
        container.with_server(LIMIT * 2, writing).await
    };
    container.with_server(LIMIT, async |server: Server| Ok::<_, Failure>(server.create_bucket("files").await?)).await?;
    write("before", MEBIBYTE).await?;
    let DiskSpace { capacity, available } = container.disk_space().await?;
    assert_eq!(capacity, 256 * MEBIBYTE, "the disk of the server");

    let filling = format!("dd if=/dev/zero of={DATA}/filler bs=1M count={}", available / MEBIBYTE - 2);
    started.docker.output(&started.name, ExecConfig { cmd: Some(["sh", "-c", &filling].map(str::to_owned).into()), ..ExecConfig::default() }).await?;
    let refused = write("after", 16 * MEBIBYTE).await.err().ok_or("16 MiB nothing can compress fit on a disk with 2 MiB")?;
    let kind = refused.downcast_ref::<ProviderError>().map(ProviderError::kind);
    assert_eq!(kind, Some(ErrorKind::Other), "neither the caller nor its rights are to blame: {refused:?}");
    let left = container.disk_space().await?.available;
    assert!(left < 4 * MEBIBYTE, "{left} bytes are left");
    Ok(())
}
