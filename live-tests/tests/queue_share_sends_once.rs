use core::error::Error;
use core::num::NonZero;
use core::{iter, slice};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io;

use bollard::query_parameters::{RemoveContainerOptions, RemoveVolumeOptions};
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::ExposeSecret as _;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{Connection as _, PgConnection, PgPool};
use zirbana_deployment::{DriverError, applied, apply_shares, plan_shares};
use zirbana_docker::{Docker, DockerError, Formed, Label, Project, ProjectObservation, changed, fronts, labelled, network, observe_daemon, observe_project, parts, project, published, reached};
use zirbana_document::{Category, Member, Name, Os, Refusal, ServiceMode, form};
use zirbana_image::{Image, ImageError, acquire, select_acquisitions};
use zirbana_plan::{Front, Instance, Resources, Share, ShareKind, resolved, spelled};
use zirbana_shares::postgres::{Databases, Row, Step, roles, worked};
use zirbana_shares::traefik::fronted;
use zirbana_shares::{Procedure, SharesError, Steps, Wanted};
use zirbana_state::{CredentialKind, CredentialRequest, Record, StateError, assign_ports, draw_credentials, draw_secrets, update};
use zirbana_worker::{Disposition, transfer};

use crate::endpoint::guested;

#[path = "support/endpoint.rs"]
mod endpoint;

#[derive(Debug, thiserror::Error)]
enum Unstarted {
    #[error("drivers failed: {0:?}")]
    Drivers(NEVec<DriverError>),
    #[error("Docker failed: {0:?}")]
    Dockers(NEVec<DockerError>),
    #[error("refused: {0:?}")]
    Refused(NEVec<Refusal>),
    #[error(transparent)]
    Document(#[from] zirbana_document::DocumentError),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Shares(#[from] SharesError),
    #[error(transparent)]
    Store(#[from] StateError),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Refusal(#[from] Refusal),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Worker(#[from] zirbana_worker::WorkerError),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<NEVec<DriverError>> for Unstarted {
    fn from(value: NEVec<DriverError>) -> Self { Self::Drivers(value) }
}

impl From<NEVec<DockerError>> for Unstarted {
    fn from(value: NEVec<DockerError>) -> Self { Self::Dockers(value) }
}

async fn cleared(docker: &Docker, backend: &Name) -> Result<(), Unstarted> {
    fn gone<T>(call: Result<T, bollard::errors::Error>) -> Result<(), bollard::errors::Error> {
        match call {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(error),
        }
    }
    let project = project(backend, &Name::try_new("local").map_err(io::Error::other)?);
    let ProjectObservation { containers: held, networks, listed, volumes } = observe_project(docker, &project, NonZero::<usize>::MIN).await?;
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let named = held.iter().filter_map(|container| container.name.clone()).chain(listed.into_iter().flat_map(|listed| listed.names.into_iter().flatten()));
    for name in named {
        gone(docker.remove_container(name.trim_start_matches('/'), forced()).await)?;
    }
    let owned = project.to_string();
    let project = network(&project).name;
    for name in networks.iter().filter(|bridge| labelled(bridge.labels.as_ref(), Label::Project) == Some(owned.as_str())).filter_map(|bridge| bridge.name.as_deref()) {
        gone(docker.remove_network(name).await)?;
    }
    for volume in volumes.iter().filter(|volume| volume.name.strip_prefix(project.as_str()).is_some_and(|rest| rest.starts_with('.'))) {
        gone(docker.remove_volume(&volume.name, None::<RemoveVolumeOptions>).await)?;
    }
    Ok(())
}

struct Database {
    share: Share,
    spelling: String,
    rows: Vec<Row>,
}

struct Started {
    docker: Docker,
    project: Project,
    backend: Name,
    record: Record,
    _store: tempfile::TempDir,
}

#[tokio::test]
async fn a_send_committed_in_one_apps_database_arrives_once_in_its_receivers() -> Result<(), Box<dyn Error>> {
    fn databases(text: &str) -> Result<Vec<Database>, Unstarted> {
        const SYSTEM: Os = cfg_select! {
            target_os = "macos" => Os::Macos,
            _ => Os::Linux,
        };
        let document = zirbana_document::decoded(text.replace("<version>", env!("CARGO_PKG_VERSION")).as_bytes())?;
        let Resources { containers: _, daemons: _, instances } = resolved(&document, SYSTEM).map_err(Unstarted::Refused)?;
        let shares = instances.into_iter().flat_map(|Instance { category: _, shares, placed: _ }| shares);
        let databases = shares.filter_map(|share| match &share.kind {
            ShareKind::Database { extensions: _, structure: _, queues, streams } => {
                let rows = worked(queues, streams);
                let spelling = spelled(&share.owner, Category::RelationalDatabase);
                Some(Database { share, spelling, rows })
            }
            ShareKind::Bucket { lock: _ } | ShareKind::Prefix | ShareKind::Project => None,
        });
        Ok(databases.collect())
    }
    async fn begun(backend: &str, asks: Vec<String>) -> Result<Started, Unstarted> {
        const CHANGES: NonZero<usize> = NonZero::new(2).unwrap();
        let (docker, store) = (reached(&guested().await?)?, tempfile::Builder::new().prefix("zirbana-trial-front-06-s9-").tempdir()?);
        let (backend, instance, (category, member)) = (Name::try_new(backend)?, Name::try_new("postgres")?, (Category::RelationalDatabase, Member::Postgres));
        cleared(&docker, &backend).await?;
        let project = project(&backend, &Name::try_new("local").map_err(io::Error::other)?);
        let seen = observe_project(&docker, &project, CHANGES).await?;
        let (names, publishing) = (seen.volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&seen.containers));
        let stated = form(category, member).ok_or_else(|| io::Error::other("the catalog gives PostgreSQL no machine form"))?;
        let (owned, volume) = (instance.clone(), format!("zirbana.{backend}.local.{instance}"));
        let (record, ()) = update(store.path(), &backend, move |record| {
            let drawn = draw_secrets(record, &[CredentialRequest { instance: owned.clone(), volume: Some(volume.as_str()), secrets: stated.secrets() }], &names, UnwrapErr(SysRng))
                .map_err(StateError::Lost)?;
            let secrets = drawn.instances.get(&owned).map(|drew| &drew.secrets).ok_or_else(|| io::Error::other("the store drew no record of the instance"))?;
            let units = stated.services(&owned, ServiceMode::Deployed, secrets).map_err(|missing| io::Error::other(format!("the store drew no secret the member reads: {missing:?}")))?;
            let ports = units.iter().map(|unit| (&owned, unit.port)).collect::<Vec<_>>();
            let asked = asks.iter().map(|spelling| (spelling.as_str(), CredentialKind::Login));
            Ok((draw_credentials(&assign_ports(&drawn, ports, &publishing, &BTreeSet::new())?.0, &owned, asked, UnwrapErr(SysRng)), ()))
        })
        .await?;
        let kept = record.instances.get(&instance).ok_or_else(|| io::Error::other("the store kept no record of the instance"))?;
        let formed = stated.services(&instance, ServiceMode::Deployed, &kept.secrets).map_err(|missing| io::Error::other(format!("the store kept no secret the member reads: {missing:?}")))?;
        let daemon = observe_daemon(&docker).await?;
        let pinned = Image::resolve(member, &daemon)?;
        let formed = vec![Formed { instance: instance.clone(), image: pinned.selector(), category, member, services: formed, ports: &kept.ports }];
        let fronting = fronts(&formed);
        let (flags, upload) = fronted(&fronting.iter().map(|(name, port)| Front { name, port: *port }).collect::<Vec<_>>())?;
        let part = parts(&project, formed, &[], &daemon, &flags, &upload)?.into_iter().next().ok_or_else(|| io::Error::other("`parts` gave no machine of the one part"))?;
        let steps = zirbana_docker::planned(&project, &[], slice::from_ref(&part), &seen)?;
        let applying = applied::<_, _, DriverError>(
            async |pulled| acquire(&docker, &pulled).await,
            async |change| Box::pin(changed(&docker, change)).await,
            CHANGES,
            select_acquisitions(&steps, [&pinned]),
            steps,
        );
        Box::pin(applying).await?;
        Ok(Started { docker, project, backend, record, _store: store })
    }
    async fn login(record: &Record, role: &str, database: &str) -> Result<PgConnection, Unstarted> { Ok(PgConnection::connect_with(&options(record, role, database)?).await?) }
    async fn pool(record: &Record, role: &str, database: &str) -> Result<PgPool, Unstarted> { Ok(PgPoolOptions::new().max_connections(1).connect_with(options(record, role, database)?).await?) }
    fn options(record: &Record, role: &str, database: &str) -> Result<PgConnectOptions, Unstarted> {
        let held = record.instances.values().next().ok_or_else(|| io::Error::other("no record of the instance"))?;
        let password = match held.shares.get(role) {
            Some(zirbana_state::ShareCredentials::Login { password } | zirbana_state::ShareCredentials::Migrated { password, migrator: _ }) => Ok(password),
            Some(zirbana_state::ShareCredentials::Key { id: _, secret: _ }) | None => Err(io::Error::other(format!("no password of {role}"))),
        }?;
        let port = held.ports.get(&const { NonZero::new(5432).unwrap() }).map(|port| port.get()).ok_or_else(|| io::Error::other("no port kept for 5432"))?;
        Ok(PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(port).username(role).password(password.expose_secret()).database(database).ssl_mode(PgSslMode::Disable))
    }
    fn code<T>(outcome: Result<T, sqlx::Error>) -> Result<Option<String>, sqlx::Error> {
        match outcome {
            Ok(_) => Ok(None),
            Err(sqlx::Error::Database(answer)) => Ok(answer.code().map(Cow::into_owned)),
            Err(other) => Err(other),
        }
    }
    const TEXT: &str = r#"{"schema":"<version>","backend":"zirbana-trial-front-06-s9-sends","apps":[
        {"id":"app:api","source":{"node":{"folder":"./apps/api"}},"needs":{"db":{"postgres":{}},"uploads":{"queue":{"name":"uploads","retention":"3d"}},"events":{"stream":{"retention":"5d"}}}},
        {"id":"app:media","source":{"node":{"folder":"./apps/media"}},"needs":{"inbox":{"receive":{"queue":{"queue":{"name":"uploads","retention":"3d"}}}}}},
        {"id":"app:notify","source":{"node":{"folder":"./apps/notify"}},"needs":{"uploads":{"queue":{"name":"uploads","retention":"3d"}}}}]}"#;
    let databases = databases(TEXT)?;
    let asks = databases.iter().flat_map(|database| iter::once(database.spelling.clone()).chain(roles(&database.spelling, &database.rows)));
    let case = begun("zirbana-trial-front-06-s9-sends", asks.collect()).await?;
    let outcome = async {
        let instance = Name::try_new("postgres")?;
        let held = case.record.instances.get(&instance).ok_or_else(|| io::Error::other("no record of the instance"))?;
        let none = BTreeSet::new();
        let wanted = databases
            .iter()
            .map(|database| Wanted { owner: &database.share.owner, spelling: &database.spelling, extensions: &none, folder: None, replicas: 1, work: &database.rows, lock: false })
            .collect::<Vec<_>>();
        let first = plan_shares(&Procedure::Postgres, &case.docker, &case.project, &instance, held, &wanted, NonZero::<usize>::MIN).await?;
        apply_shares(&case.docker, &case.project, &instance, held, &first).await?;
        let second = plan_shares(&Procedure::Postgres, &case.docker, &case.project, &instance, held, &wanted, NonZero::<usize>::MIN).await?;
        let mut api = login(&case.record, "api_db", "api_db").await?;
        sqlx::raw_sql("CREATE TABLE upload (id int)").execute(&mut api).await?;
        let mut together = api.begin().await?;
        sqlx::raw_sql("INSERT INTO upload VALUES (1)").execute(&mut *together).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"id\":1}'::json, 'one')").execute(&mut *together).await?;
        sqlx::query("SELECT zirbana.send('api_events', '{\"kind\":\"uploaded\"}'::json)").execute(&mut *together).await?;
        together.commit().await?;
        let mut undone = api.begin().await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"id\":2}'::json)").execute(&mut *undone).await?;
        undone.rollback().await?;
        api.close().await?;
        let mut notify = login(&case.record, "notify_uploads", "media_inbox").await?;
        let sent = code(sqlx::query("SELECT zirbana.send('uploads', '{\"id\":3}'::json)").execute(&mut notify).await)?;
        let read = code(sqlx::query("SELECT count(*) FROM zirbana.job").execute(&mut notify).await)?;
        let keyed = code(sqlx::query("SELECT zirbana.key(uuidv7(), 'a')").execute(&mut notify).await)?;
        notify.close().await?;
        let (source, home, log) =
            (pool(&case.record, "api_db_mover", "api_db").await?, pool(&case.record, "media_inbox_mover", "media_inbox").await?, pool(&case.record, "api_events_mover", "api_events").await?);
        let moved = (transfer(&source, &home).await?, transfer(&source, &log).await?);
        let again = transfer(&source, &home).await?;
        sqlx::raw_sql("UPDATE zirbana.outbox SET acked_at = NULL, accepted = NULL").execute(&source).await?;
        let retaken = transfer(&source, &home).await?;
        let logged = zirbana_worker::append(&log, "api_events").await?;
        let mut media = login(&case.record, "media_inbox", "media_inbox").await?;
        let lease = "SELECT message::text FROM zirbana.lease('uploads', 5, 1, '30 seconds', NULL)";
        let mut messages = Vec::new();
        while let Some(message) = sqlx::query_scalar::<_, String>(lease).fetch_optional(&mut media).await? {
            messages.push(message);
        }
        let admitted = sqlx::query_scalar::<_, Vec<String>>("SELECT senders FROM zirbana.queue WHERE name = 'uploads'").fetch_one(&mut media).await?;
        media.close().await?;
        let mut events = login(&case.record, "api_events", "api_events").await?;
        let entries = sqlx::query_scalar::<_, String>("SELECT payload::text FROM zirbana.log").fetch_all(&mut events).await?;
        events.close().await?;
        let mut admin = login(&case.record, "api_db", "api_db").await?;
        let rows = sqlx::query_as::<_, (String, bool, bool, Option<String>)>("SELECT name, receiver IS NULL, stream, receiver FROM zirbana.queue ORDER BY name").fetch_all(&mut admin).await?;
        admin.close().await?;
        for pool in [source, home, log] {
            pool.close().await;
        }
        Ok::<_, Unstarted>((first, second, (sent, read, keyed), (moved, again, retaken, logged), (messages, admitted), entries, rows))
    }
    .await;
    let swept = cleared(&case.docker, &case.backend).await;
    let (first, second, notified, transfers, (messages, admitted), entries, rows) = outcome?;
    swept?;
    let spellings = databases.iter().map(|database| database.spelling.as_str()).collect::<Vec<_>>();
    assert_eq!(spellings, ["api_db", "api_events", "media_inbox"], "`api`'s database, the stream's, and the received queue's own");
    let steps = |taken: &Steps| match taken {
        Steps::Databases(listed) => listed
            .steps
            .iter()
            .filter(|step| match step {
                Step::Install { database: _, mover: _ } | Step::Queue { database: _, row: _ } | Step::Use { database: _, role: _ } | Step::Send { database: _, role: _ } => true,
                Step::CreateRole { role: _ }
                | Step::ResetPassword { role: _ }
                | Step::EnableLogin { role: _ }
                | Step::Retire { role: _ }
                | Step::Limit { role: _, connections: _ }
                | Step::CreateDatabase { name: _, owner: _ }
                | Step::Own { database: _, owner: _ }
                | Step::Grant { database: _, structured: _ }
                | Step::Bound { database: _, temp: _ }
                | Step::CreateExtension { database: _, name: _ }
                | Step::Apply { database: _, files: _, hash: _ } => false,
            })
            .count(),
        Steps::Users(_) | Steps::Buckets(_) | Steps::Routers(_) => usize::MAX,
    };
    assert_eq!((steps(&first), second), (3 + 4 + 3 + 1, Steps::Databases(Databases::default())), "the work schema planned whole, and a second plan takes nothing");
    assert_eq!(notified, (None, Some("42501".to_owned()), Some("42501".to_owned())), "a sender's role calls `send` and reaches no table and no other function, not even a pure one");
    let (moved, again, retaken, logged) = transfers;
    assert_eq!(
        (moved, again, retaken, logged),
        ((vec![Disposition::Job], vec![Disposition::Job]), Vec::new(), vec![Disposition::Duplicate], 1),
        "the committed send moves once, nothing moves twice, a row taken again answers `duplicate`, and the stream's entry reaches its log"
    );
    assert_eq!(messages, [r#"{"id":3}"#, r#"{"id":1}"#], "the sender's send, then the committed one visible from its admission, each once, and the rolled-back one never");
    assert_eq!(admitted, ["notify_uploads"], "the home row of `uploads` admits the role of the one sender holding no database");
    assert_eq!(entries, [r#"{"kind":"uploaded"}"#], "the stream's one entry");
    let row = |name: &str, stream, receiver: &str| (name.to_owned(), false, stream, Some(receiver.to_owned()));
    assert_eq!(rows, [row("api_events", true, "api"), row("uploads", false, "media")], "`api_db`'s outbox rows, each naming its home's app");
    Ok(())
}
