use core::{iter, net::Ipv4Addr, num::NonZero, time::Duration};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};

use aws_sdk_s3::primitives::ByteStream;
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountTmpfsOptions, MountType};
use rstest::rstest;
use secrecy::SecretString;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::{AccessKey, write_error};
use zirbana_accounts::{Provider, ProviderError};
use zirbana_docker::{ContainerSpec, Docker, Host, Label, Namespace, Project};
use zirbana_docker_tests::{Object, engine_socket, own};
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_object_storage::container::{Container, ContainerError, DiskSpace, Former, ServerConfig, Software, Storage};
use zirbana_object_storage::servers::{Desired, Engine, Management, Server};

use super::Failure;

// --- [VALUES] --------------------------------------------------------------------------

const DATA: &str = "/data";

const LIMIT: Duration = Duration::from_secs(90);

const MEBIBYTE: u64 = 1 << 20;

const FIRST: AccessKey<'static> = AccessKey { id: "first-administrator", secret: "first-secret-of-the-trial", session_token: None };
const SECOND: AccessKey<'static> = AccessKey { id: "second-administrator", secret: "second-secret-of-the-trial", session_token: None };
const THIRD: AccessKey<'static> = AccessKey { id: "third-administrator", secret: "third-secret-of-the-trial", session_token: None };

static NAMESPACE: Namespace = Namespace::new("zirbana-object-storage-tests");

// --- [FIXTURES] ------------------------------------------------------------------------

struct Started {
    docker: Docker,
    id: String,
    engine: Engine,
    port: Option<NonZero<u16>>,
}

impl Started {
    async fn new(engine: Engine, image: &str, settings: &[(&str, &str)], disk: Option<u64>) -> Result<Self, Failure> {
        let project = Project::new(NAMESPACE.clone(), format!("server-{:012x}", Uuid::new_v4().as_u128() >> 80));
        own(None, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project.name)])?;
        let software = match engine {
            Engine::Seaweedfs => Software::Seaweedfs { administrator: FIRST, former: None, memory_target: None },
            Engine::Rustfs => Software::Rustfs,
        };
        let encryption_key = SecretString::from("bm90LWEtc2VjcmV0LWJ1dC0zMi1ieXRlcy1sb25nISE=");
        let settings = settings.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
        let config = ServerConfig { software, encryption_key: &encryption_key, storage: Storage::Disposable, settings, .. };
        let port = NonZero::new(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port());
        let spec = config.container(&project, "store", zirbana_docker_tests::image(image)?.parse()?, port)?;
        let spec = match disk {
            Some(size) => on_disk(spec, size),
            None => spec,
        };
        let docker = Docker::connect(Host::socket(engine_socket()?))?;
        let id = Box::pin(docker.converge(&spec)).await.map_err(|failures| format!("{failures:?}"))?;
        Ok(Self { docker, id, engine, port })
    }

    fn container(&self) -> Container<'_> { Container { docker: &self.docker, namespace: &NAMESPACE, name: &self.id, engine: self.engine, .. } }
}

fn on_disk(spec: ContainerSpec, size: u64) -> ContainerSpec {
    let options = MountTmpfsOptions { size_bytes: i64::try_from(size).ok(), mode: Some(0o1777), ..MountTmpfsOptions::default() };
    let memory = Mount { target: Some(DATA.to_owned()), typ: Some(MountType::TMPFS), tmpfs_options: Some(options), ..Mount::default() };
    let host = HostConfig { mounts: Some(vec![memory]), ..spec.body.0.host_config.unwrap_or_default() };
    ContainerSpec { body: ContainerCreateBody { host_config: Some(host), ..spec.body.0 }.into(), ..spec }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, "seaweedfs", "s3.domainName")]
#[case::rustfs(Engine::Rustfs, "rustfs", "RUSTFS_SERVER_DOMAINS")]
#[tokio::test]
async fn a_server_answers_for_its_buckets_below_the_domain_of_a_setting(#[case] engine: Engine, #[case] image: &str, #[case] setting: &str) -> Result<(), Failure> {
    let started = Started::new(engine, image, &[(setting, "store.test")], None).await?;
    let container = started.container();
    container.change_administrator(FIRST, None, LIMIT).await?;
    let filling = async |server: Server| {
        let desired = Desired { buckets: [("files", Management::Create(BucketSpec { public: true, ..BucketSpec::default() }))].into(), ..Desired::default() };
        let failures = server.apply(server.plan(&desired, NonZero::<usize>::MIN).await?, NonZero::<usize>::MIN).await;
        failures.into_errors().next().map_or(Ok(()), Err)?;
        server.storage().s3().put_object().bucket("files").key("row").body(ByteStream::from_static(b"contents of the row")).send().await?;
        Ok::<_, Failure>(())
    };
    container.connected(FIRST, LIMIT, filling).await?;

    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, started.port.ok_or("a free port")?.get()))?;
    stream.set_read_timeout(Some(LIMIT))?;
    write!(stream, "GET /row HTTP/1.1\r\nhost: files.store.test\r\nconnection: close\r\n\r\n")?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    assert!(answer.ends_with("contents of the row"), "the path alone names no bucket: {answer}");
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, "seaweedfs")]
#[case::rustfs(Engine::Rustfs, "rustfs")]
#[tokio::test]
async fn an_administrator_takes_over_and_the_former_one_ends_when_told(#[case] engine: Engine, #[case] image: &str) -> Result<(), Failure> {
    let started = Started::new(engine, image, &[], None).await?;
    let container = started.container();
    let enters = async |key: AccessKey<'static>| container.connected(key, LIMIT, async |server: Server| Ok::<_, ContainerError>(server.storage().bucket_names().await?)).await.is_ok();
    container.change_administrator(FIRST, None, LIMIT).await?;
    assert_eq!([enters(FIRST).await, enters(SECOND).await], [true, false], "a new server knows the administrator of its configuration");
    for (step, former, entering) in [
        ("the second one enters", Former::Overlapping(FIRST), [true, true]),
        ("the first one ends", Former::Retired(FIRST), [false, true]),
        ("it ended already", Former::Retired(FIRST), [false, true]),
        ("it comes back", Former::Overlapping(FIRST), [true, true]),
    ] {
        container.change_administrator(SECOND, Some(former), LIMIT).await?;
        assert_eq!([enters(FIRST).await, enters(SECOND).await], entering, "{step}");
    }
    container.change_administrator(THIRD, Some(Former::Retired(FIRST)), LIMIT).await?;
    assert_eq!([enters(FIRST).await, enters(SECOND).await, enters(THIRD).await], [false, false, true], "an administrator nobody names any more ends too");
    assert_eq!(container.credentials().await?.administrator.map(|(id, _)| id), (engine == Engine::Seaweedfs).then(|| THIRD.id.to_owned()), "what the container tells of its administrator");
    Ok(())
}

#[rstest]
#[case::seaweedfs(Engine::Seaweedfs, "seaweedfs")]
#[case::rustfs(Engine::Rustfs, "rustfs")]
#[tokio::test]
async fn a_server_that_finds_no_room_for_a_write_tells_what_is_free_on_its_disk(#[case] engine: Engine, #[case] image: &str) -> Result<(), Failure> {
    let started = Started::new(engine, image, &[], Some(256 * MEBIBYTE)).await?;
    let container = started.container();
    container.change_administrator(FIRST, None, LIMIT).await?;
    let write = async |key: &str, size: u64| {
        let body = ByteStream::from(iter::repeat_with(|| Uuid::new_v4().into_bytes()).flatten().take(usize::try_from(size)?).collect::<Vec<_>>());
        let writing = async |server: Server| {
            let written = server.storage().s3().put_object().bucket("files").key(key).body(body).send().await;
            Ok::<_, Failure>(written.map(drop).map_err(write_error(Provider::from(engine), "write the object"))?)
        };
        container.connected(FIRST, LIMIT * 2, writing).await
    };
    container.connected(FIRST, LIMIT, async |server: Server| Ok::<_, Failure>(server.create_bucket("files").await?)).await?;
    write("before", MEBIBYTE).await?;
    let DiskSpace { capacity, available } = container.disk_space().await?;
    assert_eq!(capacity.as_u64(), 256 * MEBIBYTE, "the disk of the server");

    let filling = format!("dd if=/dev/zero of={DATA}/filler bs=1M count={}", available.as_u64() / MEBIBYTE - 2);
    started.docker.output(&started.id, ExecConfig { cmd: Some(["sh", "-c", &filling].map(str::to_owned).into()), ..ExecConfig::default() }).await?;
    let refused = write("after", 16 * MEBIBYTE).await.err().ok_or("16 MiB nothing can compress fit on a disk with 2 MiB")?;
    let kind = refused.downcast_ref::<ProviderError>().map(ProviderError::kind);
    assert_eq!(kind, Some(ErrorKind::Other), "neither the caller nor its rights are to blame: {refused:?}");
    let left = container.disk_space().await?.available.as_u64();
    assert!(left < 4 * MEBIBYTE, "{left} bytes are left");
    Ok(())
}
