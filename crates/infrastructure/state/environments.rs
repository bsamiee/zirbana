use core::time::Duration;
use std::sync::Arc;

use object_store::path::Path;
use uuid::Uuid;

use crate::claim::{Claim, Holder, Scope};
use crate::encryption::{Readers, StateKey, Vault};
use crate::environment::{Claimed, Environment, Head, Log, Standing};
use crate::errors::StateFailure;
use crate::records::{Address, Model, Snapshot};
use crate::store::Store;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Environments {
    pub store: Arc<dyn Store>,
    pub prefix: Path,
    pub key: Option<Arc<StateKey>> = None,
    pub lease: Duration = Duration::from_secs(60),
}

#[derive(Debug, Clone)]
pub struct Inspection<M: Model> {
    pub state: Snapshot<M>,
    pub claims: Vec<(Holder, Option<Scope<M::Address>>)>,
    pub readers: Option<Readers>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Environments {
    fn environment(&self, name: &str) -> Environment { Environment { store: Arc::clone(&self.store), root: self.prefix.clone().join(name), name: name.to_owned() } }

    // --- [READS]

    pub async fn read<M: Model>(&self, environment: &str) -> Result<Snapshot<M>, StateFailure> { Ok(self.inspect(environment).await?.map_or_default(|held| held.state)) }

    pub async fn inspect<M: Model>(&self, environment: &str) -> Result<Option<Inspection<M>>, StateFailure> {
        let environment = self.environment(environment);
        let Some((head, state, _)) = environment.load::<M>(self.key.as_deref()).await? else { return Ok(None) };
        environment.active(&head)?;
        let claims = head.logs.into_iter().filter_map(|log| log.claim).map(|claimed| (claimed.holder, claimed.scope)).collect();
        Ok(Some(Inspection { state: state.at(head.generation + 1), claims, readers: head.vault.map(|vault| vault.readers) }))
    }

    // --- [CLAIMS]

    pub async fn claim<M: Model>(&self, environment: &str, scope: Scope<M::Address>, holder: &Holder) -> Result<Claim<M>, StateFailure> { self.acquire(environment, Some(scope), holder).await }

    pub async fn take_over<A: Address>(&self, environment: &str, addresses: impl IntoIterator<Item = A>) -> Result<Vec<Holder>, StateFailure> {
        let (environment, scope) = (self.environment(environment), Scope::write(addresses));
        let mut current = environment.open::<A>().await?;
        while let Some(mut next) = current.value.clone() {
            let mut ended = Vec::new();
            for log in next.logs.iter_mut().filter(|log| log.claim.as_ref().is_some_and(|claimed| claimed.contested(Some(&scope)).is_some())) {
                ended.extend(environment.close(log).await?);
            }
            if ended.is_empty() || current.replace(next).await? {
                environment.discard(ended.iter().map(|claimed| environment.mark(claimed.id)).collect()).await;
                return Ok(ended.into_iter().map(|claimed| claimed.holder).collect());
            }
        }
        Ok(Vec::new())
    }

    async fn acquire<M: Model>(&self, name: &str, scope: Option<Scope<M::Address>>, holder: &Holder) -> Result<Claim<M>, StateFailure> {
        let (environment, id) = (self.environment(name), Uuid::new_v4());
        environment.initialize::<M::Address>(self.key.as_deref().map(StateKey::readers)).await?;
        let presence = environment.attend(id, self.lease).await?;
        let opened = async {
            let generation = self.admit(&environment, id, scope.as_ref(), holder).await?;
            let (_, state, seal) = environment.load::<M>(self.key.as_deref()).await?.ok_or_else(|| environment.ended())?;
            Ok((generation, (state.within(scope.as_ref()).at(generation), seal)))
        };
        match opened.await {
            Ok((generation, opened)) => Ok(Claim::new(environment, (id, generation), scope, opened, presence)),
            Err(source) => {
                environment.discard(vec![environment.mark(id)]).await;
                Err(source)
            }
        }
    }

    async fn admit<A: Address>(&self, environment: &Environment, id: Uuid, scope: Option<&Scope<A>>, holder: &Holder) -> Result<u64, StateFailure> {
        let mut current = environment.open::<A>().await?;
        loop {
            let head = current.value.as_ref().ok_or_else(|| environment.ended())?;
            environment.active(head)?;
            if let Some(landed) = head.log(id) {
                return Ok(landed.generation);
            }
            let (mut next, mut ended) = (head.clone(), Vec::new());
            for log in &mut next.logs {
                if let Some((claimed, address)) = log.claim.as_ref().and_then(|claimed| Some((claimed, claimed.contested(scope)?))) {
                    let refused = || StateFailure::Held { environment: environment.name.clone(), address, holder: Box::new(claimed.holder.clone()) };
                    environment.abandoned(claimed, id).await?.ok_or_else(refused)?;
                    ended.push(environment.mark(claimed.id));
                    environment.close(log).await?;
                }
            }
            let generation = head.generation + 1;
            next.generation = generation;
            next.logs.push(Log { generation, folded: 0, claim: Some(Claimed { id, holder: holder.clone(), lease: self.lease, scope: scope.cloned() }) });
            if current.replace(next).await? {
                environment.discard(ended).await;
                return Ok(generation);
            }
        }
    }

    // --- [READERS]

    pub async fn share<M: Model>(&self, environment: &str, readers: Readers, holder: &Holder) -> Result<(), StateFailure> {
        let claim = self.acquire::<M>(environment, None, holder).await?;
        let shared = claim.fold(false, Some(readers)).await;
        claim.release_after(shared, |shared, _| shared).await
    }

    // --- [TRANSFERS]

    pub async fn transfer<M: Model>(&self, environment: &str, to: &Self, holder: &Holder) -> Result<(), StateFailure> {
        let (origin, target) = (self.environment(environment), to.environment(environment));
        let departed = match self.acquire::<M>(environment, None, holder).await {
            Ok(claim) => match depart(&claim, &target, to.key.as_deref().map(StateKey::readers)).await {
                Err(refused) => return claim.release_after(Err(refused), |refused, _| refused).await,
                departed => departed,
            },
            moved => moved.map(drop),
        };
        let transfer = origin.open::<M::Address>().await?.value.filter(|head| matches!(head.standing, Standing::Moved { .. })).and_then(|head| head.transfer);
        let mut arrived = target.open::<M::Address>().await?;
        if arrived.value.as_ref().is_none_or(|head| transfer.is_none() || head.transfer != transfer) {
            return departed.and(Err(StateFailure::conflict(&target, "holds a different transfer")));
        }
        while let Some(head) = arrived.value.clone().filter(|head| head.standing != Standing::Active) {
            arrived.replace(Head { standing: Standing::Active, ..head }).await?;
        }
        let mut copied = origin.store.list(&origin.root).await?;
        copied.retain(|key| *key != origin.head());
        origin.discard(copied).await;
        Ok(())
    }
}

async fn depart<M: Model>(claim: &Claim<M>, target: &Environment, fallback: Option<&Readers>) -> Result<(), StateFailure> {
    let (origin, transfer, checkpoint) = (&claim.environment, Some(claim.id), Uuid::new_v4());
    let mut leaving = origin.open::<M::Address>().await?;
    let readers = leaving.value.as_ref().and_then(|head| head.vault.as_ref()).map(|vault| &vault.readers);
    let (vault, seal) = readers.or(fallback).cloned().map(Vault::create).transpose()?.unzip();
    target.initialize::<M::Address>(None).await?;
    target.save(checkpoint, &claim.state(), &seal.unwrap_or_default()).await?;
    claim.require_current().await?;
    let standing = Standing::Arriving { from: origin.to_string() };
    let mut arriving = target.open::<M::Address>().await?;
    while let Some(head) = arriving.value.clone().filter(|head| head.transfer != transfer) {
        let free = head.standing == standing || head.standing == Standing::Active && head.checkpoint.is_none() && head.logs.is_empty();
        free.ok_or_else(|| StateFailure::conflict(target, "already holds state"))?;
        let next = Head { generation: head.generation.max(claim.generation), standing: standing.clone(), transfer, logs: Vec::new(), checkpoint: Some(checkpoint), vault: vault.clone() };
        if arriving.replace(next).await? {
            target.discard(head.checkpoint.map(|replaced| target.checkpoint(replaced)).into_iter().collect()).await;
        }
    }
    while let Some(head) = leaving.value.clone().filter(|head| head.transfer != transfer) {
        head.log(claim.id).ok_or_else(|| origin.ended())?;
        leaving.replace(Head { standing: Standing::Moved { to: target.to_string() }, transfer, logs: Vec::new(), checkpoint: None, ..head }).await?;
    }
    Ok(())
}
