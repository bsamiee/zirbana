use core::{fmt, slice};
use std::collections::BTreeSet;

use futures::future::{FutureExt, OptionFuture};
use futures::stream::{self, StreamExt};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::View;
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::secrets::Source;
use zirbana_state::{Claim, Holder, Readers, Scope, StateFailure};

use super::recipients;
use crate::accounts::Secrets;
use crate::definition::disclosure::Withheld;
use crate::errors::failure::report;
use crate::observation::monitoring;
use crate::operator::Context;
use crate::releases::delivery::preview::{self, Active};
use crate::state::ClaimStore;
use crate::state::controllers::leadership;
use crate::{DeploymentError, Ended, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[report(Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[serde(tag = "kind", content = "name")]
pub enum Partition {
    #[display("{_0}")]
    Environment(Name),
    #[display("preview {_0}")]
    Preview(Name),
    #[display("preview index")]
    PreviewIndex,
}

impl Partition {
    pub(crate) fn stored_in(&self, store: &ClaimStore) -> zirbana_state::Partition {
        match self {
            Self::Environment(name) => store.environment(name),
            Self::Preview(name) => store.previews().environment(name),
            Self::PreviewIndex => store.preview_index(),
        }
    }

    pub(crate) fn declared<'document>(&self, document: &'document Document) -> Option<&'document Environment> {
        if let Self::Environment(name) = self { document.environments.find(name) } else { None }
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Rewrite {
    Shared {
        #[schemars(with = "String")]
        readers: Readers,
    },
    Moved {
        from: Withheld<Option<Box<Store>>>,
        to: Withheld<Option<Box<Store>>>,
    },
}

#[report]
pub struct Rewritten {
    pub backend: Name,
    #[serde(flatten)]
    pub rewrite: Rewrite,
    pub completed: BTreeSet<Partition>,
    pub remaining: BTreeSet<Partition>,
}

impl fmt::Display for Rewritten {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { backend, rewrite, completed, remaining } = self;
        match rewrite {
            Rewrite::Moved { from, to } => writeln!(out, "Moving the state of {backend} from {} to {}", location((**from).as_deref()), location((**to).as_deref()))?,
            Rewrite::Shared { readers } => write!(out, "Sealing the state of {backend}\n{}", recipients(readers))?,
        }
        completed.iter().try_for_each(|partition| writeln!(out, "  {partition} done"))?;
        remaining.iter().try_for_each(|partition| writeln!(out, "  {partition} is not finished"))?;
        match rewrite {
            Rewrite::Moved { .. } | Rewrite::Shared { .. } if !remaining.is_empty() => writeln!(out, "Keep the definition and run the same command again to finish"),
            Rewrite::Moved { to, .. } => match &**to {
                Some(store) => writeln!(out, "Set `state` in the definition to {}", serde_json::to_string(store).map_err(|_| fmt::Error)?),
                None => writeln!(out, "Remove `state` from the definition"),
            },
            Rewrite::Shared { .. } if completed.is_empty() => writeln!(out, "No environment has state yet. Share again after the first `apply`"),
            Rewrite::Shared { .. } => Ok(()),
        }
    }
}

struct Rewriting<'run> {
    context: &'run Context<'run>,
    holder: Holder,
    target: &'run Document,
    rewrite: Rewrite,
}

impl Rewriting<'_> {
    async fn finish(self) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
        let (run, document) = (self.context.run, self.context.document);
        let source = |environment| View::new(document, environment).secret_sources().state;
        let entering = async || {
            let stores = self.open(source(preview::index_environment(document))).await?;
            let [origin, _] = &stores;
            let names = origin.environments().await?;
            let claim = match origin.preview_index().claim::<Name, Active>(Scope::everything(), &self.holder).await {
                Err(StateFailure::Moved { .. }) => None,
                claimed => Some(claimed?),
            };
            Ok::<_, DeploymentError>((stores, names, claim))
        };
        let (index, mut names, claim) = run.bounded(entering).await?;
        names.extend(document.environments.iter().map(|environment| environment.id.name().clone()));
        let environments = names.into_iter().map(|name| (source(document.environments.find(&name).unwrap_or(&document.local.environment)), [Partition::Environment(name)]));
        let previews = claim.as_ref().map_or_default(|claim| preview::environments(claim.found()));
        let sources = grouped::<_, _, BTreeSet<_>>(environments.chain(previews.iter().map(|(name, environment)| (source(environment), [Partition::Preview(name.clone())]))));
        let known = sources.values().flatten().cloned().chain([Partition::PreviewIndex]).collect::<BTreeSet<_>>();
        let partitions = sources.into_iter().flat_map(|(source, partitions)| {
            let opening = self.open(source).shared();
            partitions.into_iter().map(move |partition| (opening.clone(), partition))
        });
        let applying = stream::iter(partitions).take_until(run.interrupted()).map(async |(opening, partition)| {
            let stores = opening.await.map_err(during(format_args!("open state of {partition}")))?;
            self.apply(&stores, &partition).await.map(|()| partition)
        });
        let applied = applying.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await;
        let (mut completed, failed): (BTreeSet<_>, Vec<_>) = applied.into_iter().partition_result();
        let ended = run.interrupted().now_or_never().map(|cancel| run.ended(cancel));
        let has_open_previews = known.difference(&completed).any(|partition| matches!(partition, Partition::Preview(_)));
        let finishing = (ended.is_none() && !has_open_previews).then(|| self.apply(&index, &Partition::PreviewIndex));
        let (unfinished, unreleased) = match OptionFuture::from(finishing).await {
            Some(Ok(())) => {
                completed.insert(Partition::PreviewIndex);
                (None, None)
            }
            unfinished => {
                let released = OptionFuture::from(claim.as_ref().map(Claim::release)).await.and_then(Result::err);
                (unfinished.and_then(Result::err), released.filter(|failure| !matches!(failure, StateFailure::Ended { .. })).map(DeploymentError::from))
            }
        };
        let remaining = &known - &completed;
        let failures = failed.into_iter().filter(|failure| !failure.causes().all(|cause| cause.find::<Ended>().is_some())).chain(unfinished).chain(unreleased).chain(ended);
        Ok((Rewritten { backend: document.backend.clone(), rewrite: self.rewrite, completed, remaining }, DeploymentError::all(failures).err()))
    }

    async fn open(&self, source: &Source) -> Result<[ClaimStore; 2], DeploymentError> {
        let (run, host) = (self.context.run, self.context.host);
        let opening = async || {
            let secrets = Secrets::read(source, &run.reads, host).await?;
            Ok::<_, DeploymentError>([ClaimStore::declared_with(self.context.document, host, &secrets).await?, ClaimStore::declared_with(self.target, host, &secrets).await?])
        };
        run.bounded(opening).await
    }

    async fn apply(&self, stores: &[ClaimStore; 2], partition: &Partition) -> Result<(), DeploymentError> {
        let Self { context, holder, target, rewrite } = self;
        let [from, to] = stores.each_ref().map(|store| partition.stored_in(store));
        let displaced = if *partition == Partition::PreviewIndex { from.clone() } else { leadership(&from) };
        let applying = async {
            match rewrite {
                Rewrite::Moved { .. } => {
                    from.transfer(&to, holder, slice::from_ref(&displaced)).await?;
                    monitoring::moved(&Context::new(context.run, context.host, target), &to, matches!(partition, Partition::Preview(_))).await
                }
                Rewrite::Shared { readers } => {
                    from.share(readers, holder, slice::from_ref(&displaced)).await?;
                    let sharing = partition.declared(context.document).map(async |named| context.operator(named.id.name())?.share_exchange().await);
                    OptionFuture::from(sharing).await.unwrap_or(Ok(()))
                }
            }
        };
        applying.await.map_err(during(format_args!("rewrite state of {partition}")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub async fn move_state(&self, to: Option<Store>) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
        let present = || {
            let reason = "the definition already keeps its state there. Move with the definition that names the previous store".to_owned();
            DeploymentError::refused(location(to.as_ref()), reason)
        };
        (self.document.state != to).ok_or_else(present)?;
        let target = Document { state: to, ..self.document.clone() }.compile()?;
        let rewrite = Rewrite::Moved { from: self.document.state.clone().map(Box::new).into(), to: target.state.clone().map(Box::new).into() };
        Box::pin(Rewriting { context: self, holder: self.run.claimant("state move"), target: &target, rewrite }.finish()).await
    }

    pub async fn share_state(&self, readers: Readers) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
        let local = || DeploymentError::refused(location(None), "its files are open to this user alone. Move the state to a shared store first");
        self.document.state.as_ref().ok_or_else(local)?;
        Box::pin(Rewriting { context: self, holder: self.run.claimant("state share"), target: self.document, rewrite: Rewrite::Shared { readers } }.finish()).await
    }
}

fn location(store: Option<&Store>) -> String { store.map_or_else(|| "the files of this computer".to_owned(), ToString::to_string) }
