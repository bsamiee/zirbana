use core::any::type_name;
use core::fmt::Debug;
use core::time::Duration;
use std::sync::Arc;

use futures::TryStreamExt;
use futures::future::OptionFuture;
use uuid::Uuid;
use zirbana_accounts::{Identity, Lookup, Observation, Operation, Progress, ProviderError, Recorded, Refusal, Replay, Resource, Submission, Supplier, http};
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
    let sent = supplier.create(request, owner).await?;
    resulting(supplier, &sent, owner).await
}

async fn resulting<T: Resource>(supplier: &dyn Supplier<T>, sent: &Submission, owner: Uuid) -> Outcome<Observation<T>> {
    let lookup = sent.id.as_deref().map_or(Lookup::Owner(owner), Lookup::Id);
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

pub async fn orders_once<T, Held>(internet: &Internet, supplier: &dyn Supplier<T>, stage: impl AsyncFn() -> Outcome<Held>, request: impl for<'held> Fn(&'held Held) -> T::Request<'held>) -> Outcome
where T: Resource + PartialEq {
    let order = Order { internet, supplier, stage, request };
    let is_adoptable = supplier.marks() && order.opened().await?.1.iter().any(|found| found.owner.is_none());
    for &(fault, loss) in internet.losses() {
        swept(fault, async |line| order.is_bought_once_and_found_again(line, loss).await).await?;
        if supplier.marks() {
            swept(fault, async |line| order.is_let_go_of_once(line, loss).await).await?;
        }
        if is_adoptable {
            swept(fault, async |line| order.is_taken_over_once(line, loss).await).await?;
        }
    }
    for &(fault, loss) in internet.misreads() {
        swept(fault, async |line| order.is_never_absent_for_a_failed_read(line, loss).await).await?;
    }
    Ok(())
}

pub async fn converges<Held, World>(internet: &Internet, stage: impl AsyncFn() -> Outcome<Held>, run: impl AsyncFn(&Held) -> Outcome, left: impl AsyncFn(&Held) -> Outcome<World>) -> Outcome
where World: PartialEq + Debug {
    let opened = async || {
        internet.reset().await?;
        stage().await
    };
    let whole = opened().await?;
    run(&whole).await?;
    let want = left(&whole).await?;
    for fault in [Fault::Unanswered, Fault::Unsent] {
        let cut = async |line: &Arc<Line>| {
            let held = opened().await?;
            let first = internet.losing_writes(line, Loss::Closed, run(&held)).await.map_err(|error| error.to_string());
            run(&held).await.map_err(|error| format!("a run that ended as {first:?} is not taken up again: {error}"))?;
            assert_eq!(left(&held).await?, want, "{line}: a run that ended as {first:?} and a second one leave another world");
            internet.written();
            run(&held).await?;
            assert_eq!(internet.written(), 0, "{line}: a run with nothing to do writes");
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
        let (supplier, replay, owner) = (self.supplier, self.supplier.replay(), Uuid::new_v4());
        let ((held, before), case) = (self.opened().await?, format!("{} ordered, {line} {loss}", type_name::<T>()));
        let answer = self.internet.losing(line, loss, supplier.create((self.request)(&held), owner)).await;
        let (made, left) = (supplier.made(&(self.request)(&held), owner).await?, census(supplier).await?);
        let count = left.len() - before.len();
        assert!(count <= 1 && Self::is_told(&answer, count == 1, self.internet.written() > 0, loss), "{case} answered {answer:?} and left {count}");
        assert!(count == 0 || made.is_some() || replay == Replay::Never, "{case} left an object that nobody finds again");
        self.is_followed(&answer).await?;
        let other = supplier.made(&(self.request)(&held), Uuid::new_v4()).await;
        assert!(!matches!(other, Ok(Some(_))), "{case} belongs to another owner too: {other:?}");
        if replay.repeats(Duration::ZERO) || answer.is_err_and(|error| error.is_rejected()) {
            let repeated = supplier.create((self.request)(&held), owner).await;
            let after = census(supplier).await?;
            assert!(after.len() == before.len() + 1 && (count == 0 || after == left), "{case}, sent again, answered {repeated:?} and turned {left:?} into {after:?}");
        }
        Ok(())
    }

    async fn is_never_absent_for_a_failed_read(&self, line: &Arc<Line>, loss: Loss) -> Outcome {
        let (supplier, owner) = (self.supplier, Uuid::new_v4());
        let ((held, _), case) = (self.opened().await?, format!("{} read, {line} {loss}", type_name::<T>()));
        let (sent, request) = (supplier.create((self.request)(&held), owner).await?, (self.request)(&held));
        let id = resulting(supplier, &sent, owner).await?.identity.id;
        let (is_found, listed) = (supplier.made(&request, owner).await?.is_some(), census(supplier).await?.len());
        let followed = OptionFuture::from(sent.operation.as_ref().map(|operation| supplier.status(operation)));
        let reads = async { (supplier.read(Lookup::Id(&id)).await, supplier.made(&request, owner).await, census(supplier).await, followed.await) };
        let (read, made, discovered, progress) = self.internet.losing(line, loss, reads).await;
        let is_absent = matches!(read, Ok(None)) || (is_found && matches!(made, Ok(None))) || discovered.as_ref().is_ok_and(|left| left.len() != listed);
        assert!(!is_absent, "{case} is absent from {read:?}, {made:?} or {discovered:?}");
        assert!(matches!(progress, None | Some(Err(_) | Ok(Progress::Finished))), "{case} says of a finished order {progress:?}");
        Ok(())
    }

    async fn is_removed_once_and_alone(&self, line: &Arc<Line>, loss: Loss) -> Outcome {
        let (supplier, request, owner) = (self.supplier, Uuid::new_v4(), Uuid::new_v4());
        let ((held, before), case) = (self.opened().await?, format!("{} removed, {line} {loss}", type_name::<T>()));
        let found = bought(supplier, (self.request)(&held), owner).await?;
        let recorded = Recorded { identity: found.identity.clone(), owner: Some(owner), account: None };
        let replaced = Recorded { identity: Identity { immutable: "earlier".to_owned(), ..found.identity }, owner: Some(owner), account: None };
        let stranger = found.owner.map(|_| (Refusal::Foreign, Recorded { owner: Some(Uuid::new_v4()), ..recorded.clone() }));
        self.internet.written();
        for (refusal, other) in stranger.into_iter().chain([(Refusal::Replaced, replaced)]) {
            let refused = [supplier.adopt(&other, None).await, supplier.remove(&other, request).await].map(|answer| answer.err().and_then(|error| error.refusal()));
            assert_eq!((refused, self.internet.written()), ([Some(refusal); 2], 0), "{case} for {other:?}");
        }
        let answer = self.internet.losing(line, loss, supplier.remove(&recorded, request)).await;
        let left = census(supplier).await?;
        assert!(Self::is_told(&answer, left.len() == before.len(), self.internet.written() > 0, loss), "{case} answered {answer:?} with {} left of {}", left.len(), before.len() + 1);
        self.is_followed(&answer).await?;
        supplier.remove(&recorded, request).await?;
        self.internet.written();
        supplier.remove(&recorded, request).await?;
        assert_eq!((census(supplier).await? == before, self.internet.written()), (true, 0), "{case}, then twice more, leaves what others hold");
        if let Some(account) = supplier.account().await? {
            let elsewhere = Recorded { account: Some(format!("not-{account}")), ..recorded.clone() };
            let answers = [supplier.recorded(&elsewhere).await.map(drop), supplier.remove(&elsewhere, request).await.map(drop)];
            assert!(answers.iter().all(Result::is_err), "{case}, looked up with the login of {account}, counts as removed for the account that has it: {answers:?}");
            assert!(supplier.recorded(&Recorded { account: Some(account), ..recorded }).await?.is_none(), "{case} is absent in its own account");
        }
        Ok(())
    }

    async fn is_taken_over_once(&self, line: &Arc<Line>, loss: Loss) -> Outcome {
        let (supplier, owner, case) = (self.supplier, Uuid::new_v4(), format!("{} adopted, {line} {loss}", type_name::<T>()));
        let unmarked = self.opened().await?.1.into_iter().find(|found| found.owner.is_none()).ok_or("the unmarked object is gone")?;
        let held = Recorded { identity: unmarked.identity, owner: Some(owner), account: None };
        let refused = supplier.remove(&held, owner).await.err().and_then(|error| error.refusal());
        assert_eq!((refused, self.internet.written()), (Some(Refusal::Foreign), 0), "{case} before its owner is recorded");
        let answer = self.internet.losing(line, loss, supplier.adopt(&held, None)).await;
        let is_marked = supplier.read(Lookup::Id(&held.identity.id)).await?.is_some_and(|found| found.is_owned_by(owner));
        assert!(Self::is_told(&answer, is_marked, false, loss), "{case} answered {answer:?}");
        self.is_followed(&answer).await?;
        supplier.adopt(&held, None).await?;
        self.internet.written();
        supplier.adopt(&held, None).await?;
        let taken = supplier.require(&held).await?;
        assert_eq!((taken.is_owned_by(owner), taken.observed == unmarked.observed, self.internet.written()), (true, true, 0), "{case}, then twice more");
        let next = Recorded { owner: Some(Uuid::new_v4()), ..held };
        let foreign = supplier.adopt(&next, None).await.err().and_then(|error| error.refusal());
        assert_eq!((foreign, self.internet.written()), (Some(Refusal::Foreign), 0), "{case} by another owner as well");
        Ok(())
    }

    async fn is_let_go_of_once(&self, line: &Arc<Line>, loss: Loss) -> Outcome {
        let (supplier, owner, case) = (self.supplier, Uuid::new_v4(), format!("{} let go of, {line} {loss}", type_name::<T>()));
        let (held, _) = self.opened().await?;
        let found = bought(supplier, (self.request)(&held), owner).await?;
        let recorded = supplier.record(found.identity.clone(), Some(owner)).await?;
        self.internet.written();
        let answer = self.internet.losing(line, loss, supplier.release(&recorded)).await;
        let has_written = self.internet.written() > 0;
        let left = supplier.require(&Recorded { owner: None, ..recorded.clone() }).await?;
        let is_told = if has_written && left.owner.is_some() { answer.is_err() } else { Self::is_told(&answer, left.owner.is_none(), false, loss) };
        assert!(is_told, "{case} answered {answer:?} and left {left:?}");
        self.is_followed(&answer).await?;
        supplier.release(&recorded).await?;
        self.internet.written();
        supplier.release(&recorded).await?;
        let free = supplier.require(&Recorded { owner: None, ..recorded.clone() }).await?;
        assert_eq!((free.owner, free.observed == found.observed, self.internet.written()), (None, true, 0), "{case}, then twice more, leaves the object as it was made");
        let next = Recorded { owner: Some(Uuid::new_v4()), ..recorded };
        self.is_followed(&supplier.adopt(&next, None).await).await?;
        assert!(supplier.require(&next).await?.is_owned_by(next.owner.unwrap_or_default()), "{case} and adopted by the next owner");
        let last = Recorded { owner: Some(Uuid::new_v4()), ..next.clone() };
        self.internet.written();
        let unproven = supplier.adopt(&last, last.owner).await.err().and_then(|error| error.refusal());
        assert_eq!((unproven, self.internet.written()), (Some(Refusal::Foreign), 0), "{case} and claimed under a mark it does not carry");
        self.is_followed(&supplier.adopt(&last, next.owner).await).await?;
        assert!(supplier.require(&last).await?.is_owned_by(last.owner.unwrap_or_default()), "{case} and taken back by the mark of a lost owner");
        Ok(())
    }

    fn is_told(answer: &Result<Submission, ProviderError>, is_done: bool, is_begun: bool, loss: Loss) -> bool {
        match answer {
            Ok(_) => is_done,
            Err(error) if is_done || is_begun => !error.is_rejected(),
            Err(error) => error.is_rejected() || !matches!(loss, Loss::Throttled | Loss::Denied),
        }
    }

    async fn is_followed(&self, answer: &Result<Submission, ProviderError>) -> Outcome {
        if let Ok(Submission { operation: Some(operation), .. }) = answer {
            let recorded = http::parse::<Operation>(&serde_json::to_vec(operation)?)?;
            assert_eq!(self.supplier.status(&recorded).await?, Progress::Finished, "{operation}, as a later process reads it");
        }
        Ok(())
    }

    async fn opened(&self) -> Outcome<(Held, Vec<Observation<T>>)> {
        self.internet.reset().await?;
        let opened = ((self.stage)().await?, census(self.supplier).await?);
        self.internet.written();
        Ok(opened)
    }
}
