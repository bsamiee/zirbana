use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::{OnceCell, Semaphore};
use zirbana::app::process::Process;
use zirbana::app::source::Source;
use zirbana::app::{App, Setting};
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Subject};
use zirbana::host::paths::EngineHome;
use zirbana::names::{Key, Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, Owner, ProcessReference};
use zirbana::service::ServiceKind;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_placement::connection::{Access, Bindings, Serving};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Instance;
use zirbana_state::record::Record;
use zirbana_state::unit::Revision;

use crate::DeploymentError;
use crate::accounts::credentials::{Secret, app_variable};
use crate::development::sessions::version;
use crate::host::Host;
use crate::ownership::{WorkloadLabel, has_same_owner, labelled, session};

pub(crate) mod image;
pub mod process;
pub(crate) mod seeds;

use process::{Launch, process_name};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("app `{app}` could not start: {source}")]
pub struct LaunchFailure {
    pub app: Name,
    pub source: Box<DeploymentError>,
}

struct Requested<'document> {
    app: &'document App,
    rows: Vec<(&'document Name, &'document Process, Option<NonZero<usize>>)>,
    plain: BTreeMap<&'document Key, &'document str>,
    configuration: Result<(Vec<String>, Option<Vec<u8>>), DeploymentError>,
}

pub(crate) struct Runtime<'deployment> {
    pub values: &'deployment BTreeMap<Id<{ Kind::App }>, Vec<(VariableName, SecretString)>>,
    pub images: &'deployment BTreeMap<Id<{ Kind::App }>, image::Runnable>,
    pub blocked: &'deployment BTreeSet<Id<{ Kind::App }>>,
    pub selected: &'deployment [Id<{ Kind::App }>],
    pub routed: &'deployment BTreeSet<ProcessReference>,
    pub origin: Option<IpAddr>,
    pub devices: &'deployment BTreeMap<(ProcessReference, NonZero<usize>), bollard::models::DeviceRequest>,
    pub release: Revision,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn launched(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    document: &Document,
    host: &Host,
    instances: &[Instance],
    record: &Record,
    bound: NonZero<usize>,
) -> Result<Vec<Launch>, DeploymentError> {
    let proxy = instances.iter().find(|instance| instance.category == ServiceKind::ReverseProxy).map(Instance::name);
    let serving = crate::services::serving(record);
    let bindings = Bindings::new(instances);
    let schedule = zirbana_placement::scheduling::Applications::plan(document, document.apps.iter().map(|app| &app.id))
        .map_err(|error| DeploymentError::Unsupported { target: document.backend.clone(), reason: error.to_string() })?;
    let project = &project.clone().owned_by(session(EngineHome::User(&host.home), &version(&host.engine)?, &project.name)?);
    docker.recover_replacements(project).await?;
    let mut requested = document
        .apps
        .iter()
        .filter_map(|app| {
            let rows = app.processes().filter(|(_, row)| !matches!(row.once, zirbana::app::process::Once::Seed { .. })).map(|(name, row)| (name, row, None)).collect::<Vec<_>>();
            (!rows.is_empty()).then(|| {
                let plain = plain(app, None);
                let configuration = match app.source {
                    Source::Files(_) => bindings
                        .connect(document, app, &serving, Access::Loopback, &BTreeMap::new())
                        .map_err(|errors| DeploymentError::Driver(errors.into_nonempty_iter().map(crate::DriverError::from).collect()))
                        .and_then(|values| site(app, &plain, values))
                        .map(|site| (Vec::new(), Some(site))),
                    Source::Base(_) | Source::Image(_) => runtime_values(document, app, instances, &serving, proxy).map(|variables| (variables, None)),
                };
                (&app.id, Requested { app, rows, plain, configuration })
            })
        })
        .collect::<BTreeMap<_, _>>();
    if !document.apps.is_empty() {
        docker.ensure_network(&project.namespace, project.network()).await?;
    }
    let (mut started, mut rejected) = (Vec::new(), Vec::new());
    for mut wave in schedule.waves {
        wave.retain(|app| match missing_producer(app, schedule.needs.get(app), &started) {
            Some(failure) => {
                rejected.push(failure);
                false
            }
            None => true,
        });
        let seed_failures = seeds::run((docker, daemon, project), (document, host), instances, record, bound, &wave).await?;
        wave.retain(|app| !seed_failures.iter().any(|failed| failed.app == *app.name()));
        rejected.extend(seed_failures);
        let current = wave.iter().filter_map(|app| requested.remove(app)).collect();
        let (running, failures) = reconciled((docker, daemon, project), host, &document.backend, current, process::Mode::Session, None, bound).await?;
        rejected.extend(failures);
        started.extend(running);
    }
    if let Some(rejected) = NEVec::try_from_vec(rejected) {
        return Err(DeploymentError::Applications(rejected));
    }
    retire(docker, project, &started, bound).await?;
    Ok(started)
}

pub(crate) async fn deployed(
    target: (&Docker, &Daemon, &Project),
    host: &Host,
    document: &Document,
    environment: &Environment,
    (machine, placement): (&Id<{ Kind::Machine }>, &Placement),
    runtime: &Runtime<'_>,
    bound: NonZero<usize>,
) -> Result<(Vec<Launch>, Vec<LaunchFailure>), DeploymentError> {
    let placement = placement.runs_on(machine).map(|(run, count)| (&run.process, count)).collect::<BTreeMap<_, _>>();
    let requests = document
        .apps
        .iter()
        .filter(|app| runtime.selected.contains(&app.id) && runtime.images.contains_key(&app.id) && !runtime.blocked.contains(&app.id))
        .filter_map(|app| {
            let rows = app
                .processes()
                .filter(|(_, row)| !row.once.is_task())
                .flat_map(|(name, row)| {
                    let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
                    let copies = placement.get(&reference).map_or(0, |copies| copies.get());
                    (1..=copies).map(move |replica| (name, row, NonZero::new(replica)))
                })
                .collect::<Vec<_>>();
            (!rows.is_empty()).then(|| {
                let plain = plain(app, Some(environment));
                let provided = runtime.values.get(&app.id).map_or_else(Vec::new, Clone::clone);
                let configuration = deployment_configuration(app, &plain, provided);
                Requested { app, rows, plain, configuration }
            })
        })
        .collect();
    let mode = process::Mode::Release { runtime, document, environment };
    reconciled(target, host, &document.backend, requests, mode, Some(runtime.images), bound).await
}

pub(crate) fn missing_producer(app: &Id<{ Kind::App }>, needed: Option<&BTreeSet<ProcessReference>>, started: &[Launch]) -> Option<LaunchFailure> {
    let missing = needed?.iter().filter(|need| !started.iter().any(|process| process.continuous() && process.reference == **need)).collect::<Vec<_>>();
    (!missing.is_empty()).then(|| {
        let app = app.name();
        let reason = format!("has no ready producer for {}", missing.iter().format(", "));
        LaunchFailure { app: app.clone(), source: Box::new(DeploymentError::AppOption { app: app.clone(), reason }) }
    })
}

pub(crate) async fn ready_bridge(docker: &Docker, project: &Project) -> Result<(), DeploymentError> { Ok(docker.ensure_network(&project.namespace, project.network()).await.map(drop)?) }

async fn reconciled(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    host: &Host,
    backend: &Name,
    requested: Vec<Requested<'_>>,
    mode: process::Mode<'_>,
    images: Option<&BTreeMap<Id<{ Kind::App }>, image::Runnable>>,
    bound: NonZero<usize>,
) -> Result<(Vec<Launch>, Vec<LaunchFailure>), DeploymentError> {
    if requested.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let (snapshot, probes, starting) = (OnceCell::new(), OnceCell::new(), Semaphore::new(bound.get()));
    let desired_names = requested.iter().flat_map(|Requested { app, rows, .. }| rows.iter().map(move |(name, _, replica)| process_name(project, app.id.name(), name, *replica))).collect();
    let requesting = requested.iter().map(|Requested { app, .. }| *app).collect::<Vec<_>>();
    let app_results = requested.into_iter().map(async |Requested { app, rows, plain, configuration }| {
        let attempt = async {
            let rows = rows.into_iter().map(|(name, row, replica)| process::settings(app, (name, row)).map(|settings| (name, row, replica, settings))).collect::<Result<Vec<_>, _>>()?;
            let (variables, site) = configuration?;
            let image = match images {
                Some(images) => images.get(&app.id).cloned().ok_or_else(|| DockerError::Missing { subject: app.id.to_string() })?,
                None => {
                    let _loading = starting.acquire().await.map_err(std::io::Error::other)?;
                    let input = match app.source {
                        Source::Image(_) => None,
                        Source::Base(_) | Source::Files(_) => Some(snapshot.get_or_try_init(|| image::input(host, &requesting)).await?),
                    };
                    image::image((docker, daemon), host, backend, app, input, &plain, (None, bound)).await?
                }
            };
            let prepared = rows.into_iter().map(|(name, row, replica, settings)| process::wanted(project, daemon, app, (name, row, settings), (mode, replica), &image, (&variables, site.as_deref())));
            let (once, continuous): (Vec<_>, Vec<_>) = prepared.collect::<Result<Vec<_>, _>>()?.into_iter().partition(|process| process.once);
            let retained = matches!(mode, process::Mode::Release { .. });
            let run = |process| Box::pin(process::run(docker, &host.home, process, (&probes, &starting, &desired_names), retained));
            let mut answers = Vec::new();
            for process in once {
                answers.push(run(process).await?);
            }
            let other = join_all(continuous.into_iter().map(run)).await;
            Ok::<_, DeploymentError>(answers.into_iter().map(Ok).chain(other).collect::<Vec<_>>())
        };
        let failed = |source| LaunchFailure { app: app.id.name().clone(), source: Box::new(source) };
        match Box::pin(attempt).await {
            Ok(outcomes) => outcomes.into_iter().map(|outcome| outcome.map_err(failed)).collect(),
            Err(source) => vec![Err(failed(source))],
        }
    });
    Ok(join_all(app_results).await.into_iter().flatten().partition_result())
}

pub(crate) async fn promote(docker: &Docker, project: &Project, launched: &[Launch], bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let handovers = stream::iter(launched.iter().filter(|launch| launch.continuous())).map(async |launch| docker.complete_handover(project, &launch.name).await);
    let failures = handovers.buffer_unordered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await;
    NEVec::try_from_vec(failures.into_iter().flatten().collect()).map_or(Ok(()), |failures: NEVec<DockerError>| Err(DeploymentError::from(failures)))?;
    retire(docker, project, launched, bound).await
}

async fn retire(docker: &Docker, project: &Project, launched: &[Launch], bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let wanted = launched.iter().filter(|launch| launch.continuous()).map(|launch| launch.name.as_str()).collect::<BTreeSet<_>>();
    let owner = project.labels();
    let obsolete = docker.project_containers(project).await?.into_iter().filter(|held| {
        let labels = held.labels.as_ref();
        labelled(labels, WorkloadLabel::Application).is_some()
            && has_same_owner(labels, Some(&owner))
            && project.runs_currently(held)
            && !held.names.iter().flatten().any(|name| wanted.contains(name.trim_start_matches('/')))
    });
    let removed = stream::iter(obsolete)
        .map(async |held| docker.stop_and_remove(&held.id.ok_or_else(|| DockerError::Missing { subject: project.to_string() })?).await)
        .buffer_unordered(bound.get())
        .filter_map(async |result| result.err())
        .collect::<Vec<_>>()
        .await;
    NEVec::try_from_vec(removed).map_or(Ok(()), |failures| Err(failures.into()))
}

pub(crate) fn fingerprint(value: &impl serde::Serialize) -> Result<String, DeploymentError> { Ok(hex::encode(hmac_sha256::Hash::hash(&serde_jcs::to_vec(value)?))) }

pub(crate) fn overrides<'environment>(app: &App, environment: &'environment Environment) -> Option<&'environment zirbana::environment::Override> {
    environment.settings.iter().find(|setting| setting.app == app.id)
}

pub(crate) fn plain<'written>(app: &'written App, environment: Option<&'written Environment>) -> BTreeMap<&'written Key, &'written str> {
    let overrides = environment.and_then(|environment| overrides(app, environment));
    app.settings
        .iter()
        .filter_map(|(key, setting)| match setting {
            Setting::Plain(default) => Some((key, overrides.and_then(|stated| stated.values.get(key)).map_or(default.as_str(), String::as_str))),
            Setting::Secret => None,
        })
        .collect()
}

pub(crate) fn deployment_configuration(app: &App, plain: &BTreeMap<&Key, &str>, provided: Vec<(VariableName, SecretString)>) -> Result<(Vec<String>, Option<Vec<u8>>), DeploymentError> {
    match app.source {
        Source::Files(_) => site(app, plain, provided).map(|site| (Vec::new(), Some(site))),
        Source::Image(_) | Source::Base(_) => deployed_values(app, plain, provided).map(|variables| (variables, None)),
    }
}

fn deployed_values(app: &App, plain: &BTreeMap<&Key, &str>, values: Vec<(VariableName, SecretString)>) -> Result<Vec<String>, DeploymentError> {
    let provided = values.into_iter().collect::<BTreeMap<_, _>>();
    let missing = app
        .settings
        .iter()
        .filter(|(key, setting)| matches!(setting, Setting::Secret) && !provided.contains_key(&VariableName::from(*key)))
        .map(|(key, _)| Refusal::Unresolved {
            subject: Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() }),
            names: Subject::Secret(Secret::Named(app_variable(&app.id, key)).to_string()),
            within: Subject::Backend.into(),
        })
        .collect();
    NEVec::try_from_vec(missing).map_or(Ok(()), |missing| Err(DeploymentError::Unset(missing)))?;
    let runtime = iter::chain(provided.into_iter().map(|(name, value)| (name, value.expose_secret().to_owned())), plain.iter().map(|(&key, &value)| (VariableName::from(key), value.to_owned())))
        .collect::<BTreeMap<_, _>>();
    Ok(runtime.into_iter().map(|(name, value)| format!("{name}={value}")).collect())
}

pub(crate) fn settings(app: &App) -> Result<BTreeMap<VariableName, OsString>, DeploymentError> {
    let (values, missing): (BTreeMap<_, _>, Vec<_>) = app
        .settings
        .iter()
        .map(|(key, setting)| {
            let value = match setting {
                Setting::Plain(value) => OsString::from(value),
                Setting::Secret => {
                    let source = app_variable(&app.id, key);
                    std::env::var_os(source.as_ref()).ok_or_else(|| Refusal::Unresolved {
                        subject: Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() }),
                        names: Subject::Secret(Secret::Named(source).to_string()),
                        within: Box::new(Subject::Local),
                    })?
                }
            };
            Ok((VariableName::from(key), value))
        })
        .partition_result();
    NEVec::try_from_vec(missing).map_or(Ok(values), |missing| Err(DeploymentError::Unset(missing)))
}

fn runtime_values(document: &Document, app: &App, instances: &[Instance], serving: &BTreeMap<Name, Serving<'_>>, proxy: Option<&Name>) -> Result<Vec<String>, DeploymentError> {
    let settings = settings(app)?.into_iter().map(|(name, value)| {
        value.into_string().map(|value| (name.clone(), value)).map_err(|_| DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("Docker needs UTF-8 text for `{name}`") })
    });
    let resources = Bindings::new(instances)
        .connect(document, app, serving, Access::Bridge { proxy }, &BTreeMap::new())
        .map_err(|errors| DeploymentError::Driver(errors.into_nonempty_iter().map(crate::DriverError::from).collect()))?;
    let runtime = iter::chain(resources.into_iter().map(|(name, value)| Ok((name, value.expose_secret().to_owned()))), settings).collect::<Result<BTreeMap<_, _>, _>>()?;
    Ok(runtime.into_iter().map(|(name, value)| format!("{name}={value}")).collect())
}

pub fn public_configuration(app: &App, values: Vec<(VariableName, SecretString)>) -> Result<Vec<u8>, DeploymentError> { site(app, &plain(app, None), values) }

fn site(app: &App, plain: &BTreeMap<&Key, &str>, values: Vec<(VariableName, SecretString)>) -> Result<Vec<u8>, DeploymentError> {
    let public = app.connections().flat_map(|(_, connection)| connection.fields.into_iter().filter_map(|field| (!field.confidential).then_some(field.variable))).collect::<BTreeSet<_>>();
    if let Some((key, _)) = app.settings.iter().find(|(_, setting)| matches!(setting, Setting::Secret)) {
        return Err(DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("cannot publish the secret setting `{key}` from a file server") });
    }
    let stated = plain.iter().map(|(&key, &value)| (VariableName::from(key), value.to_owned()));
    let published = values.into_iter().filter(|(variable, _)| public.contains(variable)).map(|(variable, value)| (variable, value.expose_secret().to_owned()));
    let all = iter::chain(stated, published).map(|(key, value)| (key.to_string(), value)).collect::<BTreeMap<_, _>>();
    Ok(serde_json::to_vec(&all)?)
}
