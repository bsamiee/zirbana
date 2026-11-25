//! What the cases of this binary share: a program's exit read as a result, the daemon the `docker` program reaches and an older daemon run on
//! it, the daemons a backend's `local` resolves to, a reading and a job's status awaited, and a target Cargo builds in this workspace, the
//! engine or this binary for static musl Linux, by its executable, and a home whose engine endpoint is that daemon's socket.

use core::future;
use core::pin::pin;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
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
use zirbana_document::{Daemon, Scope, decoded};
use zirbana_drivers::docker::{Docker, reached};
use zirbana_drivers::supervisor::{On, observed_status};
use zirbana_planner::access::endpoint;
use zirbana_planner::supervisor::Status;
use zirbana_resolver::{Keep, Resources, resolved};
use zirbana_types::Os;

/// The output of a program that exited 0, or its exit and output as an error.
pub(crate) fn succeeded(output: Output) -> io::Result<Output> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(io::Error::other(format!("exited {}: {}{}", output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))))
    }
}

/// A home of its own whose engine folder's endpoint links to `socket`, and that folder.
pub(crate) async fn home(socket: &Path) -> io::Result<(TempDir, PathBuf)> {
    let home = TempDir::new()?;
    let folder = home.path().join(".zirbana");
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let endpoint = endpoint(system, &folder);
    if let Some(parent) = endpoint.parent().filter(|_| endpoint.starts_with(&folder)) {
        fs_err::tokio::create_dir_all(parent).await?;
        fs_err::tokio::symlink(socket, &endpoint).await?;
    }
    Ok((home, folder))
}

/// The socket of the daemon the `docker` program reaches, which its current context names: a Lima guest's or Colima's on a Mac.
pub(crate) async fn socket() -> io::Result<PathBuf> {
    let inspected = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).stdin(Stdio::null()).output().await?;
    let host = String::from_utf8(succeeded(inspected)?.stdout).map_err(io::Error::other)?;
    let host = host.trim_end();
    host.strip_prefix("unix://").map(PathBuf::from).ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))
}

/// Runs `work` against a daemon of the Docker image `image`, started on `docker` as the privileged container `name` with `arguments` and its
/// API port published on loopback, and reached through a socket of its own relayed to that port, one connection to the port for each of the
/// socket's. The container goes before the call returns, and the image with it where this call pulled it.
pub(crate) async fn inner<T>(docker: &Docker, name: &str, image: &str, arguments: &[&str], work: impl AsyncFnOnce(&Docker) -> T) -> Result<T, Error> {
    const LISTENING: &[u8] = b"API listen on [::]:2375";
    const PORT: &str = "2375/tcp";
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let pulled = match docker.inspect_image(image).await {
        Ok(_) => false,
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => true,
        Err(error) => return Err(error),
    };
    docker.create_image(Some(CreateImageOptions { from_image: Some(image.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
    match docker.remove_container(name, forced()).await {
        Ok(()) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {}
        Err(error) => return Err(error),
    }
    let ran = async {
        let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: None };
        let host_config = HostConfig { privileged: Some(true), port_bindings: Some([(PORT.to_owned(), Some(vec![binding]))].into()), ..HostConfig::default() };
        let cmd = Some(arguments.iter().map(|word| (*word).to_owned()).collect());
        let body = ContainerCreateBody { image: Some(image.to_owned()), cmd, env: Some(vec!["DOCKER_TLS_CERTDIR=".to_owned()]), host_config: Some(host_config), ..ContainerCreateBody::default() };
        docker.create_container(Some(CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        docker.start_container(name, None).await?;
        let said = docker.logs(name, Some(LogsOptions { follow: true, stdout: true, stderr: true, ..LogsOptions::default() }));
        let mut listening = said.try_skip_while(|said| future::ready(Ok(!said.as_ref().windows(LISTENING.len()).any(|window| window == LISTENING))));
        time::timeout(Duration::from_secs(60), listening.try_next()).await.map_err(io::Error::from)??.ok_or_else(|| io::Error::other(format!("{image} ended before it listened")))?;
        let ports = docker.inspect_container(name, None).await?.network_settings.and_then(|settings| settings.ports).unwrap_or_default();
        let published = ports.get(PORT).cloned().flatten().unwrap_or_default().into_iter().find_map(|published| published.host_port).ok_or_else(|| io::Error::other("Docker published no port"))?;
        let address = format!("127.0.0.1:{published}");
        // Lima forwards the published port to the Mac a moment after the daemon listens.
        let tries = stream::repeat(()).then(async |()| {
            time::sleep(Duration::from_millis(200)).await;
            TcpStream::connect(&address).await
        });
        let refused = |tried: &io::Result<TcpStream>| future::ready(matches!(tried, Err(refusal) if matches!(refusal.kind(), ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset)));
        time::timeout(Duration::from_secs(30), pin!(tries.skip_while(refused)).next()).await.map_err(io::Error::from)?.ok_or_else(|| io::Error::other("the published port took no connection"))??;
        let folder = tempfile::tempdir()?;
        let (listener, reached) = (UnixListener::bind(folder.path().join("docker.sock"))?, reached(&folder.path().join("docker.sock"))?);
        // Each connection to the socket is relayed by a connection of its own to the port, every relay ending when this future is dropped.
        let relay = async |mut unix: UnixStream, mut tcp: TcpStream| tokio::io::copy_bidirectional(&mut unix, &mut tcp).await;
        let relayed = async || -> io::Result<()> {
            let mut relays = JoinSet::new();
            loop {
                let (unix, _) = listener.accept().await?;
                relays.spawn(relay(unix, TcpStream::connect(&address).await?));
            }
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

/// The daemons of these rows of `backend`'s `local`, as `resolved` gives them on `system`.
pub(crate) fn daemons(system: Os, backend: &str, rows: &Value) -> io::Result<Vec<Daemon<Keep, Scope>>> {
    let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": backend, "local": { "daemons": rows } });
    let Resources { containers: _, daemons, instances: _ } =
        resolved(&decoded(document.to_string().as_bytes()).map_err(io::Error::other)?, system).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    Ok(daemons)
}

/// The one daemon these rows of `backend`'s `local` resolve to on `system`.
pub(crate) fn daemon(system: Os, backend: &str, rows: &Value) -> io::Result<Daemon<Keep, Scope>> {
    let [daemon] = <[_; 1]>::try_from(daemons(system, backend, rows)?).map_err(|daemons| io::Error::other(format!("one daemon resolved, where {} were", daemons.len())))?;
    Ok(daemon)
}

/// The first status of the job `name` under `scope` that `holds` accepts, read once a second for at most ten seconds, or a failure naming the
/// last one read.
pub(crate) async fn settled(system: Os, scope: Scope, name: &str, holds: impl Fn(&Status) -> bool) -> io::Result<Status> {
    let mut last = observed_status(On::Here, system, scope, name).await.map_err(io::Error::other)?;
    for _ in 0..10 {
        if holds(&last) {
            return Ok(last);
        }
        time::sleep(Duration::from_secs(1)).await;
        last = observed_status(On::Here, system, scope, name).await.map_err(io::Error::other)?;
    }
    if holds(&last) { Ok(last) } else { Err(io::Error::new(ErrorKind::TimedOut, format!("{name} under {scope:?} reached no awaited status in ten seconds, last {last:?}"))) }
}

/// The first reading that `holds` accepts, read once a second for at most `seconds`, or the last reading where none does.
pub(crate) fn awaited<T>(seconds: u16, mut read: impl FnMut() -> io::Result<T>, holds: impl Fn(&T) -> bool) -> io::Result<T> {
    let mut last = read()?;
    for _ in 0..seconds {
        if holds(&last) {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
        last = read()?;
    }
    Ok(last)
}

/// The executable of the target `name` that `cargo build` with `arguments` and `variables` makes in this workspace, read from Cargo's messages
/// (`docs/STANDARD.md` section 03 rows 05 and 33).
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

/// The executable `name` of the package and target `arguments` name, built for static musl Linux on this computer's architecture through
/// `rust-lld`, with zig as the C compiler and archiver `aws-lc-sys` reads (`docs/research/crates.md` section 10.10): this binary, for a case
/// that runs its ignored cases on a Linux guest or container, or the engine, for a case that installs its own copy on a machine.
pub(crate) fn musl(name: &str, arguments: &[&str]) -> io::Result<Utf8PathBuf> {
    let folder = tempfile::tempdir()?;
    let arch = std::env::consts::ARCH;
    let target = format!("{arch}-unknown-linux-musl");
    let wrappers = [
        (
            "cc",
            format!("#!/bin/sh\nfor word; do shift; case \"$word\" in --target=*) ;; *) set -- \"$@\" \"$word\" ;; esac; done\nexec zig cc -target {arch}-linux-musl -fno-sanitize=undefined \"$@\"\n"),
        ),
        ("ar", "#!/bin/sh\nexec zig ar \"$@\"\n".to_owned()),
    ];
    for (wrapper, text) in &wrappers {
        fs_err::write(folder.path().join(wrapper), text)?;
        fs_err::set_permissions(folder.path().join(wrapper), std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    }
    let variables = [
        (format!("CARGO_TARGET_{}_LINKER", target.to_uppercase().replace('-', "_")), PathBuf::from("rust-lld")),
        (format!("CC_{}", target.replace('-', "_")), folder.path().join("cc")),
        (format!("AR_{}", target.replace('-', "_")), folder.path().join("ar")),
    ];
    let arguments = [arguments, &["--target", &target]].concat();
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(built(name, &arguments, variables))
}
