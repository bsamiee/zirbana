use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{FutureExt, StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use secrecy::SecretSlice;
use serde::Serialize;
use uuid::Uuid;
use zirbana::reference::{Address, Kind, LOCAL};
use zirbana::secrets::Source;
use zirbana::{environment::Environment, errors::grouped, reference::Segment};
use zirbana::{names::Name, project::Document, provider::Store};
use zirbana_state::{Claim, Holder, Readers, Scope, StateFailure, records::Fingerprint};

use crate::delivery::preview;
use crate::host::{Host, Run};
use crate::state::{ClaimStore, Committed, DeploymentIdentity, Observation, Snapshot, state_key};
use crate::{DeploymentError, accounts::Secrets, disclosure::Withheld};

// --- [MODULES] -------------------------------------------------------------------------

mod repair;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Inspection {
    pub backend: Name,
    pub environment: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub readers: Option<Readers>,
    pub holders: Vec<Holder>,
    pub state: Option<Box<StateRecord>>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct StateRecord {
    pub basis: Fingerprint,
    pub revisions: Vec<Committed>,
    pub pending: Option<DeploymentIdentity>,
    pub applied: Option<DeploymentIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation: Option<crate::rotation::Rotated>,
    pub contents: Withheld<Snapshot>,
}

impl fmt::Display for Inspection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "State of {}.{}", self.backend, self.environment)?;
        self.readers.iter().try_for_each(|readers| write!(out, "{}", recipients(readers)))?;
        self.holders.iter().try_for_each(|held| writeln!(out, "Claimed {held}"))?;
        let Some(StateRecord { basis, revisions, pending, applied, rotation, contents }) = self.state.as_deref() else { return writeln!(out, "No recorded state") };
        writeln!(out, "State basis {basis}")?;
        contents.rollback_hold.iter().try_for_each(|rollback| writeln!(out, "Delivery held at rollback {rollback}"))?;
        [("Pending", pending), ("Applied", applied)]
            .into_iter()
            .try_for_each(|(label, identity)| identity.iter().try_for_each(|identity| writeln!(out, "{label} release {} ({})", identity.revision, identity.fingerprint)))?;
        revisions.iter().try_for_each(|committed| writeln!(out, "Committed revision {committed}"))?;
        rotation.iter().try_for_each(|held| write!(out, "{held}"))?;
        for (address, record) in &contents.records {
            record.standing.iter().filter(|_| address.kind() == Kind::Release).try_for_each(|request| writeln!(out, "{address} is {} since {}", request.id, request.at))?;
            contents.removable(address).ok().flatten().iter().try_for_each(|held| writeln!(out, "{address} is {}", held.identity.id))?;
            record
                .left
                .iter()
                .filter_map(|order| Some((address.child(Segment::Order(order.id)), order.object().ok()??)))
                .try_for_each(|(order, object)| writeln!(out, "{order} failed and left {}", object.identity.id))?;
            record.open().iter().try_for_each(|request| {
                let state = if request.receipt.is_some() { "sent" } else { "not sent" };
                writeln!(out, "{address} has request {} to {} it since {}, {state}", request.id, request.action, request.at)
            })?;
        }
        contents.hosts.keys().try_for_each(|name| writeln!(out, "Machine {name} has a recorded SSH identity"))?;
        contents.stored().try_for_each(|(instance, machine)| writeln!(out, "Instance {instance} on {machine}"))
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct History {
    pub environment: Name,
    pub revisions: Vec<Committed>,
}

impl fmt::Display for History {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Revision history for {}", self.environment)?;
        self.revisions.iter().try_for_each(|committed| writeln!(out, "  {committed}"))
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ClaimRemoval {
    pub environment: Name,
    pub addresses: Vec<Address>,
    pub removed: Vec<Holder>,
}

impl fmt::Display for ClaimRemoval {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, addresses, removed } = self;
        match (removed.as_slice(), addresses.as_slice()) {
            ([], []) => writeln!(out, "Unlock ended no claims in {environment}"),
            ([], addresses) => writeln!(out, "Unlock ended no claims overlapping {} in {environment}", addresses.iter().format(", ")),
            (removed, _) => removed.iter().try_for_each(|holder| writeln!(out, "Ended the claim on {environment} {holder}")),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Rewritten {
    pub backend: Name,
    #[serde(flatten)]
    pub rewrite: Rewrite,
    pub completed: BTreeSet<Partition>,
    pub remaining: BTreeSet<Partition>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema, derive_more::Display)]
#[serde(tag = "kind", content = "name", rename_all = "camelCase")]
pub enum Partition {
    #[display("{_0}")]
    Environment(Name),
    #[display("preview {_0}")]
    Preview(Name),
    #[display("preview index")]
    PreviewIndex,
}

impl Partition {
    fn stored(&self, store: &ClaimStore) -> zirbana_state::Environment {
        match self {
            Self::Environment(name) => store.environment(name),
            Self::Preview(name) => store.previews().environment(name),
            Self::PreviewIndex => store.previews().environment(&preview::index()),
        }
    }

    async fn acquire(&self, store: &ClaimStore, holder: &Holder, rewrite: &Rewrite) -> Result<Option<Claims>, DeploymentError> {
        let environment = self.stored(store);
        let moving = matches!(rewrite, Rewrite::Moved { .. });
        let queue = match self {
            Self::PreviewIndex => None,
            _ => match environment.partition("runs").claim(Scope::everything(), holder).await {
                Err(StateFailure::Moved { .. }) if moving => None,
                held => Some(held?),
            },
        };
        match environment.claim(Scope::everything(), holder).await {
            Ok(main) => Ok(Some(Claims { main, queue })),
            Err(StateFailure::Moved { .. }) if moving => release_queue(queue, Ok(None)).await,
            Err(error) => release_queue(queue, Err(error)).await,
        }
    }
}

struct Claims {
    main: Claim<Address, Snapshot>,
    queue: Option<Claim<Uuid, Timestamp>>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Rewrite {
    Moved {
        from: Withheld<Option<Box<Store>>>,
        to: Withheld<Option<Box<Store>>>,
    },
    Shared {
        #[schemars(with = "String")]
        readers: Readers,
    },
}

impl fmt::Display for Rewritten {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { backend, rewrite, completed, remaining } = self;
        match rewrite {
            Rewrite::Moved { from, to } => writeln!(out, "Moving the state of {backend} from {} to {}", placed((**from).as_deref()), placed((**to).as_deref()))?,
            Rewrite::Shared { readers } => write!(out, "Sealing the state of {backend}\n{}", recipients(readers))?,
        }
        completed.iter().try_for_each(|environment| writeln!(out, "  {environment} done"))?;
        remaining.iter().try_for_each(|environment| writeln!(out, "  {environment} is not finished"))?;
        match rewrite {
            _ if !remaining.is_empty() => writeln!(out, "Keep the definition and run the same command again to finish"),
            Rewrite::Moved { to, .. } if to.is_none() => writeln!(out, "Remove `state` from the definition"),
            Rewrite::Moved { to, .. } => writeln!(out, "Set `state` in the definition to {}", serde_json::to_string(to).map_err(|_| fmt::Error)?),
            Rewrite::Shared { .. } if completed.is_empty() => writeln!(out, "No environment has state yet. Share again after the first `apply`"),
            Rewrite::Shared { .. } => Ok(()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn recipients(readers: &Readers) -> impl fmt::Display { fmt::from_fn(|out| readers.iter().try_for_each(|reader| writeln!(out, "Reader {}…", reader.get(..24).unwrap_or(reader)))) }

fn placed(store: Option<&Store>) -> String { store.map_or_else(|| "the files of this computer".to_owned(), ToString::to_string) }

// --- [ONE_ENVIRONMENT]

pub async fn inspect(run: &Run, document: &Document, host: &Host, environment: &Name) -> Result<Inspection, DeploymentError> {
    run.bounded(async || {
        let storage = stored(document, host, environment, ClaimStore::declared).await?;
        let Observation { snapshot, holders, readers } = storage.inspect(environment).await?;
        let readers = match readers {
            None if document.state.is_some() && environment.as_ref() != LOCAL => storage.environment(environment).readers().await?,
            recorded => recorded,
        };
        let recorded = snapshot.map(|state| {
            let (basis, revisions, pending, applied) = (state.basis()?, state.history().collect(), state.pending().cloned(), state.applied().cloned());
            let rotation = state.rotation.as_ref().map(|held| held.receipt(environment));
            Ok::<_, DeploymentError>(Box::new(StateRecord { basis, revisions, pending, applied, rotation, contents: state.into() }))
        });
        Ok(Inspection { backend: document.backend.clone(), environment: environment.clone(), readers, holders, state: recorded.transpose()? })
    })
    .await
}

pub async fn history(run: &Run, document: &Document, host: &Host, environment: &Name, limit: Option<NonZero<usize>>) -> Result<History, DeploymentError> {
    let state = run.bounded(async || Ok::<_, DeploymentError>(stored(document, host, environment, ClaimStore::declared).await?.read(environment).await?)).await?;
    Ok(History { environment: environment.clone(), revisions: state.history().take(limit.map_or(usize::MAX, NonZero::get)).collect() })
}

pub async fn unlock(run: &Run, document: &Document, host: &Host, environment: Name, addresses: &[Address]) -> Result<ClaimRemoval, DeploymentError> {
    let scope = if addresses.is_empty() { Scope::everything() } else { Scope::write(addresses) };
    run.bounded(async || {
        let storage = stored(document, host, &environment, ClaimStore::unread).await?;
        let removed = storage.environment(&environment).take_over(&scope).await?;
        Ok(ClaimRemoval { environment, addresses: addresses.to_vec(), removed })
    })
    .await
}

pub(crate) async fn readers(run: &Run, document: &Document, host: &Host, environment: &Name) -> Result<Option<Readers>, DeploymentError> {
    run.bounded(async || {
        let store = stored(document, host, environment, ClaimStore::declared).await?;
        let store = if document.environment(environment).is_some_and(|target| target.preview) { store.previews() } else { store };
        Ok(store.environment(environment).readers().await?)
    })
    .await
}

pub(crate) async fn unsealed(run: &Run, document: &Document, host: &Host, environment: &Name, sealed: &[u8]) -> Result<SecretSlice<u8>, DeploymentError> {
    run.bounded(async || Ok(state_key(&Secrets::state(document, document.environment(environment), host).await?, "this saved plan")?.open(sealed)?)).await
}

// --- [EVERY_ENVIRONMENT]

pub async fn transfer(run: &Run, document: &Document, host: &Host, to: Option<Store>) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
    let settled = || {
        let reason = "the definition already keeps its state there. Move with the definition that names the previous store".to_owned();
        DeploymentError::Destination { name: placed(to.as_ref()), reason }
    };
    (document.state != to).ok_or_else(settled)?;
    let (target, holder) = (Document { state: to, ..document.clone() }.compile()?.into_document(), host.claimant("state move"));
    let rewrite = Rewrite::Moved { from: document.state.clone().map(Box::new).into(), to: target.state.clone().map(Box::new).into() };
    let open = async |held: &Secrets| ClaimStore::declared_with(&target, host, held).await;
    let moving = each(run, document, host, &holder, rewrite, open, async |origin, destination, environment, claim| {
        let (from, target_store) = (environment.stored(origin), environment.stored(destination));
        match claim {
            None => from.transfer::<Address, Snapshot>(&target_store, &holder).await?,
            Some(Claims { main, mut queue }) => {
                let moved = main
                    .transfer(&target_store, &holder, async |_| {
                        crate::delivery::transfer(&from, &target_store, &holder).await?;
                        crate::controller::transfer(&from, &target_store, &holder).await?;
                        crate::monitoring::transfer(&from, &target_store, &holder).await?;
                        crate::workloads::transfer(&from, &target_store, &holder).await?;
                        match environment {
                            Partition::PreviewIndex => Ok(()),
                            _ => crate::runs::transfer(&from, &target_store, &holder, queue.take()).await,
                        }
                    })
                    .await;
                release_queue(queue, moved).await?;
            }
        }
        crate::monitoring::moved(run, &target, host, &target_store, environment).await
    });
    Box::pin(moving).await
}

pub async fn share(run: &Run, document: &Document, host: &Host, readers: Readers) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
    let local = || DeploymentError::Destination { name: placed(None), reason: "its files are open to this user alone. Move the state to a shared store first".to_owned() };
    document.state.as_ref().ok_or_else(local)?;
    let (rewrite, holder) = (Rewrite::Shared { readers: readers.clone() }, host.claimant("state share"));
    let sealing = each(
        run,
        document,
        host,
        &holder,
        rewrite,
        async |_: &Secrets| Ok(()),
        async |store, &(), environment, claim| {
            let stored = environment.stored(store);
            let Claims { main, mut queue } = claim.ok_or_else(|| StateFailure::conflict(&stored, "has moved"))?;
            let shared = Box::pin(main.share(&readers, async |_| {
                crate::delivery::share(&stored, &readers, &holder).await?;
                crate::controller::share(&stored, &readers, &holder).await?;
                crate::monitoring::share(&stored, &readers, &holder).await?;
                crate::workloads::share(&stored, &readers, &holder).await?;
                OptionFuture::from(queue.take().map(|queue| crate::runs::share(&stored, &readers, &holder, queue))).await.transpose().map(drop)
            }))
            .await;
            release_queue(queue, shared).await
        },
    );
    Box::pin(sealing).await
}

async fn each<Beside>(
    run: &Run,
    document: &Document,
    host: &Host,
    holder: &Holder,
    rewrite: Rewrite,
    beside: impl AsyncFn(&Secrets) -> Result<Beside, DeploymentError>,
    change: impl AsyncFn(&ClaimStore, &Beside, &Partition, Option<Claims>) -> Result<(), DeploymentError>,
) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
    let open = async |source: &Source| {
        let secrets = Secrets::read(source, host).await?;
        Ok::<_, DeploymentError>((ClaimStore::declared_with(document, host, &secrets).await?, beside(&secrets).await?))
    };
    let primary = document.secret_sources(preview::index_environment(document)).state;
    let index = Partition::PreviewIndex;
    let (store, other, claim) = run
        .bounded(async || {
            let (store, other) = open(primary).await?;
            let claim = index.acquire(&store, holder, &rewrite).await?;
            Ok::<_, DeploymentError>((store, other, claim))
        })
        .await?;
    let opening = run.bounded(async || {
        let mut normal = store.environments().await?;
        normal.extend(document.environments.iter().map(|environment| environment.id.name().clone()));
        let previewed = claim.as_ref().map(|held| preview::environments(held.main.found())).transpose()?.unwrap_or_default();
        let listed = normal.into_iter().map(|name| (document.secret_sources(document.environment(&name)).state, [Partition::Environment(name)]));
        let listed = listed.chain(previewed.iter().map(|(name, environment)| (document.secret_sources(Some(environment)).state, [Partition::Preview(name.clone())])));
        let mut configured = grouped::<_, _, BTreeSet<_>>(listed);
        let first = configured.remove(&primary).unwrap_or_default();
        let others = stream::iter(configured).map(async |(config, partitions)| (open(config).await, partitions));
        let others = others.buffered(run.parallel.get()).collect::<Vec<_>>().await;
        let (opened, unread): (Vec<_>, Vec<_>) = others.into_iter().partition_map(|(result, partitions)| match result {
            Ok(stores) => Either::Left((stores, partitions)),
            Err(error) => Either::Right((partitions, error)),
        });
        Ok::<_, DeploymentError>((first, opened, unread))
    });
    let (first, opened, unread) = match opening.await {
        Ok(opened) => opened,
        Err(error) => {
            let release = OptionFuture::from(claim.as_ref().map(|held| held.main.release())).await.transpose();
            return DeploymentError::cleaned(Err(error), release.map(drop).map_err(DeploymentError::from));
        }
    };
    let leading = ((store, other), first);
    let listed = core::iter::once(&leading).chain(&opened).flat_map(|(stores, environments)| environments.iter().map(move |environment| (stores, environment)));
    let interrupted = run.interrupted().shared();
    let changing = stream::iter(listed.clone()).take_until(interrupted.clone()).map(async |((source, companion), environment)| {
        let result = match environment.acquire(source, holder, &rewrite).await {
            Ok(lease) => change(source, companion, environment, lease).await,
            Err(failure) => Err(failure),
        };
        (environment, result)
    });
    let changed = changing.buffer_unordered(run.parallel.get()).collect::<BTreeMap<_, _>>().await;
    let ended = interrupted.now_or_never().map(|cancel| run.ended(cancel));
    let inaccessible = unread.iter().flat_map(|(partitions, _)| partitions);
    let index_can_move = ended.is_none()
        && !inaccessible.clone().any(|partition| matches!(partition, Partition::Preview(_)))
        && changed.iter().all(|(partition, result)| !matches!(partition, Partition::Preview(_)) || result.is_ok());
    let ((origin, companion), _) = &leading;
    let indexed = match index_can_move.then_some(&index) {
        Some(partition) => Some((partition, change(origin, companion, partition, claim).await)),
        None => OptionFuture::from(claim.as_ref().map(|held| held.main.release())).await.filter(Result::is_err).map(|result| (&index, result.map_err(DeploymentError::from))),
    };
    let (completed, failed): (BTreeSet<_>, Vec<_>) = changed.into_iter().chain(indexed).partition_map(|(environment, result)| match result {
        Ok(()) => Either::Left(environment.clone()),
        Err(error) => Either::Right((environment.clone(), error)),
    });
    let remaining = listed.map(|(_, environment)| environment).chain([&index]).chain(inaccessible).filter(|environment| !completed.contains(*environment)).cloned().collect();
    let unread = unread.into_iter().map(|(partitions, error)| error.during(format!("open state of {}", partitions.iter().format(", "))));
    let failed = failed.into_iter().map(|(partition, error)| error.during(format!("rewrite state of {partition}")));
    let failure = DeploymentError::all(unread.chain(failed).chain(ended)).err();
    Ok((Rewritten { backend: document.backend.clone(), rewrite, completed, remaining }, failure))
}

async fn release_queue<T>(queue: Option<Claim<Uuid, Timestamp>>, result: Result<T, StateFailure>) -> Result<T, DeploymentError> {
    let released = OptionFuture::from(queue.as_ref().map(Claim::release)).await.transpose();
    DeploymentError::cleaned(result.map_err(DeploymentError::from), released.map(drop).map_err(DeploymentError::from))
}

// --- [ACCESS]

async fn stored(
    document: &Document,
    host: &Host,
    environment: &Name,
    open: impl AsyncFnOnce(&Document, &Host, Option<&Environment>) -> Result<ClaimStore, DeploymentError>,
) -> Result<ClaimStore, DeploymentError> {
    match environment.as_ref() {
        LOCAL => Ok(ClaimStore::local(document, host)),
        _ => open(document, host, document.environment(environment)).await,
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use repair::{Adoption, Decision, RepairReport, adopt, decide, repair};
