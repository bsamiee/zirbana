use core::num::NonZero;
use std::error::Report;
use std::ffi::OsString;
use std::process::ExitCode;

use bollard::models::ContainerSummaryStateEnum;
use bollard::query_parameters::LogsOptions;
use futures::{StreamExt, stream};
use itertools::Itertools;
use zirbana_docker::{Docker, Label, Project, dialed, labelled, project};
use zirbana_document::{Document, Id, Kind, LOCAL, Member, Name, SYSTEM, literal};
use zirbana_plan::{EngineHome, Hosting, Instance, OWN, bindings};
use zirbana_ssh::Connection;

use crate::host::{Host, Run, processors};
use crate::plan::{Target, local_resources};
use crate::{DeploymentError, DriverError, inventory, remote};

// --- [MODELS] --------------------------------------------------------------------------

enum Destination {
    Machine(Connection),
    Container { docker: Docker, id: String, client: Vec<String> },
}

struct Service {
    name: Name,
    client: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Connect,
    Logs,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn service<P>(document: &Document, instances: &[Instance<P>], name: &str, member: impl Fn(&P) -> Option<Member>) -> Result<Option<Service>, DeploymentError> {
    let request = name
        .split_once('.')
        .and_then(|(app, key)| {
            let owner = document.apps.iter().find(|row| row.id.name().as_ref() == app)?;
            bindings(owner, instances).find_map(|(property, _, binding)| (property.as_ref() == key).then_some(binding))
        })
        .transpose()?;
    let instance = request.as_ref().map(|binding| binding.instance).or_else(|| {
        instances.iter().find(|part| part.name().as_ref() == name || part.declared().is_some_and(|id| id.to_string() == name) || part.shares.iter().any(|share| share.owner.to_string() == name))
    });
    let Some(instance) = instance else { return Ok(None) };
    let client = match member(&instance.placed) {
        Some(Member::Postgres) => {
            let share = request.map(|binding| binding.share).or_else(|| instance.shares.iter().find(|share| share.owner.to_string() == name));
            let database = share.map_or("postgres", |share| &share.spelling);
            ["psql", "-X", "-U", database, "-d", database].map(str::to_owned).into()
        }
        Some(Member::Valkey) => vec!["valkey-cli".to_owned()],
        Some(Member::Seaweedfs | Member::Rustfs | Member::Traefik | Member::Zitadel) => Vec::new(),
        None => return Err(DeploymentError::Unsupported { target: instance.name().clone(), reason: "the service runs at its provider".to_owned() }),
    };
    Ok(Some(Service { name: instance.name().clone(), client }))
}

async fn destination(document: &Document, target: &Target, host: &Host, subject: &str, access: Access) -> Result<Destination, DeploymentError> {
    let (scope, request) = subject.split_once('/').map_or((None, subject), |(peer, component)| (Some(peer.strip_prefix("machine:").unwrap_or(peer)), component));
    let explicit = scope.is_none().then_some(request).and_then(|reference| reference.strip_prefix("machine:"));
    let failed = |reason| DeploymentError::Destination { name: subject.to_owned(), reason };
    if explicit.is_some() && access == Access::Logs {
        return Err(failed("choose an app process or a service on the machine".to_owned()));
    }
    let (bound, environment) = (processors()?, target.environment(document)?);
    let machine = |name: &str| failed(format!("the environment holds no machine `{name}`"));
    let (project, part, engines, login) = match environment {
        None => {
            let here = literal!(Name, LOCAL);
            if let Some(name) = explicit.or(scope.filter(|&name| name != here.as_ref())) {
                return Err(machine(name));
            }
            let resources = local_resources(document)?;
            let engine = zirbana_docker::local(SYSTEM, EngineHome::User(&host.home)).await?.ok_or_else(|| DeploymentError::NoDocker { backend: document.backend.clone() })?;
            let part = service(document, &resources.instances, request, |member| Some(*member));
            (project(&document.backend, &here), part, vec![(here, Ok(engine))], None)
        }
        Some(named) => {
            let selected = explicit.or(scope);
            if let Some(peer) = selected
                && !named.machines.iter().any(|node| node.id.name().as_ref() == peer)
            {
                return Err(machine(peer));
            }
            let placement = zirbana_plan::placed(document, named).map_err(|refusals| DeploymentError::Refused { refusals, environment: Some(named.id.name().clone()) })?;
            let machines = || named.machines.iter().filter(|node| selected.is_none_or(|peer| node.id.name().as_ref() == peer));
            let (held, _, native) = inventory::inputs(document, named, &placement, host).await;
            let accounts = zirbana_vendors::Accounts::new(&held.names, native);
            let (mut reached, _) = remote::access(document, named, host, &held, &accounts, machines(), bound).await?;
            let available = |node: &zirbana_document::Machine, result: Option<Result<_, DeploymentError>>| {
                result.unwrap_or_else(|| Err(DeploymentError::Unsupported { target: node.id.name().clone(), reason: format!("{} has no SSH transport", node.capacity) }))
            };
            if let Some(peer) = explicit {
                let node = machines().next().ok_or_else(|| machine(peer))?;
                let name = node.id.name();
                return available(node, reached.remove(name))?.connected(name).map(Destination::Machine);
            }
            let login = machines().find(|node| access == Access::Connect && scope.is_none() && node.id.name().as_ref() == request).map(|node| {
                let name = node.id.name();
                (name.clone(), available(node, reached.remove(name)).and_then(|entry| entry.connected(name)))
            });
            let peers = machines().filter(|node| login.as_ref().is_none_or(|(name, _)| node.id.name() != name)).map(|node| {
                let name = node.id.name();
                let docker = available(node, reached.remove(name)).and_then(|entry| entry.connected(name)).and_then(|connection| dialed(&connection).map_err(DeploymentError::from));
                (name.clone(), docker)
            });
            let own = login.as_ref().and_then(|(name, connected)| connected.as_ref().ok().map(|connection| (name.clone(), dialed(connection).map_err(DeploymentError::from))));
            let part = service(document, &placement.resources.instances, request, |placed| match placed.form {
                Hosting::Machine { member, .. } => Some(member),
                Hosting::Vendor(_) => None,
            });
            let engines = peers.chain(own).collect();
            (project(&document.backend, named.id.name()), part, engines, login)
        }
    };
    let listed = stream::iter(engines)
        .map(async |(source, docker)| {
            let read = async {
                let docker = docker?;
                let matches = candidates(&docker, &project, request, part.as_ref().ok().and_then(Option::as_ref), access).await?;
                let peer = source.clone();
                Ok::<_, DeploymentError>(matches.into_iter().map(move |(label, id, client)| (format!("{peer}/{label}"), Destination::Container { docker: docker.clone(), id, client })))
            };
            read.await.map_err(|error| (source, error))
        })
        .buffer_unordered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let (found, unread): (Vec<_>, Vec<_>) = listed.into_iter().partition_result();
    let (shell, unreachable) = match login {
        Some((name, Ok(shell))) => (Some((format!("machine:{name}"), Destination::Machine(shell))), None),
        Some((_, Err(error))) => (None, Some(error)),
        None => (None, None),
    };
    match found.into_iter().flatten().chain(shell).exactly_one() {
        Ok((_, reached)) => {
            unread.into_iter().for_each(|(peer, error)| tracing::warn!(%peer, error = %Report::new(error), "could not inspect a machine for the requested component"));
            Ok(reached)
        }
        Err(options) => {
            let choices = options.map(|(label, _)| label).sorted().join(", ");
            Err(if choices.is_empty() {
                unreachable.or_else(|| part.err()).unwrap_or_else(|| match unread.into_iter().exactly_one() {
                    Ok((_, error)) => error,
                    Err(peers) => {
                        let reasons = peers.sorted_by(|(left, _), (right, _)| left.cmp(right)).format_with("\n", |(peer, error), out| out(&format_args!("{peer}: {}", Report::new(error)))).to_string();
                        failed(if reasons.is_empty() { format!("no such machine or deployed container in {project}") } else { reasons })
                    }
                })
            } else {
                failed(format!("choose one of {choices}"))
            })
        }
    }
}

async fn candidates(docker: &Docker, project: &Project, name: &str, service: Option<&Service>, access: Access) -> Result<Vec<(String, String, Vec<String>)>, DeploymentError> {
    let prefix = format!("{OWN}{project}.app.");
    let expected = service.map(|part| zirbana_docker::name(project, &part.name));
    let containers = docker.project_containers(project).await.map_err(DriverError::from)?;
    Ok(containers
        .into_iter()
        .filter(|held| access == Access::Logs || held.state == Some(ContainerSummaryStateEnum::RUNNING))
        .filter_map(|held| {
            let labels = held.labels.as_ref();
            let actual = held.names.as_deref()?.first()?.strip_prefix('/')?;
            let stored = labelled(labels, Label::Name)?;
            let (label, client) = match labelled(labels, Label::Application) {
                Some(process) => {
                    let full = actual.strip_prefix(&prefix)?;
                    let (app, component) = process.split_once('.')?;
                    let canonical = full == process
                        || full
                            .strip_prefix(process)
                            .and_then(|suffix| suffix.strip_prefix('.'))
                            .is_some_and(|replica| replica.parse::<NonZero<usize>>().is_ok_and(|index| index.to_string() == replica));
                    let named = stored == actual || labelled(labels, Label::Session).is_some() && stored.strip_prefix("container:") == Some(component);
                    let requested = [app, process, full].contains(&name.strip_prefix("app:").unwrap_or(name));
                    (canonical && named && requested && labelled(labels, Label::Cutover).is_none()).then(|| (format!("app:{full}"), Vec::new()))?
                }
                None => {
                    let identity = stored.parse::<Id<{ Kind::Container }>>().ok()?;
                    let primary = expected.as_deref() == Some(actual);
                    let selected = primary || [stored, identity.name().as_ref()].contains(&name);
                    (actual == zirbana_docker::name(project, identity.name()) && selected)
                        .then(|| (stored.to_owned(), service.filter(|_| primary).map_or_else(Vec::new, |part| part.client.clone())))?
                }
            };
            Some((label, held.id?, client))
        })
        .collect())
}

pub async fn connect(run: &mut Run, document: &Document, target: &Target, host: &Host, name: &str, command: &[OsString]) -> Result<ExitCode, DeploymentError> {
    let reached = run.bounded(async || destination(document, target, host, name, Access::Connect).await).await?;
    match reached {
        Destination::Machine(machine) => {
            run.bound(None);
            run.bounded(async || Ok(machine.shell(command).await?)).await
        }
        Destination::Container { docker, id, client } => {
            let argv = match command {
                [] if client.is_empty() => vec!["sh".to_owned()],
                [] => client,
                [_, ..] => command
                    .iter()
                    .map(|arg| arg.to_str().map(str::to_owned).ok_or_else(|| DeploymentError::Destination { name: name.to_owned(), reason: "Docker commands require UTF-8 arguments".to_owned() }))
                    .collect::<Result<_, _>>()?,
            };
            attached(run, &docker, &id, argv).await
        }
    }
}

pub async fn logs(run: &mut Run, document: &Document, target: &Target, host: &Host, name: &str, options: LogsOptions) -> Result<(), DeploymentError> {
    let reached = run.bounded(async || destination(document, target, host, name, Access::Logs).await).await?;
    let Destination::Container { docker, id, client: _ } = reached else {
        return Err(DeploymentError::Destination { name: name.to_owned(), reason: "choose an app process or a service on the machine".to_owned() });
    };
    let follow = options.follow;
    let print = async || output(docker.logs(&id, Some(options)), false).await;
    if follow { run.held(print).await } else { run.bounded(print).await }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod terminal;
use terminal::{attached, output};
