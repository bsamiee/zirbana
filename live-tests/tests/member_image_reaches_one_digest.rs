//! Trial [38] of `docs/ARCHITECTURE.md` section 09: the catalog's PostgreSQL Dockerfile, built through the driver's quiet `/build` with the
//! `moby` exporter's options of decision 482 and `SOURCE_DATE_EPOCH`, reaches one platform manifest digest on each build, which a changed input
//! moves; one index made of that manifest and pushed to two registries is pulled from each by that digest, the second with the first stopped,
//! and a container created by `sha256:<digest>` names it (decisions 482 and 508); and Docker's older image store, where an image's id is its
//! config digest, names a pulled image by that digest and finds none by the manifest's.
//!
//! The registries are `registry:3` containers named `zirbana-trial-image-<case>-<letter>`, published on `127.0.0.1`, and the older store is
//! Docker 29.10.0, the release `crates/drivers/src/docker/docker.pin` names, run with `--storage-driver=overlay2` as
//! `zirbana-trial-image-older-docker`. The index is made by `docker buildx imagetools create`, the release's merge (`research/phase-06-plan.md`
//! gap [04.1][13]). Each case removes what a killed run left under its names before it starts, and its containers with their volumes, its
//! network, and each tag it made before it asserts. A build the case makes writes its time, and the index case the sizes it read.

use core::future;
use core::pin::pin;
use core::time::Duration;
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::Arc;

use bollard::errors::Error;
use bollard::exec::{CreateExecOptions, StartExecResults};
use bollard::models::{ContainerCreateBody, HostConfig, NetworkCreateRequest, PortBinding};
use bollard::query_parameters::{BuildImageOptions, CreateContainerOptions, CreateImageOptions, LogsOptions, PushImageOptions, RemoveContainerOptions, RemoveImageOptions, TagImageOptions};
use bollard::{API_DEFAULT_VERSION, BollardRequest, Docker};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use hyper::client::conn::http1;
use hyper::header::{HOST, HeaderValue};
use hyper::http::uri::PathAndQuery;
use hyper::{Request, Uri};
use hyper_util::rt::TokioIo;
use rstest::rstest;
use tokio::io::AsyncWriteExt as _;
use tokio::net::{TcpStream, UnixStream};
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_drivers::docker::{built, digest};

/// The commit time of the repository's `HEAD` on 2026-11-24, standing for a release commit's.
const EPOCH: u64 = 1_795_573_162;
/// The repository each registry holds the image under.
const REPOSITORY: &str = "zirbana-trial-image-postgres";

/// The layers of an OCI image manifest, which a pull downloads.
#[derive(Debug, serde::Deserialize)]
struct Manifest {
    layers: Vec<Layer>,
}

/// One layer of a manifest, by its compressed size.
#[derive(Debug, serde::Deserialize)]
struct Layer {
    size: u64,
}

/// Docker of the `docker` program's current context through the engine's transport (`zirbana_drivers::docker::reached`), which adds to each
/// `/build` the `moby` exporter's options of decision 482 as the raw query value `bollard-stubs` types no field for (open row 173).
async fn docker() -> Result<Docker, Error> {
    const HOST_NAME: &str = "api.moby.localhost";
    let outputs = Arc::<str>::from(serde_urlencoded::to_string([("outputs", r#"[{"Type":"moby","Attrs":{"rewrite-timestamp":"true","oci-mediatypes":"true","unpack":"false"}}]"#)])?);
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("docker context inspect ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    let host = str::from_utf8(&output.stdout)?.trim_end();
    let socket = Arc::<Path>::from(Path::new(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?));
    let transport = move |request: BollardRequest| {
        let (socket, outputs) = (Arc::clone(&socket), Arc::clone(&outputs));
        async move {
            let (mut head, body) = request.into_parts();
            let asked = head.uri.path_and_query().map_or("/", PathAndQuery::as_str);
            let query = if head.uri.path() == "/build" { format!("{asked}&{outputs}") } else { asked.to_owned() };
            head.uri = Uri::try_from(format!("/v{API_DEFAULT_VERSION}{query}"))?;
            head.headers.insert(HOST, HeaderValue::from_static(HOST_NAME));
            let (mut sender, connection) = http1::handshake(TokioIo::new(UnixStream::connect(&*socket).await?)).await?;
            #[cfg_attr(dylint_lib = "rasm_lints", expect(detached_task, reason = "It ends once its sender and the body bollard reads both drop"))]
            tokio::spawn(connection.with_upgrades());
            Ok(sender.send_request(Request::from_parts(head, body)).await?)
        }
    };
    // A quiet `/build` sends the head of its answer once the build ends, so the driver's 120 seconds (decision 397) end an amd64 build under
    // emulation, which takes about 140, and the trial waits 600.
    Docker::connect_with_custom_transport(transport, Some(format!("http://{HOST_NAME}")), 600, API_DEFAULT_VERSION)
}

/// Builds the catalog's Dockerfile for `platform`, or the daemon's own where empty, under `epoch` as `tag`, from nothing where `fresh`, and
/// returns the id the build answered, as the driver reads it, with the time the build took written out. The base is pulled for that platform
/// first, since a build with no session resolves none.
async fn build(docker: &Docker, tag: &str, platform: &str, epoch: u64, fresh: bool) -> Result<String, Error> {
    const DOCKERFILE: &str = include_str!("../../crates/catalog/src/postgres.Dockerfile");
    let base = DOCKERFILE.lines().filter_map(|line| line.strip_prefix("FROM ")).find(|from| from.contains('@')).ok_or_else(|| io::Error::other("the Dockerfile names no base by digest"))?;
    let pull = CreateImageOptions { from_image: Some(base.to_owned()), platform: platform.to_owned(), ..CreateImageOptions::default() };
    docker.create_image(Some(pull), None, None).try_collect::<Vec<_>>().await?;
    let began = Instant::now();
    let options = BuildImageOptions {
        t: Some(tag.to_owned()),
        platform: platform.to_owned(),
        nocache: fresh,
        buildargs: Some(HashMap::from([("SOURCE_DATE_EPOCH".to_owned(), epoch.to_string())])),
        ..BuildImageOptions::default()
    };
    let id = built(docker, options, DOCKERFILE.to_owned()).await.map_err(io::Error::other)?;
    let named = if platform.is_empty() { "the daemon's platform" } else { platform };
    tokio::io::stdout().write_all(format!("{tag} for {named} under {epoch}, fresh {fresh}: {id} in {:.1} s\n", began.elapsed().as_secs_f64()).as_bytes()).await?;
    Ok(id)
}

/// Removes the containers named `names` with their volumes, where they exist.
async fn removed(docker: &Docker, names: &[&str]) -> Result<(), Error> {
    for name in names {
        match docker.remove_container(name, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await {
            Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Removes the image `image` with every name it holds, where it exists.
async fn unpulled(docker: &Docker, image: &str) -> Result<(), Error> {
    match docker.remove_image(image, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await {
        Ok(_) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Starts `body` as the container `name`, waits until its log holds `said`, and returns the port it publishes for `port`, where it publishes one.
async fn started(docker: &Docker, name: &str, body: ContainerCreateBody, said: &[u8], port: Option<&str>) -> Result<Option<String>, Error> {
    docker.create_container(Some(CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() }), body).await?;
    docker.start_container(name, None).await?;
    let logs = docker.logs(name, Some(LogsOptions { follow: true, stdout: true, stderr: true, ..LogsOptions::default() }));
    let mut waiting = logs.try_skip_while(|line| future::ready(Ok(!line.as_ref().windows(said.len()).any(|window| window == said))));
    time::timeout(Duration::from_secs(60), waiting.try_next())
        .await
        .map_err(io::Error::from)??
        .ok_or_else(|| io::Error::other(format!("{name} ended before its log said {}", String::from_utf8_lossy(said))))?;
    let ports = docker.inspect_container(name, None).await?.network_settings.and_then(|settings| settings.ports).unwrap_or_default();
    Ok(port.and_then(|port| ports.get(port).cloned().flatten()).unwrap_or_default().into_iter().find_map(|published| published.host_port))
}

/// Starts `registry:3` as `name` on `network`, published on `127.0.0.1`, and returns the address this computer reaches it at once a connection
/// is taken there, since Lima forwards a published port to the Mac a moment after the container listens.
async fn registry(docker: &Docker, name: &str, network: &str) -> Result<String, Error> {
    /// `registry:3` by the digest Docker Hub served on 2026-11-24.
    const REGISTRY: &str = "registry@sha256:82f6ff4a7f982960c8aa51617fea3aabc485df6e55cce80d22deb1de36f1bc3c";
    let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: None };
    let host_config = HostConfig { network_mode: Some(network.to_owned()), port_bindings: Some([("5000/tcp".to_owned(), Some(vec![binding]))].into()), ..HostConfig::default() };
    let body = ContainerCreateBody { image: Some(REGISTRY.to_owned()), host_config: Some(host_config), ..ContainerCreateBody::default() };
    let port = started(docker, name, body, b"listening on [::]:5000", Some("5000/tcp")).await?.ok_or_else(|| io::Error::other(format!("{name} published no port")))?;
    let address = format!("127.0.0.1:{port}");
    let tries = stream::repeat(()).then(async |()| {
        time::sleep(Duration::from_millis(200)).await;
        TcpStream::connect(&address).await
    });
    let refused = |tried: &io::Result<TcpStream>| future::ready(matches!(tried, Err(refusal) if matches!(refusal.kind(), ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset)));
    time::timeout(Duration::from_secs(30), pin!(tries.skip_while(refused)).next()).await.map_err(io::Error::from)?.ok_or_else(|| io::Error::other(format!("{address} took no connection")))??;
    Ok(address)
}

/// Tags the image `id` as `<address>/<REPOSITORY>:<tag>` and pushes it there.
async fn pushed(docker: &Docker, id: &str, address: &str, tag: &str) -> Result<(), Error> {
    let repository = format!("{address}/{REPOSITORY}");
    docker.tag_image(id, Some(TagImageOptions { repo: Some(repository.clone()), tag: Some(tag.to_owned()) })).await?;
    docker.push_image(&repository, Some(PushImageOptions { tag: Some(tag.to_owned()), ..PushImageOptions::default() }), None).try_collect::<Vec<_>>().await.map(drop)
}

#[rstest]
#[case::arm64("linux/arm64")]
#[case::amd64("linux/amd64")]
#[tokio::test]
async fn two_builds_reach_one_platform_manifest_digest_that_a_changed_input_moves(#[case] platform: &str) -> Result<(), Error> {
    let docker = docker().await?;
    let tags = ["first", "second", "moved"].map(|build| format!("{REPOSITORY}:{}-{build}", platform.replace('/', "-")));
    let [first_tag, second_tag, moved_tag] = &tags;
    let outcome = async {
        let first = build(&docker, first_tag, platform, EPOCH, true).await?;
        let descriptor = docker.inspect_image(first_tag).await?.descriptor.map(|descriptor| (descriptor.media_type, descriptor.digest));
        let second = build(&docker, second_tag, platform, EPOCH, true).await?;
        let moved = build(&docker, moved_tag, platform, EPOCH + 1, false).await?;
        Ok::<_, Error>((first, descriptor, second, moved))
    }
    .await;
    for tag in &tags {
        unpulled(&docker, tag).await?;
    }
    let (first, descriptor, second, moved) = outcome?;
    assert_eq!(descriptor, Some((Some("application/vnd.oci.image.manifest.v1+json".to_owned()), Some(first.clone()))), "decision 482: the build answers the digest of its one platform's OCI manifest");
    assert_eq!(second, first, "decision 482: a second build from nothing under the same inputs reaches the first build's digest");
    assert_ne!(moved, first, "a build whose `SOURCE_DATE_EPOCH` is one second later reaches another digest, so the equality above can fail");
    Ok(())
}

#[tokio::test]
async fn one_index_in_two_registries_is_pulled_from_each_by_its_platform_manifest_digest() -> Result<(), Error> {
    const NETWORK: &str = "zirbana-trial-image-index";
    const CREATED: &str = "zirbana-trial-image-index-created";
    let (docker, tag) = (docker().await?, format!("{REPOSITORY}:index"));
    let (first, second) = ("zirbana-trial-image-index-a", "zirbana-trial-image-index-b");
    removed(&docker, &[CREATED, first, second]).await?;
    match docker.remove_network(NETWORK).await {
        Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {}
        Err(error) => return Err(error),
    }
    let id = build(&docker, &tag, "", EPOCH, false).await?;
    // The image id Docker holds after a pull of `reference` alone, with every name the image held removed first.
    let pulled = async |reference: &str| {
        unpulled(&docker, &id).await?;
        docker.create_image(Some(CreateImageOptions { from_image: Some(reference.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
        Ok::<_, Error>(docker.inspect_image(reference).await?.id)
    };
    let outcome = async {
        docker.create_network(NetworkCreateRequest { name: NETWORK.to_owned(), ..NetworkCreateRequest::default() }).await?;
        let (one, two) = (registry(&docker, first, NETWORK).await?, registry(&docker, second, NETWORK).await?);
        pushed(&docker, &id, &one, "built").await?;
        let merged = Command::new("docker")
            .args(["buildx", "imagetools", "create", "--tag", &format!("{one}/{REPOSITORY}:index"), "--tag", &format!("{two}/{REPOSITORY}:index"), &format!("{one}/{REPOSITORY}@{id}")])
            .output()
            .await?;
        merged.status.success().ok_or_else(|| io::Error::other(format!("imagetools create ended with {}: {}", merged.status, String::from_utf8_lossy(&merged.stderr))))?;
        let index = async |address: &str| digest(&docker, &format!("{address}/{REPOSITORY}:index")).await.map_err(io::Error::other);
        let indexes = (index(&one).await?, index(&two).await?);
        let raw = Command::new("docker").args(["buildx", "imagetools", "inspect", "--raw", &format!("{one}/{REPOSITORY}@{id}")]).output().await?;
        let Manifest { layers } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&raw.stdout)).map_err(io::Error::other)?;
        let from_first = pulled(&format!("{one}/{REPOSITORY}@{id}")).await?;
        docker.stop_container(first, None).await?;
        let from_second = pulled(&format!("{two}/{REPOSITORY}@{id}")).await?;
        let body = ContainerCreateBody { image: Some(id.clone()), ..ContainerCreateBody::default() };
        docker.create_container(Some(CreateContainerOptions { name: Some(CREATED.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        let created = docker.inspect_container(CREATED, None).await?;
        let compressed = layers.iter().map(|Layer { size }| size).sum::<u64>();
        tokio::io::stdout().write_all(format!("{id}: index {} in both, layers {compressed} bytes compressed\n", indexes.0).as_bytes()).await?;
        Ok::<_, Error>((indexes, from_first, from_second, (created.config.and_then(|config| config.image), created.image)))
    }
    .await;
    let swept = removed(&docker, &[CREATED, first, second]).await;
    let unnetworked = docker.remove_network(NETWORK).await;
    unpulled(&docker, &id).await?;
    let ((index_one, index_two), from_first, from_second, created) = outcome?;
    swept?;
    unnetworked?;
    assert_eq!(index_two, index_one, "decision 482: one index, pushed unchanged to two registries, holds one digest in both");
    assert_eq!(
        (from_first, from_second),
        (Some(id.clone()), Some(id.clone())),
        "decision 482: a pull by the platform manifest digest from each registry, the second with the first stopped, holds the image at that id"
    );
    assert_eq!(created, (Some(id.clone()), Some(id)), "decisions 214 and 482: a container created by `sha256:<digest>` names that digest as its image");
    Ok(())
}

#[tokio::test]
async fn the_older_image_store_names_a_pulled_image_by_its_config_digest_and_not_its_manifest_digest() -> Result<(), Error> {
    const NETWORK: &str = "zirbana-trial-image-older";
    const STORE: &str = "zirbana-trial-image-older-docker";
    const HELD: &str = "zirbana-trial-image-older-registry";
    /// `docker:29.10.0-dind` by the digest Docker Hub served on 2026-11-24.
    const OLDER: &str = "docker@sha256:4bbc7223f81db790097c6dea42fb93e05b8fead4f0431fbe6ccaba6e8473201c";
    let (docker, tag) = (docker().await?, format!("{REPOSITORY}:older"));
    // Runs `command` in the older store's container, and returns its exit code and what it wrote.
    let ran = async |command: &[&str]| {
        let options = CreateExecOptions { cmd: Some(command.to_vec()), attach_stdout: Some(true), attach_stderr: Some(true), ..CreateExecOptions::default() };
        let exec = docker.create_exec(STORE, options).await?;
        let said = match docker.start_exec(&exec.id, None).await? {
            StartExecResults::Attached { output, input: _ } => output.map_ok(|frame| String::from_utf8_lossy(&frame.into_bytes()).into_owned()).try_collect::<String>().await?,
            StartExecResults::Detached => String::new(),
        };
        Ok::<_, Error>((docker.inspect_exec(&exec.id).await?.exit_code, said))
    };
    removed(&docker, &[STORE, HELD]).await?;
    match docker.remove_network(NETWORK).await {
        Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {}
        Err(error) => return Err(error),
    }
    docker.create_image(Some(CreateImageOptions { from_image: Some(OLDER.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
    let id = build(&docker, &tag, "", EPOCH, false).await?;
    let outcome = async {
        let config = docker
            .inspect_image(&id)
            .await?
            .descriptor
            .and_then(|descriptor| descriptor.annotations?.remove("config.digest"))
            .ok_or_else(|| io::Error::other("the image's descriptor names no config"))?;
        docker.create_network(NetworkCreateRequest { name: NETWORK.to_owned(), ..NetworkCreateRequest::default() }).await?;
        pushed(&docker, &id, &registry(&docker, HELD, NETWORK).await?, "older").await?;
        let host_config = HostConfig { privileged: Some(true), network_mode: Some(NETWORK.to_owned()), ..HostConfig::default() };
        let arguments = ["--storage-driver=overlay2".to_owned(), format!("--insecure-registry={HELD}:5000")];
        let body = ContainerCreateBody {
            image: Some(OLDER.to_owned()),
            cmd: Some(arguments.to_vec()),
            env: Some(vec!["DOCKER_TLS_CERTDIR=".to_owned()]),
            host_config: Some(host_config),
            ..ContainerCreateBody::default()
        };
        started(&docker, STORE, body, b"API listen on /var/run/docker.sock", None).await?;
        let reference = format!("{HELD}:5000/{REPOSITORY}@{id}");
        let store = ran(&["docker", "info", "--format", "{{.Driver}} {{.DriverStatus}}"]).await?;
        let pull = ran(&["docker", "pull", "--quiet", &reference]).await?;
        let named = ran(&["docker", "image", "inspect", "--format", "{{.Id}}", &reference]).await?;
        let by_manifest = ran(&["docker", "create", &id]).await?;
        let by_config = ran(&["docker", "create", &config]).await?;
        Ok::<_, Error>((config, store, pull, named, by_manifest, by_config))
    }
    .await;
    let swept = removed(&docker, &[STORE, HELD]).await;
    let unnetworked = docker.remove_network(NETWORK).await;
    unpulled(&docker, &id).await?;
    let (config, store, pull, named, by_manifest, by_config) = outcome?;
    swept?;
    unnetworked?;
    assert_eq!(store.0, Some(0), "Docker 29.10.0 runs its older store: {}", store.1);
    assert!(store.1.starts_with("overlay2 ") && !store.1.contains("io.containerd.snapshotter"), "Docker 29.10.0 under `--storage-driver=overlay2` holds images in the graph driver: {}", store.1);
    assert_eq!(pull.0, Some(0), "the older store pulls the platform manifest's digest from the registry: {}", pull.1);
    assert_eq!(named, (Some(0), format!("{config}\n")), "the older store names the image it pulled by its config digest, {config}, where the containerd store names it {id}");
    assert_eq!(by_manifest, (Some(1), format!("Error response from daemon: No such image: {id}\n")), "the older store finds no image by `sha256:<platform manifest digest>`, against decision 482");
    assert_eq!(by_config.0, Some(0), "the older store creates a container by `sha256:<config digest>`: {}", by_config.1);
    Ok(())
}
