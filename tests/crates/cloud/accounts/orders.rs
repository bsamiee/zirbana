use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, cell::Cell, error::Error, future::ready, iter, mem::discriminant, ops::Range, time::Duration};
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use futures::{StreamExt, stream};
use itertools::Itertools;
use reqwest::StatusCode;
use rstest::rstest;
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana_accounts::reconciliation::{Conclusion, Intent, Journal, Order, Reconciliation};
use zirbana_accounts::{
    Answer, Company, Comparison, Difference, Discovery, Guarantees, Idempotency, Identity, Limits, Location, Lookup, NativeScope, ObjectReference, Observation, Operation, Owner, Ownership, Provider,
    ProviderError, Refusal, Resource, Scope, Submission, Supplier, observed_with,
};
use zirbana_accounts_tests::Outcome;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Disk {
    gigabytes: u32,
    iops: u32,
}

impl Resource for Disk {
    type Request<'input> = &'input str;
    type Change<'input> = Self;

    const KIND: &'static str = "disk";

    fn compare(found: &Observation<Self>, change: &Self, _: Provider, (): ()) -> Comparison {
        let Self { gigabytes, iops } = found.observed;
        let differences =
            [(change.gigabytes != gigabytes).then(|| Difference::new("gigabytes", change.gigabytes, gigabytes)), (change.iops != iops).then(|| Difference::new("iops", change.iops, iops))];
        Comparison { refusal: (change.gigabytes < gigabytes).then_some(Refusal::Unsupported("disks do not shrink")), differences: differences.into_iter().flatten().collect(), ..Comparison::default() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Loss {
    Request,
    Reply,
    Refusal,
    Repeated,
    Effect,
}

#[derive(Debug)]
struct Harbor {
    guarantees: Guarantees,
    losses: Mutex<VecDeque<Option<Loss>>>,
    refused_reads: Mutex<VecDeque<Option<Answer>>>,
    objects: Mutex<Vec<Observation<Disk>>>,
    reads: AtomicUsize,
    writes: AtomicUsize,
}

impl Harbor {
    fn new(ownership: Ownership, idempotency: Idempotency, losses: &[Option<Loss>]) -> Self {
        let losses = Mutex::new(losses.iter().copied().collect());
        Self { guarantees: Guarantees { ownership, idempotency }, losses, refused_reads: Mutex::default(), objects: Mutex::default(), reads: AtomicUsize::new(0), writes: AtomicUsize::new(0) }
    }

    fn refusing_reads(self, answers: impl IntoIterator<Item = Option<Answer>>) -> Self {
        self.refused_reads.lock().extend(answers);
        self
    }

    fn hold(&self, owner: Option<Uuid>) -> ObjectReference {
        let found = Observation::new("data", "7", owner.map(Owner::Request), true, ORDERED);
        let reference = ObjectReference::new::<Disk>(found.identity.clone(), owner);
        self.objects.lock().push(found);
        reference
    }

    fn requests(&self) -> [usize; 2] { [&self.reads, &self.writes].map(|count| count.load(Ordering::Relaxed)) }

    fn write<T>(&self, effect: impl FnOnce(&mut Vec<Observation<Disk>>) -> Result<T, ProviderError>) -> Result<T, ProviderError> {
        self.writes.fetch_add(1, Ordering::Relaxed);
        let loss = self.losses.lock().pop_front().flatten();
        let (lost, refused) = (|| ProviderError::TimedOut.unconfirmed(), || HARBOR.refuse("the disk", Refusal::State("no capacity")));
        match loss {
            Some(Loss::Request) => Err(lost()),
            Some(Loss::Refusal) => Err(refused()),
            None => effect(&mut self.objects.lock()),
            Some(Loss::Reply) => effect(&mut self.objects.lock()).and(Err(lost())),
            Some(Loss::Repeated) => effect(&mut self.objects.lock()).and(Err(refused())),
            Some(Loss::Effect) => effect(&mut self.objects.lock().clone()),
        }
    }

    fn edit(&self, found: &Observation<Disk>, change: impl FnMut(&mut Observation<Disk>)) -> Result<Option<Operation>, ProviderError> {
        self.write(|objects| {
            objects.iter_mut().filter(|object| object.identity == found.identity).take(1).for_each(change);
            Ok(None)
        })
    }
}

#[async_trait]
impl Scope for Harbor {
    fn provider(&self) -> Provider { HARBOR }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some("dock".to_owned())) }
}

#[async_trait]
impl Supplier<Disk> for Harbor {
    fn guarantees(&self) -> Guarantees { self.guarantees }

    fn list(&self) -> Discovery<'_, Disk> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let refused = self.refused_reads.lock().pop_front().flatten();
        match refused {
            Some(answer) => stream::iter([Err(answer.error(HARBOR, "list the disks", "the list was refused"))]).boxed(),
            None => stream::iter(self.objects.lock().clone()).map(Ok).boxed(),
        }
    }

    async fn find_order(&self, name: &&str, owner: Uuid) -> Result<Option<Observation<Disk>>, ProviderError> {
        let lookup = if self.guarantees.ownership == Ownership::Unrecorded { Lookup::Id(name) } else { Lookup::Owner(owner) };
        self.find(lookup).await
    }

    async fn create(&self, name: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        let Guarantees { ownership, idempotency } = self.guarantees;
        self.write(|objects| match (objects.iter().find(|object| object.identity.id == name), idempotency) {
            (Some(_), Idempotency::Name) => Err(HARBOR.refuse(name, Refusal::State("the name is taken"))),
            (Some(held), Idempotency::Token { .. }) => Ok(Submission::new(&held.identity.id, None)),
            _ => {
                let mark = (ownership != Ownership::Unrecorded).then_some(Owner::Request(owner));
                objects.push(Observation::new(name, objects.len().to_string(), mark, true, ORDERED));
                Ok(Submission::new(name, None))
            }
        })
    }

    async fn mark(&self, found: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.edit(found, |object| object.owner = Some(Owner::Request(owner))) }

    async fn apply(&self, found: &Observation<Disk>, change: &<Disk as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.edit(found, |object| match &mut object.observed {
            Disk { gigabytes, .. } if *gigabytes != change.gigabytes => *gigabytes = change.gigabytes,
            Disk { iops, .. } => *iops = change.iops,
        })
    }

    async fn delete(&self, found: &Observation<Disk>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.write(|objects| {
            objects.retain(|object| object.identity != found.identity);
            Ok(None)
        })
    }
}

#[derive(Debug)]
struct Cut;

struct Notes {
    calls: Cell<usize>,
    order: Option<Order>,
    may_send: bool,
    reasons: Vec<String>,
}

impl Notes {
    const fn cut_after(calls: usize) -> Self { Self { calls: Cell::new(calls), order: None, may_send: true, reasons: Vec::new() } }

    fn call(&self) -> Result<(), Cut> {
        let left = self.calls.get().checked_sub(1).ok_or(Cut)?;
        self.calls.set(left);
        Ok(())
    }

    fn save(&mut self, order: &Order) -> Result<(), Cut> {
        self.call()?;
        self.order = Some(order.clone());
        Ok(())
    }
}

impl Journal<Disk> for Notes {
    type Error = Cut;

    async fn read<O>(&self, work: impl Future<Output = O>) -> Result<O, Cut> {
        self.call()?;
        Ok(work.await)
    }

    async fn sleep(&mut self, pause: Duration, reason: &str) -> Result<(), Cut> {
        self.reasons.push(reason.to_owned());
        sleep(pause).await;
        Ok(())
    }

    fn may_send(&self) -> Result<(), Cut> { self.may_send.ok_or(Cut) }

    fn intend(&mut self, order: &Order, _: Option<&Observation<Disk>>) -> impl Future<Output = Result<(), Cut>> { ready(self.save(order)) }

    async fn send<O>(&self, work: impl Future<Output = O>) -> Result<O, Cut> {
        self.call()?;
        let answer = work.await;
        self.call().map(|()| answer)
    }

    fn acknowledge(&mut self, order: &Order) -> impl Future<Output = Result<(), Cut>> { ready(self.save(order)) }
}

// --- [FIXTURES] ------------------------------------------------------------------------

const HARBOR: Provider = Provider::Other(&Company { name: "Harbor", ignores_case: false });
const OWNER: Uuid = Uuid::from_u128(7);
const NEXT: Uuid = Uuid::from_u128(8);
const WITHIN: Duration = Duration::from_mins(30);
const HOUR: Duration = Duration::from_hours(1);
const MINUTE: Duration = Duration::from_mins(1);
const ORDERED: Disk = Disk { gigabytes: 10, iops: 3_000 };
const LARGER: Disk = Disk { gigabytes: 20, iops: 6_000 };

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ORDERS]

#[rstest]
#[case::answered(Ownership::Writable, Idempotency::None, &[], Ok(()), 1, 1)]
#[case::refused(Ownership::Writable, Idempotency::None, &[Some(Loss::Refusal)], Err(true), 0, 1)]
#[case::name_refuses_a_duplicate(Ownership::ReadOnly, Idempotency::Name, &[Some(Loss::Request)], Ok(()), 1, 2)]
#[case::token_repeats_the_answer(Ownership::Writable, Idempotency::Token { valid: HOUR }, &[Some(Loss::Request); 2], Ok(()), 1, 3)]
#[case::lost_reply_found_by_its_mark(Ownership::Writable, Idempotency::None, &[Some(Loss::Reply)], Ok(()), 1, 1)]
#[case::lost_request_that_could_buy_twice(Ownership::Writable, Idempotency::None, &[Some(Loss::Request)], Err(false), 0, 1)]
#[case::lost_reply_without_an_owner(Ownership::Unrecorded, Idempotency::Name, &[Some(Loss::Reply)], Err(false), 1, 1)]
#[case::refused_after_a_client_below_sent_it_twice(Ownership::Writable, Idempotency::None, &[Some(Loss::Repeated)], Ok(()), 1, 1)]
#[case::repeat_refused_while_the_first_may_stand(Ownership::Writable, Idempotency::Token { valid: HOUR }, &[Some(Loss::Request), Some(Loss::Refusal)], Err(false), 0, 2)]
#[tokio::test(start_paused = true)]
async fn an_order_buys_one_object_whatever_is_lost(
    #[case] ownership: Ownership,
    #[case] idempotency: Idempotency,
    #[case] losses: &[Option<Loss>],
    #[case] want: Result<(), bool>,
    #[case] bought: usize,
    #[case] written: usize,
) {
    let harbor = Harbor::new(ownership, idempotency, losses);
    let ordered = (&harbor as &dyn Supplier<Disk>).order(&"data", OWNER, None, &[], WITHIN).await;
    let answer = ordered.as_ref().map(drop).map_err(ProviderError::is_rejected);
    assert_eq!((answer, harbor.objects.lock().len(), harbor.requests()[1]), (want, bought, written), "{ordered:?}");
}

#[rstest]
#[case::name(Idempotency::Name, HOUR, Ok(()), 1)]
#[case::token_still_valid(Idempotency::Token { valid: HOUR }, HOUR / 2, Ok(()), 1)]
#[case::token_expired(Idempotency::Token { valid: HOUR }, HOUR, Err(false), 0)]
#[case::nothing_recognizes_it(Idempotency::None, Duration::ZERO, Err(false), 0)]
#[tokio::test(start_paused = true)]
async fn an_order_of_an_earlier_run_is_sent_again_only_where_that_buys_nothing(#[case] idempotency: Idempotency, #[case] earlier: Duration, #[case] want: Result<(), bool>, #[case] written: usize) {
    let harbor = Harbor::new(Ownership::Writable, idempotency, &[]);
    let ordered = (&harbor as &dyn Supplier<Disk>).order(&"data", OWNER, Some(earlier), &[], WITHIN).await;
    assert_eq!((ordered.as_ref().map(drop).map_err(ProviderError::is_rejected), harbor.requests()[1]), (want, written), "{ordered:?}");
}

#[tokio::test(start_paused = true)]
async fn an_order_that_runs_again_goes_on_with_its_object_and_the_changes_left() -> Outcome {
    let harbor = Harbor::new(Ownership::Writable, Idempotency::None, &[None, Some(Loss::Refusal)]);
    let order = async || (&harbor as &dyn Supplier<Disk>).order(&"data", OWNER, None, &[LARGER], WITHIN).await;
    assert_eq!(order().await.map(drop).map_err(|error| error.is_rejected()), Err(false), "the disk exists, and its change was refused");
    let (reference, found) = order().await?;
    assert_eq!((reference.owner, reference.account.as_deref(), found.observed, harbor.objects.lock().len()), (Some(OWNER), Some("dock"), LARGER, 1));
    Ok(())
}

async fn follow(harbor: &Harbor, intent: Intent<'_, '_, Disk>, order: Order, notes: &mut Notes) -> Result<Conclusion<Disk>, Cut> {
    Reconciliation::new(harbor as &dyn Supplier<Disk>, intent, order, Duration::MAX).run(notes).await
}

fn reloaded(order: &Order) -> Result<Order, Box<dyn Error>> { Ok(HARBOR.decode(&serde_json::to_value(order)?)?) }

#[rstest]
#[case::within_the_limit(&[MINUTE, MINUTE], Ok(()), 1, MINUTE..WITHIN)]
#[case::beyond_it(&[MINUTE, HOUR], Err(true), 0, MINUTE..WITHIN)]
#[case::at_once(&[Duration::ZERO, Duration::ZERO], Ok(()), 1, Duration::from_secs(1)..MINUTE)]
#[tokio::test(start_paused = true)]
async fn a_refused_read_is_repeated_when_its_supplier_asks(#[case] pauses: &[Duration], #[case] want: Result<(), bool>, #[case] written: usize, #[case] waited: Range<Duration>) {
    let throttled = pauses.iter().map(|after| Some(Answer { status: Some(StatusCode::TOO_MANY_REQUESTS), after: Some(*after), ..Answer::default() }));
    let (harbor, began) = (Harbor::new(Ownership::Writable, Idempotency::None, &[]).refusing_reads(throttled), Instant::now());
    let ordered = (&harbor as &dyn Supplier<Disk>).order(&"data", OWNER, None, &[], WITHIN).await;
    assert_eq!((ordered.as_ref().map(drop).map_err(ProviderError::is_rejected), harbor.requests()[1]), (want, written), "{ordered:?}");
    assert!(waited.contains(&began.elapsed()), "after {:?}", began.elapsed());
}

#[rstest]
#[case::which_bought_nothing(Loss::Refusal, 2)]
#[case::which_a_client_below_sent_twice(Loss::Repeated, 1)]
#[tokio::test(start_paused = true)]
async fn an_order_refused_out_of_sight_is_looked_for_before_it_goes_out_again(#[case] loss: Loss, #[case] written: usize) -> Outcome {
    let unread = Answer { status: Some(StatusCode::BAD_GATEWAY), ..Answer::default() };
    let harbor = Harbor::new(Ownership::Writable, Idempotency::None, &[Some(loss)]).refusing_reads([None, Some(unread), Some(unread)]);
    let (mut notes, create) = (Notes::cut_after(usize::MAX), Intent::Create(&"data"));
    let refused = follow(&harbor, create, Order::new(OWNER), &mut notes).await;
    assert_matches!(&refused, Ok(Conclusion::Unread(error)) if error.refusal() == Some(Refusal::State("no capacity")) && !error.is_rejected(), "{refused:?}");
    let saved = reloaded(notes.order.as_ref().ok_or("the order that went out was not saved")?)?;
    let unseen = follow(&harbor, Intent::Create(&"data"), saved.clone(), &mut notes).await;
    assert_matches!(&unseen, Ok(Conclusion::Unread(error)) if !error.is_rejected(), "{unseen:?}");
    let settled = follow(&harbor, Intent::Create(&"data"), saved.clone(), &mut Notes { may_send: false, ..Notes::cut_after(usize::MAX) }).await;
    assert_eq!((matches!(&settled, Ok(Conclusion::Refused(_))), harbor.requests()[1]), (written == 2, 1), "{settled:?}");
    let ended = follow(&harbor, Intent::Create(&"data"), saved, &mut notes).await;
    assert_matches!(&ended, Ok(Conclusion::Settled(Some(_))), "{ended:?}");
    assert_eq!((harbor.objects.lock().len(), harbor.requests()[1]), (1, written));
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn an_order_its_program_saved_goes_on_after_a_cut_at_any_call(#[values(Idempotency::Name, Idempotency::None)] idempotency: Idempotency, #[values(true, false)] is_creation: bool) -> Outcome {
    for calls in 0.. {
        let harbor = Harbor::new(Ownership::Writable, idempotency, &[]);
        let disk = (!is_creation).then(|| harbor.hold(Some(OWNER)));
        let intent = || -> Intent<'_, '_, Disk> { disk.as_ref().map_or(Intent::Create(&"data"), |object| Intent::Change { object, change: &LARGER, forced: None }) };
        let mut notes = Notes::cut_after(calls);
        let first = follow(&harbor, intent(), Order::new(OWNER), &mut notes).await;
        let is_cut = first.is_err();
        let ended = if is_cut {
            let saved = notes.order.as_ref().map_or(Ok(Order::new(OWNER)), reloaded)?;
            follow(&harbor, intent(), saved, &mut Notes::cut_after(usize::MAX)).await
        } else {
            first
        };
        let disks = harbor.objects.lock().iter().map(|found| found.observed).collect::<Vec<_>>();
        match ended {
            Ok(Conclusion::Settled(Some(_))) => assert_eq!(disks, [if is_creation { ORDERED } else { LARGER }], "cut after {calls} calls"),
            Ok(Conclusion::Unresolved(_)) if is_creation && idempotency == Idempotency::None => assert_eq!(disks, [], "cut after {calls} calls"),
            ended => return Err(format!("cut after {calls} calls, it ended with {ended:?}").into()),
        }
        if !is_cut {
            break;
        }
    }
    Ok(())
}

// --- [CHANGES]

#[rstest]
#[case::two_parts(&[], LARGER, Ok(LARGER), 2)]
#[case::lost_reply(&[Some(Loss::Reply)], LARGER, Ok(LARGER), 2)]
#[case::lost_request(&[None, Some(Loss::Request)], LARGER, Ok(LARGER), 3)]
#[case::repeat_refused(&[Some(Loss::Request), Some(Loss::Refusal)], LARGER, Err(false), 2)]
#[case::accepted_without_effect(&[Some(Loss::Effect)], LARGER, Err(false), 1)]
#[case::refused_first_part(&[Some(Loss::Refusal)], LARGER, Err(true), 1)]
#[case::refused_second_part(&[None, Some(Loss::Refusal)], LARGER, Err(false), 2)]
#[case::nothing_to_change(&[], ORDERED, Ok(ORDERED), 0)]
#[case::unsupported(&[], Disk { gigabytes: 5, ..ORDERED }, Err(true), 0)]
#[tokio::test(start_paused = true)]
async fn a_change_goes_out_part_by_part_until_the_object_shows_it(#[case] losses: &[Option<Loss>], #[case] change: Disk, #[case] want: Result<Disk, bool>, #[case] written: usize) {
    let harbor = Harbor::new(Ownership::Writable, Idempotency::None, losses);
    let reference = harbor.hold(Some(OWNER));
    let settled = (&harbor as &dyn Supplier<Disk>).settle(&reference, &change, NEXT, WITHIN).await;
    let answer = settled.as_ref().map(|found| found.observed).map_err(ProviderError::is_rejected);
    assert_eq!((answer, harbor.requests()[1]), (want, written), "{settled:?}");
}

#[rstest]
#[case::accepted_without_effect(None, "the supplier has not confirmed the change of gigabytes and of iops")]
#[case::refused_read(Some(Answer { status: Some(StatusCode::SERVICE_UNAVAILABLE), after: Some(MINUTE), ..Answer::default() }), "Harbor failed to list the disks: the list was refused")]
#[tokio::test(start_paused = true)]
async fn a_wait_names_what_its_supplier_has_left_open(#[case] refused: Option<Answer>, #[case] want: &str) {
    const LOOKS: usize = 12;
    let harbor = Harbor::new(Ownership::Writable, Idempotency::None, &[Some(Loss::Effect)]).refusing_reads(iter::repeat_n(refused, LOOKS));
    let (reference, mut notes) = (harbor.hold(Some(OWNER)), Notes::cut_after(LOOKS));
    let ended = follow(&harbor, Intent::Change { object: &reference, change: &LARGER, forced: None }, Order::new(NEXT), &mut notes).await;
    assert_matches!(ended, Err(Cut));
    assert_eq!(notes.reasons.into_iter().dedup().collect_vec(), [want]);
}

// --- [REFERENCES]

#[rstest]
#[case::another_kind(|reference| ObjectReference { kind: "snapshot".into(), ..reference }, Refusal::Invalid(""), 0)]
#[case::another_account(|reference| ObjectReference { account: Some("pier".to_owned()), ..reference }, Refusal::Invalid(""), 0)]
#[case::another_provider(|reference| ObjectReference { scope: Some(NativeScope { provider: Provider::Aws.to_string(), location: Location::default() }), ..reference }, Refusal::Invalid(""), 0)]
#[case::replaced_object(|reference: ObjectReference| ObjectReference { identity: Identity { immutable: "6".to_owned(), ..reference.identity }, ..reference }, Refusal::Replaced, 1)]
#[case::another_owner(|reference| ObjectReference { owner: Some(NEXT), ..reference }, Refusal::Foreign, 1)]
#[tokio::test]
async fn a_reference_to_something_else_changes_and_removes_nothing(#[case] edit: fn(ObjectReference) -> ObjectReference, #[case] want: Refusal, #[case] reads: usize) {
    let harbor = Harbor::new(Ownership::Writable, Idempotency::None, &[]);
    let reference = harbor.hold(Some(OWNER));
    let (disks, other) = (&harbor as &dyn Supplier<Disk>, edit(reference));
    let refused = [disks.change(&other, &LARGER, NEXT).await, disks.remove(&other, NEXT).await].map(|answer| answer.err().and_then(|error| error.refusal()).as_ref().map(discriminant));
    assert_eq!((refused, harbor.requests()), ([Some(discriminant(&want)); 2], [reads * 2, 0]), "{other:?}");
}

#[rstest]
#[case::free(Ownership::Writable, None, None, Ok(()), 1)]
#[case::own(Ownership::Writable, Some(NEXT), None, Ok(()), 0)]
#[case::owned_by_another(Ownership::Writable, Some(OWNER), None, Err(Some(Refusal::Foreign)), 0)]
#[case::lost_record(Ownership::Writable, Some(OWNER), Some(OWNER), Ok(()), 1)]
#[case::lost_record_of_a_third(Ownership::Writable, Some(OWNER), Some(NEXT), Err(Some(Refusal::Foreign)), 0)]
#[case::owner_that_cannot_be_rewritten(Ownership::ReadOnly, Some(OWNER), Some(OWNER), Err(Some(Refusal::Foreign)), 0)]
#[case::owner_nobody_records(Ownership::Unrecorded, None, None, Ok(()), 0)]
#[tokio::test]
async fn an_object_changes_hands_only_when_it_is_free_or_its_former_owner_is_proven(
    #[case] ownership: Ownership,
    #[case] owner: Option<Uuid>,
    #[case] lost: Option<Uuid>,
    #[case] want: Result<(), Option<Refusal>>,
    #[case] written: usize,
) {
    let harbor = Harbor::new(ownership, Idempotency::None, &[]);
    let reference = harbor.hold(owner);
    let adopted = (&harbor as &dyn Supplier<Disk>).adopt(&ObjectReference { owner: Some(NEXT), ..reference }, lost).await;
    assert_eq!((adopted.map(drop).map_err(|error| error.refusal()), harbor.requests()[1]), (want, written));
}

// --- [LISTINGS]

#[rstest]
#[case::loaded(3, Some(5), 1, &[Ok(Some(5)); 3])]
#[case::unread(3, None, 1, &[Ok(None), Ok(None), Ok(None), Err(ErrorKind::TimedOut)])]
#[case::nothing_listed(0, None, 0, &[])]
#[tokio::test]
async fn a_listing_keeps_its_rows_when_what_they_share_cannot_be_read(#[case] rows: usize, #[case] shared: Option<u32>, #[case] loads: usize, #[case] want: &[Result<Option<u32>, ErrorKind>]) {
    let loaded = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&loaded);
    let load = move |_: &[Result<usize, ProviderError>]| {
        count.fetch_add(1, Ordering::Relaxed);
        ready(shared.ok_or(ProviderError::TimedOut))
    };
    let observe = |row: usize, shared: Option<Arc<u32>>| ready(Ok(Observation::new(row.to_string(), row.to_string(), None, true, shared.as_deref().copied())));
    let listed = observed_with(Limits::default(), stream::iter(0..rows).map(Ok).boxed(), load, observe).map(|found| found.map(|found| found.observed).map_err(|error| error.kind()));
    assert_eq!((listed.collect::<Vec<_>>().await.as_slice(), loaded.load(Ordering::Relaxed)), (want, loads));
}
