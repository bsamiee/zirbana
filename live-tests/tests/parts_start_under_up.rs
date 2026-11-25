//! Slice S6 of `docs/research/phase-06-plan.md`: each member's development part, planned by `part` and `planned` and carried out by the
//! executor through the Docker driver, starts over a volume the plan made with its labels, reads the files uploaded into its created container
//! before its first start, is ready, and answers on this computer at the loopback port the store drew before its first create; once it ends, it
//! starts again over that kept volume on that same port, and a second plan beside it, as a second command beside a running `up` makes, changes
//! nothing (decisions 213, 216, 262, 332, 360 as this slice amends it, 362, 452, 457, 459, 460, and 494).
//!
//! Docker of this computer is the daemon of the `docker` program's current context, Colima's on a Mac. Each case's backend is
//! `zirbana-trial-parts-<case>` with its store in a temporary folder, and each removes every container, network, and volume under its project's
//! name before it starts and after it ends. PostgreSQL's part runs this repository's image by its pin, which the plan's pull brings from its
//! repositories or builds from `crates/catalog/src/postgres.Dockerfile` to the pin's digest (decision 482), and keeps for the next case.

use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use core::{iter, slice};
use std::collections::BTreeSet;
use std::io;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use bollard::exec::{CreateExecOptions, StartExecResults};
use bollard::models::PortBinding;
use bollard::query_parameters::{RemoveContainerOptions, RemoveVolumeOptions};
use futures::TryStreamExt as _;
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::ExposeSecret as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_catalog::{Category, Machine, Member, machine, secrets};
use zirbana_drivers::docker::{Docker, DriverError, changed, daemon, observed, reached};
use zirbana_executor::applied;
use zirbana_planner::docker::{Change, HeldError, Image, PartError, Project, Steps, Wanted, network, part, planned, project, published};
use zirbana_store::{Part, Record, StoreError, drawn, ported, updated};
use zirbana_types::{Generated, Name, Os};

/// What a case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Unstarted {
    #[error("apply failed: {0:?}")]
    Applied(NEVec<DriverError>),
    #[error("a wanted name is held outside the project: {0:?}")]
    Held(NEVec<HeldError>),
    #[error(transparent)]
    Part(#[from] PartError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The socket of the daemon the `docker` program reaches.
async fn socket() -> io::Result<PathBuf> {
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).stderr(Stdio::inherit()).output().await?;
    let host = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    let host = host.trim_end();
    Ok(PathBuf::from(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))
}

/// One member's part of one case, as a consumer's `up` wants it.
struct Case<'case> {
    docker: &'case Docker,
    folder: &'case Path,
    backend: Name,
    instance: Name,
    category: Category,
    member: Member,
}

/// Sends `request` to `127.0.0.1:<port>` of this computer and reads at most `length` bytes of its answer, again each quarter second for 20
/// seconds while it answers other than `expected`, since Lima forwards a published port within its 3 second poll.
async fn answered(port: u16, request: &[u8], length: u64, expected: &[u8]) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let said = async {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
            stream.write_all(request).await?;
            let mut said = Vec::new();
            stream.take(length).read_to_end(&mut said).await?;
            Ok::<_, io::Error>(said)
        };
        match time::timeout(Duration::from_secs(5), said).await {
            Ok(Ok(said)) if said == expected || Instant::now() > deadline => return Ok(said),
            Ok(Err(error)) if Instant::now() > deadline => return Err(error),
            Err(elapsed) if Instant::now() > deadline => return Err(io::Error::other(elapsed)),
            Ok(Ok(_) | Err(_)) | Err(_) => time::sleep(Duration::from_millis(250)).await,
        }
    }
}

/// Runs a part twice over one record, and returns what each start planned, the kept ports, and what Docker and the part answered each time,
/// with a plan beside the second start; `reach` reads the part's answers at its ports.
async fn twice<T>(case: &Case<'_>, reach: impl AsyncFn(&Case<'_>, &Record, &Machine<Wanted>) -> Result<T, Unstarted>) -> Result<[(Vec<String>, Record, T); 2], Unstarted> {
    /// Changes of one step carried out at once.
    const BOUND: NonZero<usize> = NonZero::new(2).unwrap();

    /// The part's record after the store draws its secrets and its ports, its containers, and the steps that bring Docker to them, as `up`
    /// takes them: observed, drawn and ported under the store's lock, then planned.
    async fn plan(case: &Case<'_>) -> Result<(Record, Machine<Wanted>, Steps), Unstarted> {
        /// The system Docker runs its guest on, or runs on.
        const SYSTEM: Os = cfg_select! {
            target_os = "macos" => Os::Macos,
            _ => Os::Linux,
        };
        let Case { docker, folder, backend, instance, category, member } = case;
        let (held, networks, listed, volumes) = observed(docker, backend).await?;
        let (names, publishing) = (volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&held));
        let (owned, (category, member)) = (instance.clone(), (*category, *member));
        let read = secrets(category, member).ok_or_else(|| io::Error::other("the catalog gives this member no machine form"))?;
        let volume = format!("zirbana.{backend}.local.{instance}");
        let record = updated(folder, backend, move |record| {
            let drawn = drawn(record, &[Part { instance: owned.clone(), volume: &volume, secrets: read }], &names, UnwrapErr(SysRng)).map_err(StoreError::Lost)?;
            let secrets = drawn.instances.get(&owned).map(|drew| &drew.secrets).ok_or_else(|| io::Error::other("the store drew no record of the instance"))?;
            let Machine { server, pooler } = machine(category, member, &owned, secrets).ok_or_else(|| io::Error::other("the store drew no secret the member reads"))?;
            let ports = [Some(server.port), pooler.map(|pooler| pooler.port)].into_iter().flatten().map(|port| (&owned, port.get())).collect::<Vec<_>>();
            Ok(ported(&drawn, ports, &publishing)?.0)
        })
        .await?;
        let kept = record.instances.get(instance).ok_or_else(|| io::Error::other("the store kept no record of the instance"))?;
        let formed = machine(category, member, instance, &kept.secrets).ok_or_else(|| io::Error::other("the store kept no secret the member reads"))?;
        let image = zirbana_planner::docker::image(member, &daemon(docker).await?)?;
        let part = part(&Project { name: &project(backend), session: &project(backend) }, instance, &image, formed, &kept.ports, &[], SYSTEM)?;
        let steps = planned(&project(backend), &[], slice::from_ref(&part), &held, &networks, &listed, &volumes).map_err(Unstarted::Held)?;
        Ok((record, part, steps))
    }

    /// What a step does, by the thing it names, which the case compares, its pulls left out.
    fn acts(steps: &Steps) -> Vec<String> {
        let Steps { prepared, wanted, pooled, cleared } = steps;
        let act = |change: &Change| match change {
            Change::Pull(Image { name: _, digest: _, routes: _ }) => None,
            Change::CreateNetwork(network) => Some(format!("create network {}", network.name)),
            Change::RemoveNetwork { name } => Some(format!("remove network {name}")),
            Change::CreateVolume { name, body: _ } => Some(format!("create volume {name}")),
            Change::Create(made) => Some(format!("create {}", made.name)),
            Change::Recreate(made) => Some(format!("recreate {}", made.name)),
            Change::Update { name, body: _ } => Some(format!("update {name}")),
            Change::Unchanged { name } => Some(format!("unchanged {name}")),
            Change::Remove { name } => Some(format!("remove {name}")),
        };
        iter::chain(prepared, wanted).chain(pooled).chain(cleared).filter_map(act).collect()
    }

    /// Ends each container of the part, as the session's end does, which Docker removes for its `AutoRemove`, and waits for each kept port,
    /// which Lima's forward of an ended part holds until its next poll, until a bind of `127.0.0.1:<port>` takes it, failing with the bind's
    /// refusal after 20 seconds.
    async fn ended(case: &Case<'_>, record: &Record) -> Result<(), Unstarted> {
        let (held, _, _, _) = observed(case.docker, &case.backend).await?;
        for name in held.iter().filter_map(|held| held.name.as_deref()) {
            Box::pin(changed(case.docker, Change::Remove { name: name.trim_start_matches('/').to_owned() })).await.map_err(Unstarted::Applied)?;
        }
        for port in record.instances.values().flat_map(|instance| instance.ports.values()) {
            let deadline = Instant::now() + Duration::from_secs(20);
            while let Err(taken) = TcpListener::bind((Ipv4Addr::LOCALHOST, *port)) {
                (Instant::now() <= deadline).then_some(()).ok_or(taken)?;
                time::sleep(Duration::from_millis(250)).await;
            }
        }
        Ok(())
    }

    /// Removes every container, network, and volume under the project's name, each Docker no longer holds removed already.
    async fn cleared(docker: &Docker, backend: &Name) -> Result<(), Unstarted> {
        fn gone<T>(call: Result<T, bollard::errors::Error>) -> Result<(), bollard::errors::Error> {
            match call {
                Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
                Err(error) => Err(error),
            }
        }
        let (held, networks, listed, volumes) = observed(docker, backend).await?;
        let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
        let named = held.iter().filter_map(|container| container.name.clone()).chain(listed.into_iter().flat_map(|listed| listed.names.into_iter().flatten()));
        for name in named {
            gone(docker.remove_container(name.trim_start_matches('/'), forced()).await)?;
        }
        let project = network(&project(backend)).name;
        for name in networks.iter().filter_map(|bridge| bridge.name.as_deref()).filter(|name| *name == project) {
            gone(docker.remove_network(name).await)?;
        }
        for volume in volumes.iter().filter(|volume| volume.name.strip_prefix(project.as_str()).is_some_and(|rest| rest.starts_with('.'))) {
            gone(docker.remove_volume(&volume.name, None::<RemoveVolumeOptions>).await)?;
        }
        Ok(())
    }

    cleared(case.docker, &case.backend).await?;
    let run = async || {
        let (record, part, steps) = plan(case).await?;
        let planned = acts(&steps);
        Box::pin(applied(async |change| Box::pin(changed(case.docker, change)).await, BOUND, steps)).await.map_err(Unstarted::Applied)?;
        let answered = reach(case, &record, &part).await?;
        Ok::<_, Unstarted>((planned, record, answered))
    };
    let outcome = async {
        let first = run().await?;
        let volume = case.docker.inspect_volume(&format!("zirbana.{}.local.{}", case.backend, case.instance)).await?;
        let labelled = ["zirbana.project", "zirbana.name", "zirbana.session"].map(|key| volume.labels.get(key).cloned());
        Box::pin(ended(case, &first.1)).await?;
        let second = run().await?;
        let beside = acts(&plan(case).await?.2);
        Ok::<_, Unstarted>(([first, second], labelled, beside))
    }
    .await;
    // Each assertion follows the sweep, so a failing one leaves nothing of the case on Docker.
    let swept = cleared(case.docker, &case.backend).await;
    let (runs, labelled, beside) = outcome?;
    swept?;
    let (project, identity) = (format!("{}.local", case.backend), format!("container:{}", case.instance));
    assert_eq!(labelled, [Some(project), Some(identity), None], "decisions 216 and 457: the volume made with its project and identity, and no session");
    let unchanged = runs[0].0.iter().filter(|act| act.starts_with("create zirbana.")).map(|act| act.replacen("create ", "unchanged ", 1)).collect::<Vec<_>>();
    assert_eq!(beside, unchanged, "decision 360 as slice S6 amends it: a plan beside the running part changes nothing of it");
    Ok(runs)
}

/// The steps of the first start, on a Docker holding nothing of the project, and of the second, over the network and the volume the first
/// made: the network and the volume made with its labels before the server, then the server, then its pooler.
fn steps_of(backend: &Name, instance: &str, pooled: bool) -> [Vec<String>; 2] {
    let project = format!("zirbana.{backend}.local");
    let containers = [Some(format!("create {project}.{instance}")), pooled.then(|| format!("create {project}.{instance}-pgbouncer"))].into_iter().flatten().collect::<Vec<_>>();
    [iter::chain([format!("create network {project}"), format!("create volume {project}.{instance}")], containers.clone()).collect(), containers]
}

/// The kept port of the part's container port, which the store drew.
fn port_of(record: &Record, instance: &Name, port: u16) -> io::Result<u16> {
    record.instances.get(instance).and_then(|kept| kept.ports.get(&port)).copied().ok_or_else(|| io::Error::other(format!("no port kept for {port}")))
}

#[tokio::test]
async fn valkey_reads_its_acl_file_and_answers_at_its_kept_port_twice() -> Result<(), Box<dyn Error>> {
    /// The loopback port Docker reports a running container publishes for `port`.
    async fn reported(docker: &Docker, name: &str, port: u16) -> Result<Option<String>, Unstarted> {
        let held = docker.inspect_container(name, None).await?;
        let bindings = held.network_settings.and_then(|settings| settings.ports?.remove(&format!("{port}/tcp"))?);
        Ok(bindings.into_iter().flatten().find(|PortBinding { host_ip, host_port: _ }| host_ip.as_deref() == Some("127.0.0.1")).and_then(|binding| binding.host_port))
    }
    let (docker, folder) = (reached(&socket().await?)?, tempfile::Builder::new().prefix("zirbana-trial-parts-valkey-").tempdir()?);
    let backend = Name::try_new("zirbana-trial-parts-valkey")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("valkey-cache")?, category: Category::Cache, member: Member::Valkey };
    // The default user's password, the variable's, authenticates: the server read the uploaded ACL file holding its hash (decision 262).
    let reach = async |under: &Case<'_>, record: &Record, _: &Machine<Wanted>| {
        let port = port_of(record, &under.instance, 6379)?;
        let password =
            record.instances.get(&under.instance).and_then(|held| held.secrets.get(&Generated::Password)).ok_or_else(|| io::Error::other("the store kept no password"))?.expose_secret().to_owned();
        let said = answered(port, format!("AUTH {password}\r\nPING\r\nQUIT\r\n").as_bytes(), 64, b"+OK\r\n+PONG\r\n+OK\r\n").await?;
        let name = format!("zirbana.{}.local.{}", under.backend, under.instance);
        let options = CreateExecOptions { cmd: Some(["stat", "-c", "%a %u", "/data/users.acl"].map(str::to_owned).into()), attach_stdout: Some(true), ..CreateExecOptions::default() };
        let exec = under.docker.create_exec(&name, options).await?;
        let mode = match under.docker.start_exec(&exec.id, None).await? {
            StartExecResults::Attached { output, input: _ } => output.map_ok(|frame| String::from_utf8_lossy(&frame.into_bytes()).into_owned()).try_collect::<String>().await?,
            StartExecResults::Detached => String::new(),
        };
        Ok((port, format!("{}{mode}", String::from_utf8_lossy(&said)), reported(under.docker, &name, 6379).await?))
    };
    let [(first_steps, _, (first_port, first, first_docker)), (second_steps, _, (second_port, second, second_docker))] = Box::pin(twice(&case, reach)).await?;
    assert_eq!([first_steps, second_steps], steps_of(&backend, "valkey-cache", false), "decisions 457 and 460: the volume made once, before the server");
    let read = "+OK\r\n+PONG\r\n+OK\r\n600 999\n";
    assert_eq!((first.as_str(), second.as_str()), (read, read), "decisions 262 and 452: the uploaded ACL file read at each start, at mode 0600 and owned by `valkey`");
    assert_eq!(
        (first_docker, second_docker, second_port),
        (Some(first_port.to_string()), Some(first_port.to_string()), first_port),
        "decisions 332 and 360: Docker publishes the port the store drew, and the second start takes it again"
    );
    Ok(())
}

#[tokio::test]
async fn seaweedfs_answers_its_health_check_at_its_kept_port_twice() -> Result<(), Box<dyn Error>> {
    let (docker, folder) = (reached(&socket().await?)?, tempfile::Builder::new().prefix("zirbana-trial-parts-seaweedfs-").tempdir()?);
    let backend = Name::try_new("zirbana-trial-parts-seaweedfs")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("seaweedfs")?, category: Category::ObjectStorage, member: Member::Seaweedfs };
    let reach = async |under: &Case<'_>, record: &Record, _: &Machine<Wanted>| {
        let port = port_of(record, &under.instance, 8333)?;
        let said = answered(port, b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n", 15, b"HTTP/1.1 200 OK").await?;
        Ok((port, String::from_utf8(said).map_err(io::Error::other)?))
    };
    let [(first_steps, _, (first_port, first)), (second_steps, _, (second_port, second))] = Box::pin(twice(&case, reach)).await?;
    assert_eq!([first_steps, second_steps], steps_of(&backend, "seaweedfs", false), "decisions 457 and 460: the volume made once, before the server");
    assert_eq!((first.as_str(), second.as_str(), second_port), ("HTTP/1.1 200 OK", "HTTP/1.1 200 OK", first_port), "decisions 261 and 360: `/healthz` at the kept port, twice");
    Ok(())
}

#[tokio::test]
async fn postgresql_keeps_its_data_and_pgbouncer_reads_its_files_at_kept_ports_twice() -> Result<(), Box<dyn Error>> {
    let (docker, folder) = (reached(&socket().await?)?, tempfile::Builder::new().prefix("zirbana-trial-parts-postgres-").tempdir()?);
    let backend = Name::try_new("zirbana-trial-parts-postgres")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("postgres")?, category: Category::RelationalDatabase, member: Member::Postgres };
    // `psql` in the server's container through `PgBouncer` at its alias, which logs in only where the pooler read its two uploaded files; the
    // first start writes a row, and each start reads what the volume holds.
    let reach = async |under: &Case<'_>, record: &Record, part: &Machine<Wanted>| {
        let password =
            record.instances.get(&under.instance).and_then(|held| held.secrets.get(&Generated::Password)).ok_or_else(|| io::Error::other("the store kept no password"))?.expose_secret().to_owned();
        let statement = "set client_min_messages = warning; create table if not exists kept (word text); insert into kept select 'kept' where not exists (select from kept); select count(*) from kept";
        let options = CreateExecOptions {
            cmd: Some(["psql", "--quiet", "--no-align", "--tuples-only", "host=postgres-pgbouncer port=6432 user=postgres dbname=postgres", "-c", statement].map(str::to_owned).into()),
            env: Some(vec![format!("PGPASSWORD={password}")]),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            ..CreateExecOptions::default()
        };
        let exec = under.docker.create_exec(&part.server.name, options).await?;
        let said = match under.docker.start_exec(&exec.id, None).await? {
            StartExecResults::Attached { output, input: _ } => output.map_ok(|frame| String::from_utf8_lossy(&frame.into_bytes()).into_owned()).try_collect::<String>().await?,
            StartExecResults::Detached => String::new(),
        };
        // An `SSLRequest` answered `N`: a PostgreSQL server at the server's kept port and at the pooler's, reached from this computer.
        let ssl = [0, 0, 0, 8, 4, 210, 22, 47];
        let ports = [port_of(record, &under.instance, 5432)?, port_of(record, &under.instance, 6432)?];
        let reached = [answered(ports[0], &ssl, 1, b"N").await?, answered(ports[1], &ssl, 1, b"N").await?];
        Ok((ports, said, reached))
    };
    let [(first_steps, _, (first_ports, first, first_reached)), (second_steps, _, (second_ports, second, second_reached))] = Box::pin(twice(&case, reach)).await?;
    assert_eq!([first_steps, second_steps], steps_of(&backend, "postgres", true), "decisions 457 and 460: the volume made once, then the server, then its pooler");
    assert_eq!((first.as_str(), second.as_str()), ("1\n", "1\n"), "decisions 452 and 494: `PgBouncer` logs in by its two files, and the second start reads the first's row");
    assert_eq!((first_reached, second_reached, second_ports), ([b"N".to_vec(), b"N".to_vec()], [b"N".to_vec(), b"N".to_vec()], first_ports), "decision 360: both kept ports, twice");
    Ok(())
}
