use core::future;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::env;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::process::{Output, Stdio};

use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, HostConfig, PortBinding};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, LogsOptions, RemoveContainerOptions, RemoveImageOptions};
use cargo_metadata::Message;
use cargo_metadata::camino::Utf8PathBuf;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::process::Command;
use tokio::task::JoinSet;
use tokio::time;
use zirbana_docker::{Docker, Project, labels, local, reached};
use zirbana_document::{Daemon, Keep, Os, Restart, SYSTEM, Scope, Start, decoded};
use zirbana_plan::{EngineHome, Own, Resources, Subfolder, kept, resolved};
use zirbana_supervisor::{Endpoint, Status, read_status};

use self::endpoint::guested;

pub(crate) mod endpoint;

pub(crate) fn succeeded(output: Output) -> io::Result<Output> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(io::Error::other(format!("exited {}: {}{}", output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))))
    }
}

#[expect(clippy::disallowed_methods, reason = "The engine's guest, its Lima folder, and its `limactl` live under the user's home, which no argument of a test carries")]
pub(crate) async fn home() -> io::Result<(TempDir, PathBuf)> {
    guested().await?;
    let (held, home) = (env::home_dir().ok_or_else(|| io::Error::other("no home holds the engine's folder"))?, TempDir::new()?);
    let guest: &[Own<'_>] = match SYSTEM {
        Os::Macos => &[Own::In(Subfolder::Lima), Own::Limactl],
        Os::Linux => &[],
    };
    stream::iter(guest)
        .then(async |&own| {
            let link = kept(EngineHome::User(home.path()), own);
            fs_err::tokio::create_dir_all(link.parent().ok_or_else(|| io::Error::other(format!("`{}` names no folder", link.display())))?).await?;
            fs_err::tokio::symlink(kept(EngineHome::User(&held), own), &link).await
        })
        .try_collect::<()>()
        .await?;
    let folder = home.path().join(".zirbana");
    Ok((home, folder))
}

#[expect(clippy::disallowed_methods, reason = "The engine's guest, its Lima folder, and its `limactl` live under the user's home, which no argument of a test carries")]
pub(crate) async fn local_docker() -> io::Result<Docker> {
    let socket = guested().await?;
    let home = env::home_dir().ok_or_else(|| io::Error::other("no home holds the engine's folder"))?;
    let docker = local(SYSTEM, EngineHome::User(&home)).await.map_err(io::Error::other)?;
    docker.ok_or_else(|| io::Error::other(format!("no Docker answers at {}", socket.display())))
}

pub(crate) async fn inner<T>(docker: &Docker, name: &str, image: &str, arguments: &[&str], work: impl AsyncFnOnce(&Docker) -> T) -> Result<T, Error> {
    const LISTENING: &[u8] = b"API listen on [::]:2375";
    const PORT: &str = "2375/tcp";
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let pulled = match docker.inspect_image(image).await {
        Ok(_) => Ok(false),
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(true),
        Err(error) => Err(error),
    }?;
    docker.create_image(Some(CreateImageOptions { from_image: Some(image.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
    match docker.remove_container(name, forced()).await {
        Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        Err(error) => Err(error),
    }?;
    let ran = async {
        let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: None };
        let host_config = HostConfig { privileged: Some(true), port_bindings: Some([(PORT.to_owned(), Some(vec![binding]))].into()), ..HostConfig::default() };
        let cmd = Some(arguments.iter().map(|&word| word.to_owned()).collect());
        let trial = Project::Fixture { label: name.parse().map_err(io::Error::other)?, own: None };
        let body = ContainerCreateBody {
            image: Some(image.to_owned()),
            cmd,
            env: Some(vec!["DOCKER_TLS_CERTDIR=".to_owned()]),
            labels: Some(labels(&trial)),
            host_config: Some(host_config),
            ..ContainerCreateBody::default()
        };
        docker.create_container(Some(CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        docker.start_container(name, None).await?;
        let said = docker.logs(name, Some(LogsOptions { follow: true, stdout: true, stderr: true, ..LogsOptions::default() }));
        let mut listening = said.try_skip_while(|said| future::ready(Ok(!said.as_ref().windows(LISTENING.len()).any(|window| window == LISTENING))));
        time::timeout(Duration::from_secs(60), listening.try_next()).await.map_err(io::Error::from)??.ok_or_else(|| io::Error::other(format!("{image} ended before it listened")))?;
        let ports = docker.inspect_container(name, None).await?.network_settings.and_then(|settings| settings.ports).unwrap_or_default();
        let published = ports.get(PORT).cloned().flatten().unwrap_or_default().into_iter().find_map(|published| published.host_port).ok_or_else(|| io::Error::other("Docker published no port"))?;
        let address = format!("127.0.0.1:{published}");
        let tries = stream::repeat(()).then(async |()| {
            time::sleep(Duration::from_millis(200)).await;
            TcpStream::connect(&address).await
        });
        let refused = |tried: &io::Result<TcpStream>| future::ready(matches!(tried, Err(refusal) if matches!(refusal.kind(), ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset)));
        time::timeout(Duration::from_secs(30), pin!(tries.skip_while(refused)).next()).await.map_err(io::Error::from)?.ok_or_else(|| io::Error::other("the published port took no connection"))??;
        let folder = tempfile::tempdir()?;
        let (listener, reached) = (UnixListener::bind(folder.path().join("docker.sock"))?, reached(&folder.path().join("docker.sock")).map_err(io::Error::other)?);
        let relay = async |mut unix: UnixStream, mut tcp: TcpStream| tokio::io::copy_bidirectional(&mut unix, &mut tcp).await;
        let relayed = async || -> io::Result<()> {
            let mut relays = JoinSet::new();
            stream::repeat(())
                .then(|()| listener.accept())
                .and_then(async |(unix, _)| Ok((unix, TcpStream::connect(&address).await?)))
                .try_for_each(|(unix, tcp)| {
                    relays.spawn(relay(unix, tcp));
                    future::ready(Ok(()))
                })
                .await
        };
        tokio::select! {
            ended = relayed() => Err(Error::from(ended.err().unwrap_or_else(|| io::Error::other("the relay ended")))),
            done = work(&reached) => Ok(done),
        }
    }
    .await;
    let removed = docker.remove_container(name, forced()).await;
    let unpulled = if pulled { docker.remove_image(image, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await.map(drop) } else { Ok(()) };
    let done = ran?;
    removed?;
    unpulled?;
    Ok(done)
}

pub(crate) fn daemons(system: Os, backend: &str, rows: &Value) -> io::Result<Vec<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>>> {
    let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": backend, "local": { "daemons": rows } });
    let Resources { containers: _, daemons, instances: _ } =
        resolved(&decoded(document.to_string().as_bytes()).map_err(io::Error::other)?, system).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    Ok(daemons)
}

pub(crate) fn daemon(system: Os, backend: &str, rows: &Value) -> io::Result<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>> {
    let [daemon] = <[_; 1]>::try_from(daemons(system, backend, rows)?).map_err(|daemons| io::Error::other(format!("one daemon resolved, where {} were", daemons.len())))?;
    Ok(daemon)
}

pub(crate) async fn settled(system: Os, scope: Scope, name: &str, holds: impl Fn(&Status) -> bool) -> io::Result<Status> {
    let tries = stream::repeat(()).enumerate().then(async |(attempt, ())| {
        futures::future::OptionFuture::from((attempt > 0).then(|| time::sleep(Duration::from_secs(1)))).await;
        let last = read_status(Endpoint::Here(system), scope, name).await.map_err(io::Error::other)?.status;
        io::Result::Ok((attempt, last))
    });
    let found = tries.skip_while(|answer| future::ready(matches!(answer, Ok((attempt, last)) if *attempt < 10 && !holds(last))));
    let (attempt, last) = pin!(found).select_next_some().await?;
    if attempt < 10 || holds(&last) { Ok(last) } else { Err(io::Error::new(ErrorKind::TimedOut, format!("{name} under {scope:?} reached no awaited status in ten seconds, last {last:?}"))) }
}

pub(crate) fn awaited<T>(seconds: u16, mut read: impl FnMut() -> io::Result<T>, holds: impl Fn(&T) -> bool) -> io::Result<T> {
    (0..=seconds)
        .find_map(|attempt| {
            (attempt > 0).then(|| std::thread::sleep(Duration::from_secs(1)));
            read().map(|value| (attempt == seconds || holds(&value)).then_some(value)).transpose()
        })
        .ok_or(ErrorKind::TimedOut)?
}

pub(crate) async fn built(name: &str, arguments: &[&str], variables: impl IntoIterator<Item = (String, PathBuf)>) -> io::Result<Utf8PathBuf> {
    let cargo = Command::new(env!("CARGO"))
        .arg("build")
        .args(arguments)
        .args(["--message-format", "json-render-diagnostics"])
        .envs(variables)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .await?;
    let messages = Message::parse_stream(succeeded(cargo)?.stdout.as_slice()).collect::<io::Result<Vec<_>>>()?;
    let mut executables = messages.into_iter().filter_map(|message| match message {
        Message::CompilerArtifact(artifact) if artifact.target.name == name => artifact.executable,
        _ => None,
    });
    executables.next_back().ok_or_else(|| io::Error::other(format!("cargo built no executable of `{name}`")))
}

pub(crate) fn musl(name: &str, arguments: &[&str]) -> io::Result<Utf8PathBuf> {
    let folder = tempfile::tempdir()?;
    let arch = env::consts::ARCH;
    let target = format!("{arch}-unknown-linux-musl");
    let wrappers = [
        (
            "cc",
            format!("#!/bin/sh\nfor word; do shift; case \"$word\" in --target=*) ;; *) set -- \"$@\" \"$word\" ;; esac; done\nexec zig cc -target {arch}-linux-musl -fno-sanitize=undefined \"$@\"\n"),
        ),
        ("ar", "#!/bin/sh\nexec zig ar \"$@\"\n".to_owned()),
    ];
    wrappers.iter().try_for_each(|(wrapper, text)| {
        fs_err::write(folder.path().join(wrapper), text)?;
        fs_err::set_permissions(folder.path().join(wrapper), std::os::unix::fs::PermissionsExt::from_mode(0o755))
    })?;
    let variables = [
        (format!("CARGO_TARGET_{}_LINKER", target.to_uppercase().replace('-', "_")), PathBuf::from("rust-lld")),
        (format!("CC_{}", target.replace('-', "_")), folder.path().join("cc")),
        (format!("AR_{}", target.replace('-', "_")), folder.path().join("ar")),
    ];
    let arguments = [arguments, &["--target", &target]].concat();
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(built(name, &arguments, variables))
}
