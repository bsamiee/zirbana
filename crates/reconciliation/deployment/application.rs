use core::iter;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::Path;

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::{OnceCell, Semaphore};
use zirbana_docker::{Change, Daemon, Docker, DockerError, Holder, Project, belongs, changed, gone, network, session_labels};
use zirbana_document::{App, Category, Document, Environment, Id, Key, Kind, Name, Owner, Process, Refusal, Secret, Setting, Source, Subject, VariableName, app_secret, given, processes, secret};
use zirbana_plan::{Access, EngineHome, Instance, Run, Serving, connected};
use zirbana_state::Record;

use crate::DeploymentError;
use crate::host::Host;

mod durable;
mod image;
pub(crate) mod process;

pub(crate) use durable::recover;
pub(crate) use process::Answer;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("app `{app}` could not start: {source}")]
pub struct ApplicationFailure {
    pub app: Name,
    pub source: Box<DeploymentError>,
}

struct Requested<'document> {
    app: &'document App,
    rows: Vec<(Cow<'document, Name>, &'document Process, Option<NonZero<usize>>)>,
    plain: BTreeMap<&'document Key, &'document str>,
    configuration: Result<(Vec<String>, Option<Vec<u8>>), DeploymentError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn launched(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    document: &Document,
    host: &Host,
    instances: &[Instance],
    record: &Record,
    bound: NonZero<usize>,
) -> Result<Vec<Answer>, DeploymentError> {
    let proxy = instances.iter().find(|instance| instance.category == Category::ReverseProxy).map(Instance::name);
    let serving = crate::services::serving(record);
    let labels = session_labels(EngineHome::User(&host.home), &project.to_string())?;
    durable::recovering(docker, project, Some(&labels), bound).await?;
    let requested = document
        .apps
        .iter()
        .map(|app| Requested {
            app,
            rows: processes(app).map(|(name, row)| (name, row, None)).collect(),
            plain: plain(app, None),
            configuration: match app.source {
                Source::Files(_) =>
                    connected(app, instances, &serving, Access::Loopback).map_err(DeploymentError::from).and_then(|values| public_configuration(app, values)).map(|site| (Vec::new(), Some(site))),
                Source::Base(_) | Source::Image(_) => runtime_values(app, instances, &serving, proxy).map(|variables| (variables, None)),
            },
        })
        .collect();
    let started = reconciled((docker, daemon, project), host, &document.backend, requested, process::Mode::Session(&labels), bound).await?;
    retired(docker, project, Some(&labels), &started, bound).await?;
    Ok(started)
}

pub(crate) async fn deployed(
    target @ (docker, _, project): (&Docker, &Daemon, &Project),
    host: &Host,
    document: &Document,
    environment: &Environment,
    (machine, runs): (&Id<{ Kind::Machine }>, &[Run]),
    values: &BTreeMap<Id<{ Kind::App }>, Vec<(VariableName, SecretString)>>,
    bound: NonZero<usize>,
) -> Result<Vec<Answer>, DeploymentError> {
    recover(docker, project, bound).await?;
    let placement = runs
        .iter()
        .filter_map(|run| {
            let count = run.on.iter().find_map(|(at, copies)| (at == machine).then_some(*copies))?;
            Some((&run.process, count))
        })
        .collect::<BTreeMap<_, _>>();
    let requests = document
        .apps
        .iter()
        .filter_map(|app| {
            let rows = processes(app)
                .flat_map(|(name, row)| {
                    let reference = zirbana_document::ProcessReference { app: app.id.clone(), process: name.clone().into_owned() };
                    let copies = placement.get(&reference).map_or(0, |copies| copies.get());
                    (1..=copies).map(move |replica| (name.clone(), row, NonZero::new(replica)))
                })
                .collect::<Vec<_>>();
            (!rows.is_empty()).then(|| {
                let plain = plain(app, Some(environment));
                let provided = values.get(&app.id).map_or_else(Vec::new, Clone::clone);
                let configuration = match app.source {
                    Source::Files(_) => site(app, &plain, provided).map(|site| (Vec::new(), Some(site))),
                    Source::Image(_) | Source::Base(_) => deployed_values(app, &plain, provided).map(|variables| (variables, None)),
                };
                Requested { app, rows, plain, configuration }
            })
        })
        .collect();
    let launched = reconciled(target, host, &document.backend, requests, process::Mode::Durable, bound).await?;
    retired(docker, project, None, &launched, bound).await?;
    Ok(launched)
}

async fn reconciled(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    host: &Host,
    backend: &Name,
    requested: Vec<Requested<'_>>,
    mode: process::Mode<'_>,
    bound: NonZero<usize>,
) -> Result<Vec<Answer>, DeploymentError> {
    if requested.is_empty() {
        return Ok(Vec::new());
    }
    let bridge = network(project);
    match gone(docker.inspect_network(&bridge.name, None).await)? {
        Some(held) if belongs(held.labels.as_ref(), project) => Ok(()),
        Some(held) => Err(DockerError::Held(nev![zirbana_docker::Held { name: bridge.name, holder: Holder::Network(held.id) }]).into()),
        None => Box::pin(changed(docker, Change::CreateNetwork(Box::new(bridge)))).await.map_err(DeploymentError::from),
    }?;
    let (snapshot, probes, starting) = (OnceCell::new(), OnceCell::new(), Semaphore::new(bound.get()));
    let desired_names = requested.iter().flat_map(|Requested { app, rows, .. }| rows.iter().map(move |(name, _, replica)| process::name(project, app.id.name(), name, *replica))).collect();
    let (ran, failed): (Vec<_>, Vec<_>) = join_all(requested.into_iter().map(async |Requested { app, rows, plain, configuration }| {
        let attempt = async {
            let rows = rows.into_iter().map(|(name, row, replica)| process::settings(app, (&name, row)).map(|settings| (name, row, replica, settings))).collect::<Result<Vec<_>, _>>()?;
            let (variables, site) = configuration?;
            let loading = starting.acquire().await.map_err(std::io::Error::other)?;
            let input = match app.source {
                Source::Image(_) => None,
                Source::Base(_) | Source::Files(_) => Some(snapshot.get_or_try_init(|| image::input(&host.home, Path::new("."))).await?),
            };
            let image = image::image((docker, daemon), host, backend, app, input, &plain, bound).await?;
            drop(loading);
            let prepared = rows.into_iter().map(|(name, row, replica, settings)| process::wanted(project, daemon, app, (&name, row, settings), (mode, replica), &image, (&variables, site.as_deref())));
            let (once, continuous): (Vec<_>, Vec<_>) = prepared.collect::<Result<Vec<_>, _>>()?.into_iter().partition(|process| process.once);
            let run = |process| Box::pin(process::run(docker, project, &host.home, process, (&probes, &starting, &desired_names)));
            let mut answers = Vec::new();
            for process in once {
                answers.push(run(process).await?);
            }
            let other = match mode {
                process::Mode::Durable => {
                    for process in continuous {
                        answers.push(run(process).await?);
                    }
                    Vec::new()
                }
                process::Mode::Session(_) => join_all(continuous.into_iter().map(run)).await,
            };
            Ok::<_, DeploymentError>(answers.into_iter().map(Ok).chain(other).collect::<Vec<_>>())
        };
        let failed = |source| ApplicationFailure { app: app.id.name().clone(), source: Box::new(source) };
        match Box::pin(attempt).await {
            Ok(outcomes) => outcomes.into_iter().map(|outcome| outcome.map_err(failed)).collect(),
            Err(source) => vec![Err(failed(source))],
        }
    }))
    .await
    .into_iter()
    .flatten()
    .partition_result();
    NEVec::try_from_vec(failed).map_or(Ok(ran), |failures| Err(DeploymentError::Applications(failures)))
}

async fn retired(docker: &Docker, project: &Project, labels: Option<&HashMap<String, String>>, launched: &[Answer], bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let containers = durable::listed(docker, project, labels).await?;
    let wanted = launched.iter().filter(|answer| answer.continuous()).map(|answer| answer.name.as_str()).collect::<BTreeSet<_>>();
    let obsolete = containers.into_iter().filter(|container| !container.names.iter().flatten().any(|name| wanted.contains(name.trim_start_matches('/'))));
    let removed = stream::iter(obsolete)
        .map(async |container| {
            let id = container.id.ok_or_else(|| DockerError::Unanswered { subject: project.to_string() })?;
            durable::retired(docker, &id).await
        })
        .buffer_unordered(bound.get())
        .filter_map(async |result| result.err())
        .collect::<Vec<_>>()
        .await;
    NEVec::try_from_vec(removed).map_or(Ok(()), |failures| Err(failures.into()))
}

fn fingerprint(value: &impl serde::Serialize) -> Result<String, DeploymentError> { Ok(hex::encode(hmac_sha256::Hash::hash(&serde_jcs::to_vec(value)?))) }

pub(crate) fn overrides<'environment>(app: &App, environment: &'environment Environment) -> Option<&'environment zirbana_document::Override> {
    environment.settings.iter().find(|setting| setting.app == app.id)
}

fn plain<'written>(app: &'written App, environment: Option<&'written Environment>) -> BTreeMap<&'written Key, &'written str> {
    let overrides = environment.and_then(|environment| overrides(app, environment));
    app.settings
        .iter()
        .filter_map(|(key, setting)| match setting {
            Setting::Plain(default) => Some((key, overrides.and_then(|stated| stated.values.get(key)).map_or(default.as_str(), String::as_str))),
            Setting::Secret => None,
        })
        .collect()
}

fn deployed_values(app: &App, plain: &BTreeMap<&Key, &str>, values: Vec<(VariableName, SecretString)>) -> Result<Vec<String>, DeploymentError> {
    let provided = values.into_iter().collect::<BTreeMap<_, _>>();
    let missing = app
        .settings
        .iter()
        .filter(|(key, setting)| matches!(setting, Setting::Secret) && !provided.contains_key(&VariableName::from(*key)))
        .map(|(key, _)| Refusal::Unresolved {
            subject: Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() }),
            names: Subject::Secret(Secret::Named(app_secret(&app.id, key))),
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
                    let source = app_secret(&app.id, key);
                    std::env::var_os(source.as_ref()).ok_or_else(|| Refusal::Unresolved {
                        subject: Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() }),
                        names: Subject::Secret(Secret::Named(source)),
                        within: Box::new(Subject::Local),
                    })?
                }
            };
            Ok((VariableName::from(key), value))
        })
        .partition_result();
    NEVec::try_from_vec(missing).map_or(Ok(values), |missing| Err(DeploymentError::Unset(missing)))
}

fn runtime_values(app: &App, instances: &[Instance], serving: &BTreeMap<Name, Serving<'_>>, proxy: Option<&Name>) -> Result<Vec<String>, DeploymentError> {
    let settings = settings(app)?.into_iter().map(|(name, value)| {
        value.into_string().map(|value| (name.clone(), value)).map_err(|_| DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("Docker needs UTF-8 text for `{name}`") })
    });
    let resources = connected(app, instances, serving, Access::Bridge { proxy })?;
    let runtime = iter::chain(resources.into_iter().map(|(name, value)| Ok((name, value.expose_secret().to_owned()))), settings).collect::<Result<BTreeMap<_, _>, _>>()?;
    Ok(runtime.into_iter().map(|(name, value)| format!("{name}={value}")).collect())
}

pub fn public_configuration(app: &App, values: Vec<(VariableName, SecretString)>) -> Result<Vec<u8>, DeploymentError> { site(app, &plain(app, None), values) }

fn site(app: &App, plain: &BTreeMap<&Key, &str>, values: Vec<(VariableName, SecretString)>) -> Result<Vec<u8>, DeploymentError> {
    let public = given(app).flat_map(|(_, need)| need.variables.into_iter().filter_map(|(property, variable)| (!secret(property)).then_some(variable))).collect::<BTreeSet<_>>();
    if let Some((key, _)) = app.settings.iter().find(|(_, setting)| matches!(setting, Setting::Secret)) {
        return Err(DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("cannot publish the secret setting `{key}` from a file server") });
    }
    let stated = plain.iter().map(|(&key, &value)| (VariableName::from(key), value.to_owned()));
    let published = values.into_iter().filter(|(variable, _)| public.contains(variable)).map(|(variable, value)| (variable, value.expose_secret().to_owned()));
    let all = iter::chain(stated, published).map(|(key, value)| (key.to_string(), value)).collect::<BTreeMap<_, _>>();
    Ok(serde_json::to_vec(&all)?)
}
