use core::{any::type_name, assert_matches, fmt::Debug, time::Duration};
use std::sync::Arc;

use futures::{TryStreamExt, future::OptionFuture};
use uuid::Uuid;
use zirbana_accounts::{Identity, Lookup, ObjectReference, Observation, Operation, Progress, ProviderError, Refusal, Replay, Resource, Submission, Supplier, http};
use zirbana_faults::{Fault, Line, sweep};

use crate::proxy::{Internet, Loss, Outcome};

// --- [TYPES] ---------------------------------------------------------------------------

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

    async fn locate(&self, request: &T::Request<'_>, owner: Uuid) -> Outcome<Option<Observation<T>>> {
        match self.supplier.recover(request, owner).await {
            Ok(found) => {
                assert!(found.as_ref().is_none_or(|item| item.is_owned_by(owner)), "a name alone cannot prove ownership");
                Ok(found)
            }
            Err(ProviderError::Refused { resource, refusal: Refusal::Invalid(_), .. }) if !self.supplier.marks() => {
                let candidate = self.supplier.read(Lookup::Id(&resource)).await?.ok_or("the named candidate is missing")?;
                assert_eq!(candidate.owner, None, "only an unmarked candidate can be adopted on this account");
                Ok(Some(candidate))
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn create_and_recover(&self, line: &Arc<Line>, loss: Loss) -> Outcome {
        let (supplier, replay, owner) = (self.supplier, self.supplier.replay(), Uuid::new_v4());
        let ((held, before), case) = (self.prepare().await?, format!("{} create, {line} {loss}", type_name::<T>()));
        let answer = self.internet.losing(line, loss, supplier.create((self.request)(&held), owner)).await;
        let (made, left) = (self.locate(&(self.request)(&held), owner).await?, census(supplier).await?);
        let count = left.len() - before.len();
        assert!(count <= 1 && Self::is_consistent(&answer, count == 1, self.internet.written() > 0, loss), "{case} answered {answer:?} and left {count}");
        assert!(count == 0 || made.is_some() || replay == Replay::Never, "{case} created an unrecoverable resource");
        self.follow_operation(&answer).await?;
        let other = supplier.recover(&(self.request)(&held), Uuid::new_v4()).await;
        assert_matches!(other, Ok(None) | Err(_), "{case} recovered a resource for another owner");
        if replay.repeats(Duration::ZERO) || answer.is_err_and(|error| error.is_rejected()) {
            let repeated = supplier.create((self.request)(&held), owner).await;
            let after = census(supplier).await?;
            assert!(after.len() == before.len() + 1 && (count == 0 || after == left), "{case} retry returned {repeated:?} and changed {left:?} to {after:?}");
        }
        Ok(())
    }

    async fn read_with_faults(&self, line: &Arc<Line>, loss: Loss) -> Outcome {
        let (supplier, owner) = (self.supplier, Uuid::new_v4());
        let ((held, _), case) = (self.prepare().await?, format!("{} read, {line} {loss}", type_name::<T>()));
        let (sent, request) = (supplier.create((self.request)(&held), owner).await?, (self.request)(&held));
        let id = read_created(supplier, &sent, owner).await?.identity.id;
        let (is_found, listed) = (self.locate(&request, owner).await?.is_some(), census(supplier).await?.len());
        let followed = OptionFuture::from(sent.operation.as_ref().map(|operation| supplier.status(operation)));
        let reads = async { (supplier.read(Lookup::Id(&id)).await, supplier.recover(&request, owner).await, census(supplier).await, followed.await) };
        let (read, made, discovered, progress) = self.internet.losing(line, loss, reads).await;
        let is_absent = matches!(read, Ok(None)) || (is_found && matches!(made, Ok(None))) || discovered.as_ref().is_ok_and(|left| left.len() != listed);
        assert!(!is_absent, "{case} is absent from {read:?}, {made:?} or {discovered:?}");
        assert_matches!(progress, None | Some(Err(_) | Ok(Progress::Finished)), "{case} changed a finished operation");
        Ok(())
    }

    async fn remove(&self, line: &Arc<Line>, loss: Loss) -> Outcome {
        let (supplier, request, owner) = (self.supplier, Uuid::new_v4(), Uuid::new_v4());
        let ((held, before), case) = (self.prepare().await?, format!("{} remove, {line} {loss}", type_name::<T>()));
        let found = bought(supplier, (self.request)(&held), owner).await?;
        let recorded = ObjectReference { identity: found.identity.clone(), owner: Some(owner), account: None, scope: None };
        let replaced = ObjectReference { identity: Identity { immutable: "earlier".to_owned(), ..found.identity }, owner: Some(owner), account: None, scope: None };
        let foreign = found.owner.map(|_| (Refusal::Foreign, ObjectReference { owner: Some(Uuid::new_v4()), ..recorded.clone() }));
        self.internet.written();
        for (refusal, other) in foreign.into_iter().chain([(Refusal::Replaced, replaced)]) {
            let refused = [supplier.adopt(&other, None).await, supplier.remove(&other, request).await].map(|answer| answer.err().and_then(|error| error.refusal()));
            assert_eq!((refused, self.internet.written()), ([Some(refusal); 2], 0), "{case} for {other:?}");
        }
        let answer = self.internet.losing(line, loss, supplier.remove(&recorded, request)).await;
        let left = census(supplier).await?;
        assert!(Self::is_consistent(&answer, left.len() == before.len(), self.internet.written() > 0, loss), "{case} answered {answer:?} with {} left of {}", left.len(), before.len() + 1);
        self.follow_operation(&answer).await?;
        supplier.remove(&recorded, request).await?;
        self.internet.written();
        supplier.remove(&recorded, request).await?;
        assert_eq!((census(supplier).await?, self.internet.written()), (before, 0), "{case} repeated removal changed other resources");
        if let Some(account) = supplier.account().await? {
            let elsewhere = ObjectReference { account: Some(format!("not-{account}")), ..recorded.clone() };
            let answers = [supplier.recorded(&elsewhere).await.map(drop), supplier.remove(&elsewhere, request).await.map(drop)];
            assert_matches!(answers, [Err(_), Err(_)], "{case} accepted a different account from {account}");
            assert_eq!(supplier.recorded(&ObjectReference { account: Some(account), ..recorded }).await?, None, "{case} in the original account");
        }
        Ok(())
    }

    async fn adopt(&self, line: &Arc<Line>, loss: Loss) -> Outcome {
        let (supplier, owner, case) = (self.supplier, Uuid::new_v4(), format!("{} adopt, {line} {loss}", type_name::<T>()));
        let unmarked = self.prepare().await?.1.into_iter().find(|found| found.owner.is_none()).ok_or("unmarked resource is missing")?;
        let held = ObjectReference { identity: unmarked.identity, owner: Some(owner), account: None, scope: None };
        let refused = supplier.remove(&held, owner).await.err().and_then(|error| error.refusal());
        assert_eq!((refused, self.internet.written()), (Some(Refusal::Foreign), 0), "{case} before its owner is recorded");
        let answer = self.internet.losing(line, loss, supplier.adopt(&held, None)).await;
        let is_marked = supplier.read(Lookup::Id(&held.identity.id)).await?.is_some_and(|found| found.is_owned_by(owner));
        assert!(Self::is_consistent(&answer, is_marked, false, loss), "{case} answered {answer:?}");
        self.follow_operation(&answer).await?;
        supplier.adopt(&held, None).await?;
        self.internet.written();
        supplier.adopt(&held, None).await?;
        let taken = supplier.require(&held).await?;
        assert_eq!((taken.owning_request(), taken.observed, self.internet.written()), (Some(owner), unmarked.observed, 0), "{case} repeated adoption");
        let next = ObjectReference { owner: Some(Uuid::new_v4()), ..held };
        let foreign = supplier.adopt(&next, None).await.err().and_then(|error| error.refusal());
        assert_eq!((foreign, self.internet.written()), (Some(Refusal::Foreign), 0), "{case} by another owner");
        Ok(())
    }

    async fn release(&self, line: &Arc<Line>, loss: Loss) -> Outcome {
        let (supplier, owner, case) = (self.supplier, Uuid::new_v4(), format!("{} release, {line} {loss}", type_name::<T>()));
        let (held, _) = self.prepare().await?;
        let found = bought(supplier, (self.request)(&held), owner).await?;
        let recorded = supplier.record(&found, Some(owner)).await?;
        self.internet.written();
        let answer = self.internet.losing(line, loss, supplier.release(&recorded)).await;
        let has_written = self.internet.written() > 0;
        let unowned = ObjectReference { owner: None, ..recorded.clone() };
        let left = supplier.require(&unowned).await?;
        let consistent = match &left.owner {
            Some(_) if has_written => answer.is_err(),
            mark => Self::is_consistent(&answer, mark.is_none(), false, loss),
        };
        assert!(consistent, "{case} answered {answer:?} and left {left:?}");
        self.follow_operation(&answer).await?;
        supplier.release(&recorded).await?;
        self.internet.written();
        supplier.release(&recorded).await?;
        let free = supplier.require(&unowned).await?;
        assert_eq!((free.owner, free.observed, self.internet.written()), (None, found.observed, 0), "{case} repeated release");
        let next = ObjectReference { owner: Some(Uuid::new_v4()), ..recorded };
        self.follow_operation(&supplier.adopt(&next, None).await).await?;
        assert_eq!(supplier.require(&next).await?.owning_request(), next.owner, "{case} adoption by a new owner");
        let last = ObjectReference { owner: Some(Uuid::new_v4()), ..next };
        self.internet.written();
        let unproven = supplier.adopt(&last, last.owner).await.err().and_then(|error| error.refusal());
        assert_eq!((unproven, self.internet.written()), (Some(Refusal::Foreign), 0), "{case} adoption with a mismatched owner");
        self.follow_operation(&supplier.adopt(&last, next.owner).await).await?;
        assert_eq!(supplier.require(&last).await?.owning_request(), last.owner, "{case} recovery with the previous owner");
        Ok(())
    }

    fn is_consistent(answer: &Result<Submission, ProviderError>, took_effect: bool, was_sent: bool, loss: Loss) -> bool {
        match answer {
            Ok(_) => took_effect,
            Err(error) if took_effect || was_sent => !error.is_rejected(),
            Err(error) => error.is_rejected() || !matches!(loss, Loss::Throttled | Loss::Denied),
        }
    }

    async fn follow_operation(&self, answer: &Result<Submission, ProviderError>) -> Outcome {
        if let Ok(Submission { operation: Some(operation), .. }) = answer {
            let recorded = http::parse::<Operation>(&serde_json::to_vec(operation)?)?;
            assert_eq!(self.supplier.status(&recorded).await?, Progress::Finished, "{operation} after serialization");
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn census<T: Resource>(supplier: &dyn Supplier<T>) -> Result<Vec<Observation<T>>, ProviderError> { supplier.discover().try_collect().await }

pub async fn bought<T: Resource>(supplier: &dyn Supplier<T>, request: T::Request<'_>, owner: Uuid) -> Outcome<Observation<T>> {
    read_created(supplier, &supplier.create(request, owner).await?, owner).await
}

async fn read_created<T: Resource>(supplier: &dyn Supplier<T>, sent: &Submission, owner: Uuid) -> Outcome<Observation<T>> {
    let lookup = sent.id.as_deref().map_or(Lookup::Owner(owner), Lookup::Id);
    supplier.read(lookup).await?.ok_or_else(|| "created resource is missing".into())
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
    for &(fault, loss) in internet.losses() {
        swept(fault, async |line| contract.remove(line, loss).await).await?;
    }
    Ok(())
}

pub async fn orders_once<T, Held>(internet: &Internet, supplier: &dyn Supplier<T>, stage: impl AsyncFn() -> Outcome<Held>, request: impl for<'held> Fn(&'held Held) -> T::Request<'held>) -> Outcome
where T: Resource + PartialEq {
    let contract = Contract { internet, supplier, stage, request };
    let is_adoptable = supplier.marks() && contract.prepare().await?.1.iter().any(|found| found.owner.is_none());
    for &(fault, loss) in internet.losses() {
        swept(fault, async |line| contract.create_and_recover(line, loss).await).await?;
        if supplier.marks() {
            swept(fault, async |line| contract.release(line, loss).await).await?;
        }
        if is_adoptable {
            swept(fault, async |line| contract.adopt(line, loss).await).await?;
        }
    }
    for &(fault, loss) in internet.misreads() {
        swept(fault, async |line| contract.read_with_faults(line, loss).await).await?;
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
    for fault in [Fault::Unanswered, Fault::Unsent] {
        let retry = async |line: &Arc<Line>| {
            let held = prepare().await?;
            let first = internet.losing_writes(line, Loss::Closed, run(&held)).await.map_err(|error| error.to_string());
            run(&held).await.map_err(|error| format!("{line} retry after {first:?} failed with {error}"))?;
            assert_eq!(observe(&held).await?, expected, "{line} retry after {first:?} changed the final state");
            internet.written();
            run(&held).await?;
            assert_eq!(internet.written(), 0, "{line} repeated run wrote to the provider");
            Ok(())
        };
        swept(fault, retry).await?;
    }
    Ok(())
}

pub async fn swept(fault: Fault, run: impl AsyncFn(&Arc<Line>) -> Outcome) -> Outcome { sweep(fault, 1, run).await.map(drop).map_err(|broken| broken.to_string().into()) }
