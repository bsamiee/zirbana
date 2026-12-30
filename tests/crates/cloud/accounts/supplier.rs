use core::{any::type_name, assert_matches, fmt::Debug, time::Duration};
use std::sync::Arc;

use futures::{TryStreamExt, future::OptionFuture};
use uuid::Uuid;
use zirbana_accounts::{Guarantees, Lookup, ObjectReference, Observation, Operation, Ownership, Progress, ProviderError, Recovery, Resource, Submission, Supplier, http};
use zirbana_faults::{Failpoint, Fault, sweep};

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
        Ok(match self.supplier.recover(request, owner).await? {
            Recovery::Object(found) | Recovery::Candidate(found) => Some(found),
            Recovery::Absent(_) => None,
        })
    }

    async fn create_and_recover(&self, point: &Arc<Failpoint>, loss: Loss) -> Outcome {
        let (supplier, Guarantees { ownership, idempotency }, owner) = (self.supplier, self.supplier.guarantees(), Uuid::new_v4());
        let ((held, before), case) = (self.prepare().await?, format!("{} create, {point} {loss}", type_name::<T>()));
        let answer = self.internet.losing(point, loss, supplier.create((self.request)(&held), owner)).await;
        let (made, left) = (self.locate(&(self.request)(&held), owner).await?, census(supplier).await?);
        let count = left.len() - before.len();
        assert!(count <= 1 && Self::is_consistent(&answer, count == 1, self.internet.written() > 0, loss), "{case} answered {answer:?} and left {count}");
        assert!(count == 0 || made.is_some() || ownership == Ownership::Unrecorded, "{case} created an unrecoverable resource");
        self.follow_operation(&answer).await?;
        if idempotency.repeats(Duration::ZERO) || answer.is_err_and(|error| error.is_rejected()) {
            let repeated = supplier.create((self.request)(&held), owner).await;
            let after = census(supplier).await?;
            assert!(after.len() == before.len() + 1 && (count == 0 || after == left), "{case} retry returned {repeated:?} and changed {left:?} to {after:?}");
        }
        Ok(())
    }

    async fn read_with_faults(&self, point: &Arc<Failpoint>, loss: Loss) -> Outcome {
        let (supplier, owner) = (self.supplier, Uuid::new_v4());
        let ((held, _), case) = (self.prepare().await?, format!("{} read, {point} {loss}", type_name::<T>()));
        let (sent, request) = (supplier.create((self.request)(&held), owner).await?, (self.request)(&held));
        let id = read_created(supplier, &sent, owner).await?.identity.id;
        let (is_found, listed) = (self.locate(&request, owner).await?.is_some(), census(supplier).await?.len());
        let followed = OptionFuture::from(sent.operation.as_ref().map(|operation| supplier.status(operation)));
        let reads = async { (supplier.read(Lookup::Id(&id)).await, supplier.recover(&request, owner).await, census(supplier).await, followed.await) };
        let (read, made, discovered, progress) = self.internet.losing(point, loss, reads).await;
        let is_absent = matches!(read, Ok(None)) || (is_found && matches!(made, Ok(Recovery::Absent(_)))) || discovered.as_ref().is_ok_and(|left| left.len() != listed);
        assert!(!is_absent, "{case} is absent from {read:?}, {made:?} or {discovered:?}");
        assert_matches!(progress, None | Some(Err(_) | Ok(Progress::Finished)), "{case} changed a finished operation");
        Ok(())
    }

    async fn remove(&self, point: &Arc<Failpoint>, loss: Loss) -> Outcome {
        let (supplier, request, owner) = (self.supplier, Uuid::new_v4(), Uuid::new_v4());
        let ((held, before), case) = (self.prepare().await?, format!("{} remove, {point} {loss}", type_name::<T>()));
        let found = bought(supplier, (self.request)(&held), owner).await?;
        let recorded = ObjectReference::new::<T>(found.identity, Some(owner));
        self.internet.written();
        let answer = self.internet.losing(point, loss, supplier.remove(&recorded, request)).await;
        let left = census(supplier).await?;
        assert!(Self::is_consistent(&answer, left.len() == before.len(), self.internet.written() > 0, loss), "{case} answered {answer:?} with {} left of {}", left.len(), before.len() + 1);
        self.follow_operation(&answer).await?;
        supplier.remove(&recorded, request).await?;
        self.internet.written();
        supplier.remove(&recorded, request).await?;
        assert_eq!((census(supplier).await?, self.internet.written()), (before, 0), "{case} repeated removal changed other resources");
        Ok(())
    }

    async fn adopt(&self, point: &Arc<Failpoint>, loss: Loss) -> Outcome {
        let (supplier, owner, case) = (self.supplier, Uuid::new_v4(), format!("{} adopt, {point} {loss}", type_name::<T>()));
        let unmarked = self.prepare().await?.1.into_iter().find(|found| found.owner.is_none()).ok_or("unmarked resource is missing")?;
        let held = ObjectReference::new::<T>(unmarked.identity, Some(owner));
        let answer = self.internet.losing(point, loss, supplier.adopt(&held, None)).await;
        let is_marked = supplier.read(Lookup::Id(&held.identity.id)).await?.is_some_and(|found| found.is_owned_by(owner));
        assert!(Self::is_consistent(&answer, is_marked, false, loss), "{case} answered {answer:?}");
        self.follow_operation(&answer).await?;
        supplier.adopt(&held, None).await?;
        self.internet.written();
        supplier.adopt(&held, None).await?;
        let taken = supplier.require(&held).await?;
        assert_eq!((taken.owning_request(), taken.observed, self.internet.written()), (Some(owner), unmarked.observed, 0), "{case} repeated adoption");
        Ok(())
    }

    async fn release(&self, point: &Arc<Failpoint>, loss: Loss) -> Outcome {
        let (supplier, owner, case) = (self.supplier, Uuid::new_v4(), format!("{} release, {point} {loss}", type_name::<T>()));
        let (held, _) = self.prepare().await?;
        let found = bought(supplier, (self.request)(&held), owner).await?;
        let recorded = supplier.record(&found, Some(owner)).await?;
        self.internet.written();
        let answer = self.internet.losing(point, loss, supplier.release(&recorded)).await;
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
        swept(fault, async |point| contract.remove(point, loss).await).await?;
    }
    Ok(())
}

pub async fn orders_once<T, Held>(internet: &Internet, supplier: &dyn Supplier<T>, stage: impl AsyncFn() -> Outcome<Held>, request: impl for<'held> Fn(&'held Held) -> T::Request<'held>) -> Outcome
where T: Resource + PartialEq {
    let contract = Contract { internet, supplier, stage, request };
    let is_adoptable = supplier.guarantees().ownership == Ownership::Writable && contract.prepare().await?.1.iter().any(|found| found.owner.is_none());
    for &(fault, loss) in internet.losses() {
        swept(fault, async |point| contract.create_and_recover(point, loss).await).await?;
        if supplier.guarantees().ownership == Ownership::Writable {
            swept(fault, async |point| contract.release(point, loss).await).await?;
        }
        if is_adoptable {
            swept(fault, async |point| contract.adopt(point, loss).await).await?;
        }
    }
    for &(fault, loss) in internet.misreads() {
        swept(fault, async |point| contract.read_with_faults(point, loss).await).await?;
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

pub async fn swept(fault: Fault, run: impl AsyncFn(&Arc<Failpoint>) -> Outcome) -> Outcome { sweep(fault, 1, run).await.map(drop).map_err(|broken| broken.to_string().into()) }
