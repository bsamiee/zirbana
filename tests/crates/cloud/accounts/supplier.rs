use core::{assert_matches, fmt::Debug, time::Duration};
use std::sync::Arc;

use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_accounts::{Guarantees, Lookup, Observation, Operation, Owner, Ownership, Progress, ProviderError, Resource, Submission, Supplier, http};
use zirbana_faults::{Failpoint, Fault};

use crate::proxy::{Injection, Internet, Loss, Outcome, swept};

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_hours(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    Adopt,
    Release,
    Remove,
}

struct Contract<'scope, T: Resource, Stage, Request> {
    internet: &'scope Internet,
    supplier: &'scope dyn Supplier<T>,
    stage: Stage,
    request: Request,
}

impl<T, Held, Stage, Request> Contract<'_, T, Stage, Request>
where
    T: Resource + PartialEq,
    Stage: AsyncFn() -> Outcome<Held>,
    Request: for<'held> Fn(&'held Held) -> T::Request<'held>,
{
    async fn prepare(&self) -> Outcome<(Held, Vec<Observation<T>>)> {
        self.internet.reset().await?;
        let initial = ((self.stage)().await?, census(self.supplier).await?);
        self.internet.written();
        Ok(initial)
    }

    async fn create_and_recover(&self, line: &Injection<'_>) -> Outcome {
        let (supplier, Guarantees { ownership, idempotency }, owner) = (self.supplier, self.supplier.guarantees(), Uuid::new_v4());
        let (held, before) = self.prepare().await?;
        let answer = line.during(supplier.create((self.request)(&held), owner)).await;
        let leaves_something = self.internet.leaves_something();
        let (made, left) = (supplier.find_order(&(self.request)(&held), owner).await?, census(supplier).await?);
        let count = left.len() - before.len();
        assert!(count <= 1, "a {} was created {count} times, {line}", T::KIND);
        assert!(count == 0 || made.is_some() || ownership == Ownership::Unrecorded, "nobody can recover a {}, {line}", T::KIND);
        Self::require_consistent(line, &answer, count == 1, leaves_something);
        if let Ok(Submission { operation, .. }) = &answer {
            let recorded = http::parse::<Operation>(&serde_json::to_vec(operation)?)?;
            assert_eq!(supplier.status(&recorded).await?, Progress::Finished, "{operation} after serialization");
        }
        if idempotency.repeats(Duration::ZERO) || answer.is_err_and(|error| error.is_rejected()) {
            let repeated = supplier.create((self.request)(&held), owner).await;
            let after = census(supplier).await?;
            assert!(after.len() == before.len() + 1 && (count == 0 || after == left), "a second order of a {} returned {repeated:?} and changed {left:?} to {after:?}, {line}", T::KIND);
        }
        Ok(())
    }

    async fn read(&self, line: &Injection<'_>) -> Outcome {
        let (supplier, owner) = (self.supplier, Uuid::new_v4());
        let (held, _) = self.prepare().await?;
        let (sent, request) = (supplier.create((self.request)(&held), owner).await?, (self.request)(&held));
        let id = created(supplier, &sent, owner).await?.identity.id;
        let (is_found, listed) = (supplier.find_order(&request, owner).await?.is_some(), census(supplier).await?.len());
        let reads = async { (supplier.read(Lookup::Id(&id)).await, supplier.find_order(&request, owner).await, census(supplier).await, supplier.status(&sent.operation).await) };
        let (read, made, discovered, progress) = line.during(reads).await;
        let is_absent = matches!(read, Ok(None)) || (is_found && matches!(made, Ok(None))) || discovered.as_ref().is_ok_and(|left| left.len() != listed);
        assert!(!is_absent, "a {} is absent from {read:?}, {made:?} or {discovered:?}, {line}", T::KIND);
        assert_matches!(progress, Err(_) | Ok(Progress::Finished), "a finished operation of a {} changed, {line}", T::KIND);
        Ok(())
    }

    async fn settle(&self, act: Act, line: &Injection<'_>) -> Outcome {
        let (supplier, owner) = (self.supplier, Uuid::new_v4());
        let (held, before) = self.prepare().await?;
        let unmarked = before.into_iter().find(|found| act == Act::Adopt && found.owner.is_none());
        let found = match unmarked {
            Some(found) => found,
            None => bought(supplier, (self.request)(&held), owner).await?,
        };
        let object = supplier.record(&found, Some(owner)).await?;
        if act == Act::Adopt {
            supplier.release(&object, WITHIN).await?;
        }
        let rows = async || Outcome::Ok(census(supplier).await?.into_iter().map(|found| (found.identity, found.owner, found.observed)).collect::<Vec<_>>());
        let goal = rows().await?.into_iter().filter_map(|(identity, mark, observed)| match act {
            _ if identity != object.identity => Some((identity, mark, observed)),
            Act::Adopt => Some((identity, Some(Owner::Request(owner)), observed)),
            Act::Release => Some((identity, None, observed)),
            Act::Remove => None,
        });
        let goal = goal.collect::<Vec<_>>();
        let send = async || match act {
            Act::Adopt => supplier.adopt(&found, owner, None, WITHIN).await.map(drop),
            Act::Release => supplier.release(&object, WITHIN).await,
            Act::Remove => supplier.remove(&object, owner, WITHIN).await.map(drop),
        };
        self.internet.written();
        let answer = line.during(send()).await;
        let (was_sent, left) = (self.internet.written() > 0, rows().await?);
        let is_half_marked = act != Act::Remove && was_sent && left != goal && answer.is_err();
        if !is_half_marked {
            Self::require_consistent(line, &answer, left == goal, was_sent);
        }
        send().await?;
        self.internet.written();
        send().await?;
        assert_eq!((rows().await?, self.internet.written()), (goal, 0), "{act:?} of a {} was repeated, {line}", T::KIND);
        if act != Act::Remove {
            let next = Uuid::new_v4();
            supplier.release(&object, WITHIN).await?;
            let (taken, adopted) = supplier.adopt(&found, next, None, WITHIN).await?;
            assert_eq!((taken.owner, adopted.owning_request()), (Some(next), Some(next)), "a {} goes to its next owner, {line}", T::KIND);
        }
        Ok(())
    }

    #[track_caller]
    fn require_consistent(line: &Injection<'_>, answer: &Result<impl Debug, ProviderError>, took_effect: bool, was_sent: bool) {
        let is_consistent = match answer {
            Ok(_) => took_effect,
            Err(error) if took_effect || was_sent => !error.is_rejected(),
            Err(error) => error.is_rejected() || !matches!(line.loss, Loss::Throttled | Loss::Denied),
        };
        assert!(is_consistent, "a request for a {} was answered with {answer:?}, sent: {was_sent}, took effect: {took_effect}, {line}", T::KIND);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn census<T: Resource>(supplier: &dyn Supplier<T>) -> Result<Vec<Observation<T>>, ProviderError> { supplier.discover().try_collect().await }

pub async fn bought<T: Resource>(supplier: &dyn Supplier<T>, request: T::Request<'_>, owner: Uuid) -> Outcome<Observation<T>> {
    let sent = supplier.create(request, owner).await?;
    created(supplier, &sent, owner).await
}

pub async fn keeps_the_contract<T, Held>(
    internet: &Internet,
    supplier: &dyn Supplier<T>,
    stage: impl AsyncFn() -> Outcome<Held>,
    request: impl for<'held> Fn(&'held Held) -> T::Request<'held>,
) -> Outcome
where
    T: Resource + PartialEq,
{
    orders_once(internet, supplier, &stage, &request).await?;
    let contract = Contract { internet, supplier, stage, request };
    internet.sweep(async |line| contract.settle(Act::Remove, line).await).await
}

pub async fn orders_once<T, Held>(internet: &Internet, supplier: &dyn Supplier<T>, stage: impl AsyncFn() -> Outcome<Held>, request: impl for<'held> Fn(&'held Held) -> T::Request<'held>) -> Outcome
where T: Resource + PartialEq {
    let contract = Contract { internet, supplier, stage, request };
    internet.sweep(async |line| contract.create_and_recover(line).await).await?;
    internet.sweep(async |line| contract.read(line).await).await?;
    for act in [Act::Adopt, Act::Release].into_iter().filter(|_| supplier.guarantees().ownership == Ownership::Writable) {
        internet.sweep(async |line| contract.settle(act, line).await).await?;
    }
    Ok(())
}

pub async fn converges<Held, State>(internet: &Internet, stage: impl AsyncFn() -> Outcome<Held>, run: impl AsyncFn(&Held) -> Outcome, observe: impl AsyncFn(&Held) -> Outcome<State>) -> Outcome
where State: PartialEq + Debug {
    let prepare = async || {
        internet.reset().await?;
        stage().await
    };
    let baseline = prepare().await?;
    run(&baseline).await?;
    let expected = observe(&baseline).await?;
    for fault in [Fault::LostReply, Fault::LostRequest] {
        let retry = async |point: &Arc<Failpoint>| {
            let held = prepare().await?;
            let first = internet.losing_writes(point, Loss::Closed, run(&held)).await.map_err(|error| error.to_string());
            run(&held).await.map_err(|error| format!("{point} retry after {first:?} failed with {error}"))?;
            assert_eq!(observe(&held).await?, expected, "{point} retry after {first:?} changed the final state");
            internet.written();
            run(&held).await?;
            assert_eq!(internet.written(), 0, "{point} repeated run wrote to the provider");
            Ok(())
        };
        swept(fault, retry).await?;
    }
    Ok(())
}

async fn created<T: Resource>(supplier: &dyn Supplier<T>, sent: &Submission, owner: Uuid) -> Outcome<Observation<T>> {
    let lookup = sent.id.as_deref().map_or(Lookup::Owner(owner), Lookup::Id);
    supplier.read(lookup).await?.ok_or_else(|| "created resource is missing".into())
}
