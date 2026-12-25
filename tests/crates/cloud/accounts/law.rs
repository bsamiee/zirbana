use core::any::type_name;
use core::fmt::Debug;
use core::time::Duration;
use std::sync::Arc;

use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_accounts::{Lookup, Observation, ProviderError, Recorded, Refusal, Resource, Supplier};
use zirbana_faults::{Fault, Line, sweep};

use crate::internet::{Internet, Loss, Outcome};

// --- [TYPES] ---------------------------------------------------------------------------

struct Order<'order, T: Resource, Stage, Ask> {
    internet: &'order Internet,
    supplier: &'order dyn Supplier<T>,
    stage: Stage,
    request: Ask,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn census<T: Resource>(supplier: &dyn Supplier<T>) -> Result<Vec<Observation<T>>, ProviderError> { supplier.discover().try_collect().await }

pub async fn bought<T: Resource>(supplier: &dyn Supplier<T>, request: T::Request<'_>, owner: Uuid) -> Outcome<Observation<T>> {
    let id = supplier.create(request, owner).await?.id;
    let lookup = id.as_deref().map_or(Lookup::Owner(owner), Lookup::Id);
    Ok(supplier.read(lookup).await?.ok_or("the order left nothing")?)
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
    let order = Order { internet, supplier, stage, request };
    for &(fault, loss) in internet.losses() {
        swept(fault, async |line| order.is_removed_once_and_alone(line, loss).await).await?;
    }
    Ok(())
}

pub async fn orders_once<T, Held>(
    internet: &Internet,
    supplier: &dyn Supplier<T>,
    stage: impl AsyncFn() -> Outcome<Held>,
    request: impl for<'held> Fn(&'held Held) -> T::Request<'held>,
) -> Outcome
where
    T: Resource + PartialEq,
{
    let order = Order { internet, supplier, stage, request };
    for &(fault, loss) in internet.losses() {
        swept(fault, async |line| order.is_bought_once_and_found_again(line, loss).await).await?;
        order.is_taken_over_once(fault, loss).await?;
    }
    for &(fault, loss) in internet.misreads() {
        swept(fault, async |line| order.is_never_absent_for_a_failed_read(line, loss).await).await?;
    }
    Ok(())
}

pub async fn converges<Held, World>(internet: &Internet, stage: impl AsyncFn() -> Outcome<Held>, run: impl AsyncFn(&Held) -> Outcome, left: impl AsyncFn(&Held) -> Outcome<World>) -> Outcome
where
    World: PartialEq + Debug,
{
    let opened = async || {
        internet.reset().await?;
        stage().await
    };
    let whole = opened().await?;
    run(&whole).await?;
    let want = left(&whole).await?;
    let loss = Loss::Closed;
    for fault in [Fault::Unanswered, Fault::Unsent] {
        let cut = async |line: &Arc<Line>| {
            let held = opened().await?;
            let first = internet.losing_writes(line, loss, run(&held)).await.map_err(|error| error.to_string());
            run(&held).await.map_err(|error| format!("{loss}, which ended as {first:?}, is not taken up again: {error}"))?;
            assert_eq!(left(&held).await?, want, "{line} {loss}, which ended as {first:?}, and a second run leave another world");
            internet.written();
            run(&held).await?;
            assert_eq!(internet.written(), 0, "{line} {loss}: a run with nothing to do writes");
            Ok(())
        };
        swept(fault, cut).await?;
    }
    Ok(())
}

pub async fn swept(fault: Fault, run: impl AsyncFn(&Arc<Line>) -> Outcome) -> Outcome { sweep(fault, 1, run).await.map(drop).map_err(|broken| broken.to_string().into()) }

impl<T, Held, Stage, Ask> Order<'_, T, Stage, Ask>
where
    T: Resource + PartialEq,
    Stage: AsyncFn() -> Outcome<Held>,
    Ask: for<'held> Fn(&'held Held) -> T::Request<'held>,
{
    async fn is_bought_once_and_found_again(&self, line: &Arc<Line>, loss: Loss) -> Outcome {
        let (supplier, repeats, owner) = (self.supplier, self.supplier.replay().repeats(Duration::ZERO), Uuid::new_v4());
        let ((held, before), case) = (self.opened().await?, format!("{} ordered, {line} {loss}", type_name::<T>()));
        let answer = self.internet.losing(line, loss, supplier.create((self.request)(&held), owner)).await;
        let added = async || Ok::<_, ProviderError>(census(supplier).await?.len() - before.len());
        let (made, count) = (supplier.made(&(self.request)(&held), owner).await?, added().await?);
        let is_rejected = answer.as_ref().is_err_and(ProviderError::rejected);
        assert!(count <= 1 && !(is_rejected && count == 1) && !(answer.is_ok() && count == 0), "{case} answered {answer:?} and left {count}");
        assert!(count == 0 || made.is_some() || !repeats, "{case} left an object no lookup finds, and the order counts as repeatable");
        if repeats || is_rejected {
            let repeated = supplier.create((self.request)(&held), owner).await;
            assert_eq!(added().await?, 1, "{case}, sent again, answered {repeated:?}");
        }
        Ok(())
    }

    async fn is_never_absent_for_a_failed_read(&self, line: &Arc<Line>, loss: Loss) -> Outcome {
        let (supplier, owner) = (self.supplier, Uuid::new_v4());
        let ((held, _), case) = (self.opened().await?, format!("{} read, {line} {loss}", type_name::<T>()));
        let (found, request) = (bought(supplier, (self.request)(&held), owner).await?, (self.request)(&held));
        let (is_found, listed) = (supplier.made(&request, owner).await?.is_some(), census(supplier).await?.len());
        let reads = async { (supplier.read(Lookup::Id(&found.identity.id)).await, supplier.made(&request, owner).await, census(supplier).await) };
        let (read, made, discovered) = self.internet.losing(line, loss, reads).await;
        let is_absent = matches!(read, Ok(None)) || (is_found && matches!(made, Ok(None))) || discovered.as_ref().is_ok_and(|left| left.len() != listed);
        assert!(!is_absent, "{case} is absent from {read:?}, {made:?} or {discovered:?}");
        Ok(())
    }

    async fn is_removed_once_and_alone(&self, line: &Arc<Line>, loss: Loss) -> Outcome {
        let (supplier, request, owner) = (self.supplier, Uuid::new_v4(), Uuid::new_v4());
        let ((held, before), case) = (self.opened().await?, format!("{} removed, {line} {loss}", type_name::<T>()));
        let found = bought(supplier, (self.request)(&held), owner).await?;
        let [recorded, stranger] = [owner, Uuid::new_v4()].map(|owner| Recorded { identity: found.identity.clone(), owner: Some(owner) });
        self.internet.written();
        if found.owner.is_some() {
            let refused = [supplier.adopt(&stranger).await, supplier.remove(&stranger, request).await].map(|answer| answer.err().and_then(|error| error.refusal()));
            assert_eq!((refused, self.internet.written()), ([Some(Refusal::Foreign); 2], 0), "{case} for a stranger");
        }
        let answer = self.internet.losing(line, loss, supplier.remove(&recorded, request)).await;
        let left = census(supplier).await?;
        let is_told = if left.len() == before.len() { !answer.as_ref().is_err_and(ProviderError::rejected) } else { answer.is_err() };
        assert!(is_told, "{case} answered {answer:?} with {} left of {}", left.len(), before.len() + 1);
        supplier.remove(&recorded, request).await?;
        self.internet.written();
        supplier.remove(&recorded, request).await?;
        assert_eq!((census(supplier).await? == before, self.internet.written()), (true, 0), "{case}, then twice more, leaves what others hold");
        Ok(())
    }

    async fn is_taken_over_once(&self, fault: Fault, loss: Loss) -> Outcome {
        let unmarked = |held: Vec<Observation<T>>| held.into_iter().find(|found| self.supplier.marks() && found.owner.is_none());
        if unmarked(self.opened().await?.1).is_none() {
            return Ok(());
        }
        let adoption = async |line: &Arc<Line>| {
            let (supplier, owner, case) = (self.supplier, Uuid::new_v4(), format!("{} adopted, {line} {loss}", type_name::<T>()));
            let unmarked = unmarked(self.opened().await?.1).ok_or("the unmarked object is gone")?;
            let held = Recorded { identity: unmarked.identity.clone(), owner: Some(owner) };
            let refused = supplier.remove(&held, owner).await.err().and_then(|error| error.refusal());
            assert_eq!((refused, self.internet.written()), (Some(Refusal::Foreign), 0), "{case} before its owner is recorded");
            let answer = self.internet.losing(line, loss, supplier.adopt(&held)).await;
            let is_marked = supplier.read(Lookup::Id(&held.identity.id)).await?.is_some_and(|found| found.is_owned_by(owner));
            assert!(if is_marked { !answer.as_ref().is_err_and(ProviderError::rejected) } else { answer.is_err() }, "{case} answered {answer:?}");
            supplier.adopt(&held).await?;
            self.internet.written();
            supplier.adopt(&held).await?;
            let taken = supplier.require(&held).await?;
            assert_eq!((taken.is_owned_by(owner), taken.observed == unmarked.observed, self.internet.written()), (true, true, 0), "{case}, then twice more");
            Ok(())
        };
        swept(fault, adoption).await
    }

    async fn opened(&self) -> Outcome<(Held, Vec<Observation<T>>)> {
        self.internet.reset().await?;
        let opened = ((self.stage)().await?, census(self.supplier).await?);
        self.internet.written();
        Ok(opened)
    }
}
