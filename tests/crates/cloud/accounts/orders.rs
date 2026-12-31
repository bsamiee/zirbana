use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, iter, mem::discriminant, ops::Range, time::Duration};
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::sync::nonpoison::Mutex;
use std::thread;

use async_trait::async_trait;
use futures::{StreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::StatusCode;
use rstest::rstest;
use serde::Serialize;
use serde_json::json;
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;
use zirbana_accounts::reconciliation::{Conclusion, Journal, Order, Reconciliation};
use zirbana_accounts::{
    Answer, Comparison, Condition, Difference, Discovery, Guarantees, Idempotency, Identity, Intent, Kind, Location, Lookup, NativeScope, Natives, ObjectReference, Observation, Operation, Owner,
    Ownership, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier,
};
use zirbana_accounts_tests::Outcome;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct Disk {
    gigabytes: u32,
    iops: u32,
}

impl Resource for Disk {
    type Request<'input> = &'input str;
    type Change<'input> = Self;

    const KIND: &'static str = "disk";

    fn compare(found: &Observation<Self>, change: &Self, (): ()) -> Comparison {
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
    writes: AtomicUsize,
}

impl Harbor {
    fn new(ownership: Ownership, idempotency: Idempotency, losses: &[Option<Loss>]) -> Self {
        let losses = Mutex::new(losses.iter().copied().collect());
        Self { guarantees: Guarantees { ownership, idempotency }, losses, refused_reads: Mutex::default(), objects: Mutex::default(), writes: AtomicUsize::new(0) }
    }

    fn refusing_reads(self, answers: impl IntoIterator<Item = Option<Answer>>) -> Self {
        self.refused_reads.lock().extend(answers);
        self
    }

    fn hold(&self, owner: Option<Uuid>) -> ObjectReference {
        let found = Observation::new("data", "7", owner.map(Owner::Request), Condition::Ready, ORDERED);
        let reference = ObjectReference::new::<Disk>(found.identity.clone(), owner);
        self.objects.lock().push(found);
        reference
    }

    fn written(&self) -> usize { self.writes.load(Ordering::Relaxed) }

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

    fn edit(&self, found: &Observation<Disk>, change: impl FnMut(&mut Observation<Disk>)) -> Result<Operation, ProviderError> {
        self.write(|objects| {
            objects.iter_mut().filter(|object| object.identity == found.identity).take(1).for_each(change);
            Ok(Operation::default())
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
        let refused = self.refused_reads.lock().pop_front().flatten();
        match refused {
            Some(answer) => stream::iter([Err(answer.error(HARBOR, "list the disks", "the list was refused"))]).boxed(),
            None => stream::iter(self.objects.lock().clone()).map(Ok).boxed(),
        }
    }

    fn check(&self, name: &&str) -> Result<(), ProviderError> { (!name.is_empty()).ok_or_else(|| HARBOR.refuse("the disk", UNNAMED)) }

    async fn find_order(&self, name: &&str, owner: Uuid) -> Result<Option<Observation<Disk>>, ProviderError> {
        let lookup = if self.guarantees.ownership == Ownership::Unrecorded { Lookup::Id(name) } else { Lookup::Owner(owner) };
        self.find(lookup).await
    }

    async fn create(&self, name: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        let Guarantees { ownership, idempotency } = self.guarantees;
        self.write(|objects| match (objects.iter().find(|object| object.identity.id == name), idempotency) {
            (Some(_), Idempotency::Name) => Err(HARBOR.refuse(name, Refusal::State("the name is taken"))),
            (Some(held), Idempotency::Token { .. }) => Ok(Submission::new(&held.identity.id, ())),
            _ => {
                let mark = (ownership != Ownership::Unrecorded).then_some(Owner::Request(owner));
                objects.push(Observation::new(name, objects.len().to_string(), mark, Condition::Ready, ORDERED));
                Ok(Submission::new(name, ()))
            }
        })
    }

    async fn mark(&self, found: &Observation<Disk>, owner: Uuid) -> Result<Operation, ProviderError> { self.edit(found, |object| object.owner = Some(Owner::Request(owner))) }

    async fn apply(&self, found: &Observation<Disk>, change: &<Disk as Resource>::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        self.edit(found, |object| match &mut object.observed {
            Disk { gigabytes, .. } if *gigabytes != change.gigabytes => *gigabytes = change.gigabytes,
            Disk { iops, .. } => *iops = change.iops,
        })
    }

    async fn delete(&self, found: &Observation<Disk>, _: Uuid) -> Result<Operation, ProviderError> {
        self.write(|objects| {
            objects.retain(|object| object.identity != found.identity);
            Ok(Operation::default())
        })
    }
}

#[derive(Debug)]
struct Pier {
    rows: usize,
    collapsed: Option<usize>,
    depth: Option<u32>,
}

#[async_trait]
impl Scope for Pier {
    fn provider(&self) -> Provider { HARBOR }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(None) }
}

#[async_trait]
impl Natives<usize> for Pier {
    type Endpoint = ();

    fn rows(&self, (): (), _: Option<Lookup<'_>>) -> BoxStream<'_, Result<usize, ProviderError>> { stream::iter(0..self.rows).map(Ok).boxed() }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<usize>, ProviderError> { Ok(id.parse().ok()) }

    async fn erase<T: Sync>(&self, (): (), found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { Err(HARBOR.refuse(&found.identity.id, UNNAMED)) }
}

#[derive(Debug, Serialize)]
struct Berth(Option<u32>);

impl Resource for Berth {
    type Request<'input> = ();

    const KIND: &'static str = "berth";
}

#[async_trait]
impl Kind<Pier> for Berth {
    type Native = usize;
    type Related = Option<u32>;

    const ENDPOINT: () = ();
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Unrecorded, idempotency: Idempotency::None };

    async fn complete(pier: &Pier, native: usize) -> Result<usize, ProviderError> { (pier.collapsed != Some(native)).then_some(native).ok_or_else(|| HARBOR.refuse(native, Refusal::Absent)) }

    async fn related(pier: &Pier, _: &[usize]) -> Result<Option<u32>, ProviderError> { pier.depth.map(Some).ok_or(ProviderError::TimedOut) }

    fn observe(_: &Pier, native: usize, depth: &Option<u32>) -> Result<Observation<Self>, ProviderError> {
        Ok(Observation::new(native.to_string(), native.to_string(), None, Condition::Ready, Self(*depth)))
    }
}

#[derive(Debug)]
struct Closed;

#[derive(Default)]
struct Notes {
    order: Option<Order>,
    is_closed: bool,
    saving: Duration,
    reasons: Vec<String>,
}

impl Journal<Disk> for Notes {
    type Error = Closed;

    async fn read<O>(&self, work: impl Future<Output = O>) -> Result<O, Closed> { Ok(work.await) }

    async fn sleep(&mut self, pause: Duration, reason: &str) -> Result<(), Closed> {
        self.reasons.push(reason.to_owned());
        sleep(pause).await;
        Ok(())
    }

    fn may_send(&self) -> Result<(), Closed> { (!self.is_closed).ok_or(Closed) }

    async fn intend(&mut self, order: &Order, _: Option<&Observation<Disk>>) -> Result<(), Closed> {
        thread::sleep(self.saving);
        self.acknowledge(order).await
    }

    async fn send<O>(&self, work: impl Future<Output = O>) -> Result<O, Closed> { Ok(work.await) }

    async fn acknowledge(&mut self, order: &Order) -> Result<(), Closed> {
        self.order = Some(order.clone());
        Ok(())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

const HARBOR: Provider = Provider::Other("Harbor");
const UNNAMED: Refusal = Refusal::Unsupported("nothing goes by that name");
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
#[case::sent_by_an_earlier_run_under_its_name(Ownership::Writable, Idempotency::Name, &[], Ok(()), 1, 1, Some(HOUR))]
#[case::sent_by_an_earlier_run_within_its_token(Ownership::Writable, Idempotency::Token { valid: HOUR }, &[], Ok(()), 1, 1, Some(HOUR / 2))]
#[case::sent_by_an_earlier_run_before_its_token_ended(Ownership::Writable, Idempotency::Token { valid: HOUR }, &[], Err(false), 0, 0, Some(HOUR))]
#[case::sent_by_an_earlier_run_that_nothing_recognizes(Ownership::Writable, Idempotency::None, &[], Err(false), 0, 0, Some(Duration::ZERO))]
#[tokio::test(start_paused = true)]
async fn an_order_buys_one_object_whatever_is_lost(
    #[case] ownership: Ownership,
    #[case] idempotency: Idempotency,
    #[case] losses: &[Option<Loss>],
    #[case] want: Result<(), bool>,
    #[case] bought: usize,
    #[case] written: usize,
    #[case(default(None))] earlier: Option<Duration>,
) {
    let harbor = Harbor::new(ownership, idempotency, losses);
    let ordered = (&harbor as &dyn Supplier<Disk>).order(&"data", OWNER, earlier, &[], WITHIN).await;
    let answer = ordered.as_ref().map(drop).map_err(ProviderError::is_rejected);
    assert_eq!((answer, harbor.objects.lock().len(), harbor.written()), (want, bought, written), "{ordered:?}");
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

#[tokio::test]
async fn an_order_its_supplier_cannot_take_is_refused_before_it_goes_out() {
    let harbor = Harbor::new(Ownership::Writable, Idempotency::None, &[]);
    let refused = (&harbor as &dyn Supplier<Disk>).order(&"", OWNER, None, &[], WITHIN).await;
    assert_eq!((refused.err().and_then(|error| error.refusal()), harbor.written()), (Some(UNNAMED), 0));
}

#[rstest]
#[case::within_the_limit(&[MINUTE, MINUTE], Ok(()), 1, MINUTE..WITHIN)]
#[case::beyond_it(&[MINUTE, HOUR], Err(true), 0, MINUTE..WITHIN)]
#[case::at_once(&[Duration::ZERO, Duration::ZERO], Ok(()), 1, Duration::from_secs(1)..MINUTE)]
#[tokio::test(start_paused = true)]
async fn a_refused_read_is_repeated_when_its_supplier_asks(#[case] pauses: &[Duration], #[case] want: Result<(), bool>, #[case] written: usize, #[case] waited: Range<Duration>) {
    let throttled = pauses.iter().map(|after| Some(Answer { status: Some(StatusCode::TOO_MANY_REQUESTS), after: Some(*after), ..Answer::default() }));
    let (harbor, began) = (Harbor::new(Ownership::Writable, Idempotency::None, &[]).refusing_reads(throttled), Instant::now());
    let ordered = (&harbor as &dyn Supplier<Disk>).order(&"data", OWNER, None, &[], WITHIN).await;
    assert_eq!((ordered.as_ref().map(drop).map_err(ProviderError::is_rejected), harbor.written()), (want, written), "{ordered:?}");
    assert!(waited.contains(&began.elapsed()), "after {:?}", began.elapsed());
}

#[rstest]
#[case::which_bought_nothing(Loss::Refusal, 2)]
#[case::which_a_client_below_sent_twice(Loss::Repeated, 1)]
#[tokio::test(start_paused = true)]
async fn an_order_refused_out_of_sight_is_looked_for_before_it_goes_out_again(#[case] loss: Loss, #[case] written: usize) -> Outcome {
    let unread = Answer { status: Some(StatusCode::BAD_GATEWAY), ..Answer::default() };
    let harbor = Harbor::new(Ownership::Writable, Idempotency::None, &[Some(loss)]).refusing_reads([None, Some(unread), Some(unread)]);
    let (create, mut notes) = (Intent::<Disk>::Create(&"data"), Notes::default());
    let follow = async |order: Order, notes: &mut Notes| Reconciliation::new(&harbor as &dyn Supplier<Disk>, create, order, Duration::MAX).run(notes).await;
    let refused = follow(create.order(OWNER)?, &mut notes).await;
    assert_matches!(&refused, Ok(Conclusion::Unread(error)) if error.refusal() == Some(Refusal::State("no capacity")) && !error.is_rejected(), "{refused:?}");
    let saved = HARBOR.decode::<Order>(&serde_json::to_value(notes.order.as_ref().ok_or("the order that went out was not saved")?)?)?;
    let unseen = follow(saved.clone(), &mut notes).await;
    assert_matches!(&unseen, Ok(Conclusion::Unread(error)) if !error.is_rejected(), "{unseen:?}");
    let settled = follow(saved.clone(), &mut Notes { is_closed: true, ..Notes::default() }).await;
    assert_eq!((matches!(&settled, Ok(Conclusion::Refused(_))), harbor.written()), (written == 2, 1), "{settled:?}");
    let ended = follow(saved, &mut notes).await;
    assert_matches!(&ended, Ok(Conclusion::Settled(Some(_))), "{ended:?}");
    assert_eq!((harbor.objects.lock().len(), harbor.written()), (1, written));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_order_whose_token_ends_while_it_is_saved_waits_for_no_answer() -> Outcome {
    const LEFT: Duration = Duration::from_millis(100);
    let harbor = Harbor::new(Ownership::Writable, Idempotency::Token { valid: HOUR }, &[Some(Loss::Request)]);
    let (create, mut notes) = (Intent::<Disk>::Create(&"data"), Notes { is_closed: true, ..Notes::default() });
    let follow = async |order: Order, notes: &mut Notes| Reconciliation::new(&harbor as &dyn Supplier<Disk>, create, order, Duration::MAX).run(notes).await;
    assert_matches!(follow(create.order(OWNER)?, &mut notes).await, Err(Closed));
    let mut saved = serde_json::to_value(notes.order.as_ref().ok_or("the order that went out was not saved")?)?;
    saved["stage"]["unanswered"]["at"] = json!(Timestamp::now() - HOUR.saturating_sub(LEFT));
    let began = Instant::now();
    let ended = follow(HARBOR.decode::<Order>(&saved)?, &mut Notes { saving: LEFT, ..Notes::default() }).await;
    assert_matches!(&ended, Ok(Conclusion::Unresolved(_)), "{ended:?}");
    assert!(began.elapsed() < MINUTE && harbor.written() == 1, "{} requests, and an end after {:?}", harbor.written(), began.elapsed());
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
    assert_eq!((answer, harbor.written()), (want, written), "{settled:?}");
}

#[rstest]
#[case::accepted_without_effect(None, "the supplier has not confirmed the change of gigabytes and of iops")]
#[case::refused_read(Some(Answer { status: Some(StatusCode::SERVICE_UNAVAILABLE), after: Some(MINUTE), ..Answer::default() }), "Harbor failed to list the disks: the list was refused")]
#[tokio::test(start_paused = true)]
async fn a_wait_names_what_its_supplier_has_left_open(#[case] refused: Option<Answer>, #[case] want: &str) -> Outcome {
    let harbor = Harbor::new(Ownership::Writable, Idempotency::None, &[Some(Loss::Effect)]).refusing_reads(iter::repeat_n(refused, 60));
    let (reference, mut notes) = (harbor.hold(Some(OWNER)), Notes::default());
    let enlarge = Intent::<Disk>::Change { object: &reference, change: &LARGER, forced: None };
    let ended = timeout(WITHIN, Reconciliation::new(&harbor as &dyn Supplier<Disk>, enlarge, enlarge.order(NEXT)?, WITHIN).run(&mut notes)).await;
    assert!(ended.is_err(), "an order without an answer ended with {ended:?}");
    assert_eq!(notes.reasons.into_iter().dedup().collect_vec(), [want]);
    Ok(())
}

// --- [REFERENCES]

#[rstest]
#[case::with_a_wording_of_its_own(Provider::Google, "google")]
#[case::described_in_messages(Provider::S3Compatible, "s3-compatible")]
#[case::outside_this_library(HARBOR, "Harbor")]
fn a_reference_records_its_supplier_apart_from_the_wording_of_messages(#[case] provider: Provider, #[case] name: &str) {
    let scope = NativeScope { provider: provider.name(), location: Location::default() };
    assert_eq!((scope.provider.as_str(), scope.contains(provider, &Location::default()), scope.contains(Provider::Aws, &Location::default())), (name, true, false));
    assert_eq!(scope.supplier(), provider.to_string(), "messages keep their own wording");
}

#[rstest]
#[case::another_kind(|reference| ObjectReference { kind: "snapshot".into(), ..reference }, Refusal::Invalid(""))]
#[case::another_account(|reference| ObjectReference { account: Some("pier".to_owned()), ..reference }, Refusal::Invalid(""))]
#[case::another_provider(|reference| ObjectReference { scope: Some(NativeScope { provider: Provider::Aws.name(), location: Location::default() }), ..reference }, Refusal::Invalid(""))]
#[case::replaced_object(|reference: ObjectReference| ObjectReference { identity: Identity { immutable: "6".to_owned(), ..reference.identity }, ..reference }, Refusal::Replaced)]
#[case::another_owner(|reference| ObjectReference { owner: Some(NEXT), ..reference }, Refusal::Foreign)]
#[tokio::test]
async fn a_reference_to_something_else_changes_and_removes_nothing(#[case] edit: fn(ObjectReference) -> ObjectReference, #[case] want: Refusal) {
    let harbor = Harbor::new(Ownership::Writable, Idempotency::None, &[]);
    let reference = harbor.hold(Some(OWNER));
    let (disks, other) = (&harbor as &dyn Supplier<Disk>, edit(reference));
    let refused = [disks.change(&other, &LARGER, NEXT).await, disks.remove(&other, NEXT).await].map(|answer| answer.err().and_then(|error| error.refusal()).as_ref().map(discriminant));
    assert_eq!((refused, harbor.written()), ([Some(discriminant(&want)); 2], 0), "{other:?}");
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
    assert_eq!((adopted.map(drop).map_err(|error| error.refusal()), harbor.written()), (want, written));
}

// --- [LISTINGS]

#[rstest]
#[case::whole(Pier { rows: 3, collapsed: None, depth: Some(5) }, &[Ok(Some(5)); 3], Ok(Some(5)))]
#[case::shared_part_unread(Pier { rows: 3, collapsed: None, depth: None }, &[Ok(None), Ok(None), Ok(None), Err(ErrorKind::TimedOut)], Err(ErrorKind::TimedOut))]
#[case::one_row_incomplete(Pier { rows: 3, collapsed: Some(1), depth: Some(5) }, &[Ok(Some(5)), Ok(Some(5)), Err(ErrorKind::NotFound)], Err(ErrorKind::NotFound))]
#[case::nothing_listed(Pier { rows: 0, collapsed: None, depth: None }, &[], Err(ErrorKind::TimedOut))]
#[tokio::test]
async fn a_listing_keeps_every_row_that_can_be_read_where_a_lookup_fails(#[case] pier: Pier, #[case] listed: &[Result<Option<u32>, ErrorKind>], #[case] found: Result<Option<u32>, ErrorKind>) {
    let berths: &dyn Supplier<Berth> = &pier;
    let depth = |berth: Result<Observation<Berth>, ProviderError>| berth.map(|berth| berth.observed.0).map_err(|error| error.kind());
    assert_eq!(berths.discover().map(depth).collect::<Vec<_>>().await, listed);
    let looked = berths.read(Lookup::Id("1")).await;
    assert_eq!(looked.map(|berth| berth.and_then(|berth| berth.observed.0)).map_err(|error| error.kind()), found);
}
