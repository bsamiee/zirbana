use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use core::{iter, slice};
use std::collections::BTreeSet;
use std::io;
use std::net::TcpListener;
use std::path::Path;

use bollard::exec::{CreateExecOptions, StartExecResults};
use bollard::models::PortBinding;
use bollard::query_parameters::{RemoveContainerOptions, RemoveVolumeOptions};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::ExposeSecret as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::time::{self, Instant};
use zirbana_deployment::{DriverError, applied};
use zirbana_docker::{
    Change, Docker, DockerError, Formed, ProjectObservation, Steps, Wanted, belongs, changed, fronts, network, observe_daemon, observe_project, parts, planned, project, published, reached,
};
use zirbana_document::{Category, Generated, Member, Name, ServiceMode, form};
use zirbana_image::{Image, ImageError, acquire, select_acquisitions};
use zirbana_plan::Front;
use zirbana_shares::SharesError;
use zirbana_shares::traefik::fronted;
use zirbana_state::{CredentialRequest, Record, StateError, assign_ports, draw_secrets, update};

use crate::endpoint::guested;

#[path = "support/endpoint.rs"]
mod endpoint;

#[derive(Debug, thiserror::Error)]
enum Unstarted {
    #[error("drivers failed: {0:?}")]
    Drivers(NEVec<DriverError>),
    #[error("Docker failed: {0:?}")]
    Dockers(NEVec<DockerError>),
    #[error(transparent)]
    Store(#[from] StateError),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Shares(#[from] SharesError),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<NEVec<DockerError>> for Unstarted {
    fn from(value: NEVec<DockerError>) -> Self { Self::Dockers(value) }
}

struct Case<'case> {
    docker: &'case Docker,
    folder: &'case Path,
    backend: Name,
    instance: Name,
    category: Category,
    member: Member,
}

async fn answered(port: u16, request: &[u8], length: u64, expected: &[u8]) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let tries = stream::repeat(()).filter_map(async |()| {
        let said = async {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
            stream.write_all(request).await?;
            let mut said = Vec::new();
            stream.take(length).read_to_end(&mut said).await?;
            Ok::<_, io::Error>(said)
        };
        match time::timeout(Duration::from_secs(5), said).await {
            Ok(Ok(said)) if said == expected || Instant::now() > deadline => Some(Ok(said)),
            Ok(Err(error)) if Instant::now() > deadline => Some(Err(error)),
            Err(elapsed) if Instant::now() > deadline => Some(Err(io::Error::other(elapsed))),
            Ok(Ok(_) | Err(_)) | Err(_) => {
                time::sleep(Duration::from_millis(250)).await;
                None
            }
        }
    });
    core::pin::pin!(tries).select_next_some().await
}

async fn twice<T>(case: &Case<'_>, reach: impl AsyncFn(&Case<'_>, &Record, &NEVec<Wanted>) -> Result<T, Unstarted>) -> Result<[(Vec<String>, Record, T); 2], Unstarted> {
    const BOUND: NonZero<usize> = NonZero::new(2).unwrap();

    async fn plan(case: &Case<'_>) -> Result<(Record, NEVec<Wanted>, Steps, Vec<Image>), Unstarted> {
        let Case { docker, folder, backend, instance, category, member } = case;
        let project = project(backend, &Name::try_new("local").map_err(io::Error::other)?);
        let seen = observe_project(docker, &project, BOUND).await?;
        let (names, publishing) = (seen.volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&seen.containers));
        let (owned, (category, member)) = (instance.clone(), (*category, *member));
        let stated = form(category, member).ok_or_else(|| io::Error::other("the catalog gives this member no machine form"))?;
        let volume = format!("zirbana.{backend}.local.{instance}");
        let (record, ()) = update(folder, backend, move |record| {
            let drawn = draw_secrets(record, &[CredentialRequest { instance: owned.clone(), volume: Some(volume.as_str()), secrets: stated.secrets() }], &names, UnwrapErr(SysRng))
                .map_err(StateError::Lost)?;
            let secrets = drawn.instances.get(&owned).map(|drew| &drew.secrets).ok_or_else(|| io::Error::other("the store drew no record of the instance"))?;
            let units = stated.services(&owned, ServiceMode::Deployed, secrets).map_err(|missing| io::Error::other(format!("the store drew no secret the member reads: {missing:?}")))?;
            let ports = units.iter().map(|unit| (&owned, unit.port)).collect::<Vec<_>>();
            Ok((assign_ports(&drawn, ports, &publishing, &BTreeSet::new())?.0, ()))
        })
        .await?;
        let kept = record.instances.get(instance).ok_or_else(|| io::Error::other("the store kept no record of the instance"))?;
        let formed = stated.services(instance, ServiceMode::Deployed, &kept.secrets).map_err(|missing| io::Error::other(format!("the store kept no secret the member reads: {missing:?}")))?;
        let daemon = observe_daemon(docker).await?;
        let pinned = Image::resolve(member);
        let formed = vec![Formed { instance: instance.clone(), image: pinned.selector(), category, member, services: formed, ports: &kept.ports }];
        let fronting = fronts(&formed)?;
        let (flags, upload) = fronted(&fronting.iter().map(|(name, port)| Front { name, port: *port }).collect::<Vec<_>>())?;
        let part = parts(&project, formed, &[], &daemon, &flags, &upload)?.into_iter().next().ok_or_else(|| io::Error::other("`parts` gave no machine of the one part"))?;
        let steps = planned(&project, &[], slice::from_ref(&part), &seen)?;
        let acquiring = select_acquisitions(&steps, [&pinned]);
        Ok((record, part, steps, acquiring))
    }

    fn acts(steps: &Steps) -> Vec<String> {
        let Steps { prepared, waves, cleared } = steps;
        let act = |change: &Change| match change {
            Change::CreateNetwork(network) => format!("create network {}", network.name),
            Change::RemoveNetwork { name } => format!("remove network {name}"),
            Change::CreateVolume { name, body: _ } => format!("create volume {name}"),
            Change::Create(made) => format!("create {}", made.name),
            Change::Recreate(made) => format!("recreate {}", made.name),
            Change::Update { name, body: _ } => format!("update {name}"),
            Change::Unchanged { name } => format!("unchanged {name}"),
            Change::Remove { name } => format!("remove {name}"),
        };
        iter::chain(prepared, waves.iter().flatten()).chain(cleared).map(act).collect()
    }

    async fn ended(case: &Case<'_>, record: &Record) -> Result<(), Unstarted> {
        let ProjectObservation { containers: held, networks: _, listed: _, volumes: _ } =
            observe_project(case.docker, &project(&case.backend, &Name::try_new("local").map_err(io::Error::other)?), BOUND).await?;
        stream::iter(held.iter().filter_map(|held| held.name.as_deref()))
            .then(async |name| Box::pin(changed(case.docker, Change::Remove { name: name.trim_start_matches('/').to_owned() })).await)
            .try_collect::<()>()
            .await?;
        stream::iter(record.instances.values().flat_map(|instance| instance.ports.values()))
            .then(async |port| {
                let deadline = Instant::now() + Duration::from_secs(20);
                let tries = stream::repeat(()).filter_map(async |()| match TcpListener::bind((Ipv4Addr::LOCALHOST, port.get())) {
                    Ok(_) => Some(Ok(())),
                    Err(error) if Instant::now() > deadline => Some(Err(Unstarted::from(error))),
                    Err(_) => {
                        time::sleep(Duration::from_millis(250)).await;
                        None
                    }
                });
                core::pin::pin!(tries).select_next_some().await
            })
            .try_collect()
            .await
    }

    async fn cleared(docker: &Docker, backend: &Name) -> Result<(), Unstarted> {
        fn gone<T>(call: Result<T, bollard::errors::Error>) -> Result<(), bollard::errors::Error> {
            match call {
                Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
                Err(error) => Err(error),
            }
        }
        let project = project(backend, &Name::try_new("local").map_err(io::Error::other)?);
        let ProjectObservation { containers: held, networks, listed, volumes } = observe_project(docker, &project, BOUND).await?;
        let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
        let named = held.iter().filter_map(|container| container.name.clone()).chain(listed.into_iter().flat_map(|listed| listed.names.into_iter().flatten()));
        stream::iter(named).then(async |name| gone(docker.remove_container(name.trim_start_matches('/'), forced()).await)).try_collect::<()>().await?;
        let owned = project.clone();
        let project = network(&project).name;
        stream::iter(networks.iter().filter(|bridge| belongs(bridge.labels.as_ref(), &owned)).filter_map(|bridge| bridge.name.as_deref()))
            .then(async |name| gone(docker.remove_network(name).await))
            .try_collect::<()>()
            .await?;
        stream::iter(volumes.iter().filter(|volume| volume.name.strip_prefix(&project).is_some_and(|rest| rest.starts_with('.'))))
            .then(async |volume| gone(docker.remove_volume(&volume.name, None::<RemoveVolumeOptions>).await))
            .try_collect::<()>()
            .await?;
        Ok(())
    }

    cleared(case.docker, &case.backend).await?;
    let run = async || {
        let (record, part, steps, acquiring) = plan(case).await?;
        let planned = acts(&steps);
        let applying = applied::<_, _, DriverError>(async |pulled| acquire(case.docker, &pulled).await, async |change| Box::pin(changed(case.docker, change)).await, BOUND, acquiring, steps);
        Box::pin(applying).await.map_err(Unstarted::Drivers)?;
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
    let swept = cleared(case.docker, &case.backend).await;
    let (runs, labelled, beside) = outcome?;
    swept?;
    let (project, identity) = (format!("{}.local", case.backend), format!("container:{}", case.instance));
    assert_eq!(labelled, [Some(project), Some(identity), None], "the volume made with its project and identity, and no session");
    let unchanged = runs[0].0.iter().filter(|act| act.starts_with("create zirbana.")).map(|act| act.replacen("create ", "unchanged ", 1)).collect::<Vec<_>>();
    assert_eq!(beside, unchanged, "a plan beside the running part changes nothing of it");
    Ok(runs)
}

fn steps_of(backend: &Name, instance: &str, pooled: bool) -> [Vec<String>; 2] {
    let project = format!("zirbana.{backend}.local");
    let containers = [Some(format!("create {project}.{instance}")), pooled.then(|| format!("create {project}.{instance}-pgbouncer"))].into_iter().flatten().collect::<Vec<_>>();
    [iter::chain([format!("create network {project}"), format!("create volume {project}.{instance}")], containers.clone()).collect(), containers]
}

fn port_of(record: &Record, instance: &Name, port: u16) -> io::Result<u16> {
    record.instances.get(instance).and_then(|kept| kept.ports.get(&NonZero::new(port)?)).map(|loopback| loopback.get()).ok_or_else(|| io::Error::other(format!("no port kept for {port}")))
}

#[tokio::test]
async fn valkey_reads_its_acl_file_and_answers_at_its_kept_port_twice() -> Result<(), Box<dyn Error>> {
    async fn reported(docker: &Docker, name: &str, port: u16) -> Result<Option<String>, Unstarted> {
        let held = docker.inspect_container(name, None).await?;
        let bindings = held.network_settings.and_then(|settings| settings.ports?.remove(&format!("{port}/tcp"))?);
        Ok(bindings.into_iter().flatten().find(|PortBinding { host_ip, host_port: _ }| host_ip.as_deref() == Some("127.0.0.1")).and_then(|binding| binding.host_port))
    }
    let (docker, folder) = (reached(&guested().await?)?, tempfile::Builder::new().prefix("zirbana-trial-parts-valkey-").tempdir()?);
    let backend = Name::try_new("zirbana-trial-parts-valkey")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("valkey-cache")?, category: Category::Cache, member: Member::Valkey };
    let reach = async |under: &Case<'_>, record: &Record, _: &NEVec<Wanted>| {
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
    assert_eq!([first_steps, second_steps], steps_of(&backend, "valkey-cache", false), "the volume made once, before the server");
    let read = "+OK\r\n+PONG\r\n+OK\r\n600 999\n";
    assert_eq!((first.as_str(), second.as_str()), (read, read), "the uploaded ACL file read at each start, at mode 0600 and owned by `valkey`");
    assert_eq!(
        (first_docker, second_docker, second_port),
        (Some(first_port.to_string()), Some(first_port.to_string()), first_port),
        "Docker publishes the port the store drew, and the second start takes it again"
    );
    Ok(())
}

#[tokio::test]
async fn postgresql_keeps_its_data_and_pgbouncer_reads_its_files_at_kept_ports_twice() -> Result<(), Box<dyn Error>> {
    let (docker, folder) = (reached(&guested().await?)?, tempfile::Builder::new().prefix("zirbana-trial-parts-postgres-").tempdir()?);
    let backend = Name::try_new("zirbana-trial-parts-postgres")?;
    let case = Case { docker: &docker, folder: folder.path(), backend: backend.clone(), instance: Name::try_new("postgres")?, category: Category::RelationalDatabase, member: Member::Postgres };
    let reach = async |under: &Case<'_>, record: &Record, part: &NEVec<Wanted>| {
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
        let exec = under.docker.create_exec(&part.first().name, options).await?;
        let said = match under.docker.start_exec(&exec.id, None).await? {
            StartExecResults::Attached { output, input: _ } => output.map_ok(|frame| String::from_utf8_lossy(&frame.into_bytes()).into_owned()).try_collect::<String>().await?,
            StartExecResults::Detached => String::new(),
        };
        let ssl = [0, 0, 0, 8, 4, 210, 22, 47];
        let ports = [port_of(record, &under.instance, 5432)?, port_of(record, &under.instance, 6432)?];
        let reached = [answered(ports[0], &ssl, 1, b"N").await?, answered(ports[1], &ssl, 1, b"N").await?];
        Ok((ports, said, reached))
    };
    let [(first_steps, _, (first_ports, first, first_reached)), (second_steps, _, (second_ports, second, second_reached))] = Box::pin(twice(&case, reach)).await?;
    assert_eq!([first_steps, second_steps], steps_of(&backend, "postgres", true), "the volume made once, then the server, then its pooler");
    assert_eq!((first.as_str(), second.as_str()), ("1\n", "1\n"), "`PgBouncer` logs in by its two files, and the second start reads the first's row");
    assert_eq!((first_reached, second_reached, second_ports), ([b"N".to_vec(), b"N".to_vec()], [b"N".to_vec(), b"N".to_vec()], first_ports), "both kept ports, twice");
    Ok(())
}
