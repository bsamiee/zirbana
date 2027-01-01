use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, iter, mem::discriminant, ops::Range, time::Duration};
use std::collections::VecDeque;
use std::sync::nonpoison::Mutex;

use async_trait::async_trait;
use futures::{StreamExt, stream};
use itertools::iproduct;
use jiff::Timestamp;
use rstest::rstest;
use serde::Serialize;
use serde_json::{Value, json};
use strum::VariantArray;
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;
use zirbana_accounts::{
    Answer, Comparison, Conclusion, Condition, Difference, Discovery, Evidence, Guarantees, Idempotency, Identity, Intent, Journal, Location, Lookup, NativeScope, ObjectReference, Observation,
    Operation, Order, Owner, Ownership, Provider, ProviderError, Refusal, Resource, Scope, Status, Submission, Supplier,
};
use zirbana_accounts_tests::Outcome;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESOURCES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
struct Disk {
    gigabytes: u32,
    iops: u32,
}

impl Resource for Disk {
    type Request<'input> = &'input str;
    type Change<'input> = Self;

    const KIND: &'static str = "disk";

    fn completion<'input>(_: &Self::Request<'input>) -> Option<Self::Change<'input>> { Some(LARGER) }

    fn compare(found: &Observation<Self>, change: &Self, (): ()) -> Comparison {
        let fields = [("gigabytes", change.gigabytes, found.observed.gigabytes), ("iops", change.iops, found.observed.iops)];
        let differences = fields.into_iter().filter(|(_, desired, observed)| desired != observed).map(|(field, desired, observed)| Difference::new(field, desired, observed));
        Comparison { differences: differences.collect(), ..Comparison::default() }
    }
}

// --- [SUPPLIERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, VariantArray)]
enum Loss {
    Nothing,
    Request,
    Reply,
    Refusal,
    Repeated,
    Effect,
}

#[derive(Debug)]
struct Harbor {
    guarantees: Guarantees,
    losses: Mutex<VecDeque<Loss>>,
    refused_reads: Mutex<VecDeque<Option<Answer>>>,
    objects: Mutex<Vec<Observation<Disk>>>,
    written: AtomicUsize,
    shown: Instant,
}

impl Harbor {
    fn new(guarantees: Guarantees, losses: impl IntoIterator<Item = Loss>) -> Self {
        Self { guarantees, losses: Mutex::new(losses.into_iter().collect()), refused_reads: Mutex::default(), objects: Mutex::default(), written: AtomicUsize::new(0), shown: Instant::now() }
    }

    fn refusing_reads(self, answers: impl IntoIterator<Item = Option<Answer>>) -> Self {
        self.refused_reads.lock().extend(answers);
        self
    }

    fn label(&self, owner: Uuid) -> Option<Owner> { (self.guarantees.ownership != Ownership::Unrecorded).then_some(Owner::Request(owner)) }
    fn written(&self) -> usize { self.written.load(Ordering::Relaxed) }
    fn disks(&self) -> &dyn Supplier<Disk> { self }

    fn hold(&self, owner: Option<Uuid>) -> ObjectReference {
        let found = Observation::new("data", "7", owner.and_then(|owner| self.label(owner)), Condition::Ready, ORDERED);
        let reference = ObjectReference::new::<Disk>(found.identity.clone(), owner);
        self.objects.lock().push(found);
        reference
    }

    async fn follow(&self, intent: Intent<'_, '_, Disk>, mut order: Order, evidence: Option<Evidence<'_>>, notes: &mut Notes) -> Result<Conclusion<Disk>, ()> {
        self.disks().reconcile(intent, &mut order, evidence, notes).await
    }

    fn write(&self, effect: impl FnOnce(&mut Vec<Observation<Disk>>)) -> Result<(), ProviderError> {
        self.written.fetch_add(1, Ordering::Relaxed);
        let loss = self.losses.lock().pop_front().unwrap_or(Loss::Nothing);
        if matches!(loss, Loss::Nothing | Loss::Reply | Loss::Repeated) {
            effect(&mut self.objects.lock());
        }
        match loss {
            Loss::Nothing | Loss::Effect => Ok(()),
            Loss::Request | Loss::Reply => Err(ProviderError::TimedOut.unconfirmed()),
            Loss::Refusal | Loss::Repeated => Err(HARBOR.refuse("the disk", Refusal::State("no capacity"))),
        }
    }

    fn edit(&self, found: &Observation<Disk>, change: impl FnMut(&mut Observation<Disk>)) -> Result<Operation, ProviderError> {
        self.write(|objects| objects.iter_mut().filter(|object| object.identity == found.identity).for_each(change)).map(Operation::from)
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
            None if Instant::now() < self.shown => stream::empty().boxed(),
            None => stream::iter(self.objects.lock().clone()).map(Ok).boxed(),
        }
    }

    fn check(&self, name: &&str) -> Result<(), ProviderError> { (!name.is_empty()).ok_or_else(|| HARBOR.refuse("the disk", UNNAMED)) }

    async fn find_order(&self, name: &&str, owner: Uuid) -> Result<Option<Observation<Disk>>, ProviderError> {
        self.find(if self.label(owner).is_some() { Lookup::Owner(owner) } else { Lookup::Id(name) }).await
    }

    async fn create(&self, name: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        self.write(|objects| objects.push(Observation::new(name, objects.len().to_string(), self.label(owner), Condition::Ready, ORDERED))).map(|()| Submission::new(name, ()))
    }

    async fn mark(&self, found: &Observation<Disk>, owner: Uuid) -> Result<Operation, ProviderError> { self.edit(found, |object| object.owner = Some(Owner::Request(owner))) }

    async fn apply(&self, found: &Observation<Disk>, change: &<Disk as Resource>::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        self.edit(found, |object| match &mut object.observed {
            Disk { gigabytes, .. } if *gigabytes != change.gigabytes => *gigabytes = change.gigabytes,
            Disk { iops, .. } => *iops = change.iops,
        })
    }

    async fn delete(&self, found: &Observation<Disk>, _: Uuid) -> Result<Operation, ProviderError> {
        self.write(|objects| objects.retain(|object| object.identity != found.identity)).map(Operation::from)
    }
}

// --- [JOURNALS]

#[derive(Default)]
struct Notes {
    saved: Value,
    reasons: Vec<String>,
    is_closed: bool,
    saving: Duration,
}

impl Journal<Disk> for Notes {
    type Error = ();

    async fn save(&mut self, order: &Order) -> Result<(), ()> {
        self.saved = serde_json::to_value(order).map_err(drop)?;
        Ok(())
    }

    async fn intend(&mut self, order: &Order, _: Option<&Observation<Disk>>) -> Result<(), ()> {
        sleep(self.saving).await;
        self.save(order).await
    }

    async fn sleep(&mut self, pause: Duration, reason: &str) -> Result<(), ()> {
        (!self.is_closed).ok_or(())?;
        self.reasons.push(reason.to_owned());
        sleep(pause).await;
        Ok(())
    }
}

// --- [VALUES] --------------------------------------------------------------------------

const HARBOR: Provider = Provider::Other("Harbor");
const UNNAMED: Refusal = Refusal::Unsupported("nothing goes by that name");
const OWNER: Uuid = Uuid::from_u128(7);
const NEXT: Uuid = Uuid::from_u128(8);
const WITHIN: Duration = Duration::from_mins(30);
const HOUR: Duration = Duration::from_hours(1);
const MINUTE: Duration = Duration::from_mins(1);
const ORDERED: Disk = Disk { gigabytes: 10, iops: 3_000 };
const LARGER: Disk = Disk { gigabytes: 20, iops: 6_000 };

// --- [OPERATIONS] ----------------------------------------------------------------------

fn outcome(Guarantees { ownership, idempotency }: Guarantees, is_held: bool, sent: Option<Duration>, losses: [Loss; 2]) -> Result<usize, (bool, usize)> {
    let is_repeatable = match idempotency {
        Idempotency::Token { valid } => sent.unwrap_or_default() < valid,
        Idempotency::Name => true,
        Idempotency::None => false,
    };
    (is_repeatable || sent.is_none()).ok_or((false, 0))?;
    let mut writes = iter::zip(losses.into_iter().chain(iter::repeat(Loss::Nothing)), 1..);
    (u32::from(is_held)..3).try_fold(0, |_, part| {
        let is_last = |loss: &Loss| match loss {
            Loss::Request => part == 0 && !is_repeatable,
            Loss::Effect => part == 0,
            Loss::Nothing | Loss::Reply | Loss::Refusal | Loss::Repeated => true,
        };
        let (loss, written) = writes.find(|(loss, _)| is_last(loss)).unwrap_or((Loss::Nothing, 0));
        let is_shown = match loss {
            Loss::Nothing => true,
            Loss::Reply | Loss::Repeated => part > 0 || ownership != Ownership::Unrecorded,
            Loss::Request | Loss::Refusal | Loss::Effect => false,
        };
        is_shown.then_some(written).ok_or((loss == Loss::Refusal && written == 1 && sent.is_none(), written))
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ORDERS]

#[rstest]
#[tokio::test(start_paused = true)]
async fn whatever_is_lost_an_object_is_bought_once_and_the_next_run_finishes_its_changes(
    #[values(Ownership::Writable, Ownership::ReadOnly, Ownership::Unrecorded)] ownership: Ownership,
    #[values(Idempotency::Token { valid: HOUR }, Idempotency::Name, Idempotency::None)] idempotency: Idempotency,
) {
    let guarantees = Guarantees { ownership, idempotency };
    let histories = iproduct!([(true, None), (false, None), (false, Some(HOUR / 2)), (false, Some(HOUR))], Loss::VARIANTS, Loss::VARIANTS);
    for ((is_held, sent), &first, &second) in histories {
        let (harbor, history) = (Harbor::new(guarantees, [first, second]), format!("held: {is_held}, sent before: {sent:?}, {first:?}, {second:?}"));
        let (disks, held) = (harbor.disks(), is_held.then(|| harbor.hold(Some(OWNER))));
        let run = async |earlier: Option<Duration>| match &held {
            Some(held) => disks.change(held, &LARGER, NEXT, WITHIN).await,
            None => disks.order(&"data", OWNER, earlier, WITHIN).await.map(|(held, found)| {
                assert_eq!((held.owner, held.account.as_deref()), (Some(OWNER), Some("dock")), "what the next run finds the object by");
                found
            }),
        };
        let ended = run(sent).await;
        let answer = ended.as_ref().map(|_| harbor.written()).map_err(|error| (error.is_rejected(), harbor.written()));
        assert_eq!(answer, outcome(guarantees, is_held, sent, [first, second]), "{history}: {ended:?}");
        let is_known = is_held || ownership != Ownership::Unrecorded || harbor.objects.lock().is_empty();
        harbor.losses.lock().clear();
        let finished = run(None).await;
        assert_eq!((finished.as_ref().ok().map(|found| found.observed), harbor.objects.lock().len()), (is_known.then_some(LARGER), 1), "{history}, then {finished:?}");
    }
}

#[rstest]
#[case::which_asks_for_a_minute("data", &[MINUTE, MINUTE], Ok(()), MINUTE..WITHIN)]
#[case::which_asks_for_longer_than_the_order_may_take("data", &[MINUTE, HOUR], Err((None, true)), MINUTE..WITHIN)]
#[case::which_asks_for_no_time("data", &[Duration::ZERO; 2], Ok(()), Duration::from_secs(1)..MINUTE)]
#[case::which_cannot_take_it("", &[], Err((Some(UNNAMED), true)), Duration::ZERO..MINUTE)]
#[tokio::test(start_paused = true)]
async fn an_order_goes_out_once_its_supplier_can_be_read(#[case] name: &str, #[case] pauses: &[Duration], #[case] want: Result<(), (Option<Refusal>, bool)>, #[case] waited: Range<Duration>) {
    let throttled = pauses.iter().map(|after| Some(Answer { status: Status::Throttled, after: Some(*after), .. }));
    let (harbor, began) = (Harbor::new(Guarantees { .. }, []).refusing_reads(throttled), Instant::now());
    let ordered = harbor.disks().order(&name, OWNER, None, WITHIN).await;
    let bought = harbor.objects.lock().len();
    assert_eq!((ordered.as_ref().map(drop).map_err(|error| (error.refusal(), error.is_rejected())), bought), (want, usize::from(want.is_ok())), "{ordered:?}");
    assert!(waited.contains(&began.elapsed()), "after {:?}", began.elapsed());
}

// --- [JOURNALS]

#[rstest]
#[case::which_bought_nothing(Loss::Refusal, Duration::ZERO, 2)]
#[case::which_a_client_below_sent_twice(Loss::Repeated, Duration::ZERO, 1)]
#[case::whose_disk_shows_late(Loss::Repeated, MINUTE, 1)]
#[tokio::test(start_paused = true)]
async fn an_order_refused_out_of_sight_is_looked_for_before_it_goes_out_again(#[case] loss: Loss, #[case] lag: Duration, #[case] written: usize) -> Outcome {
    let unread = Answer { .. };
    let harbor = Harbor { shown: Instant::now() + lag, ..Harbor::new(Guarantees { .. }, [loss]).refusing_reads([None, Some(unread), Some(unread)]) };
    let (create, mut notes) = (Intent::<Disk>::Create(&"data"), Notes::default());
    let refused = harbor.follow(create, create.order(OWNER)?, None, &mut notes).await;
    assert_matches!(&refused, Ok(Conclusion::Unread(error)) if error.refusal() == Some(Refusal::State("no capacity")) && !error.is_rejected(), "{refused:?}");
    let saved = HARBOR.decode::<Order>(&notes.saved)?;
    let unseen = harbor.follow(create, saved.clone(), None, &mut notes).await;
    assert_matches!(&unseen, Ok(Conclusion::Unread(error)) if !error.is_rejected(), "{unseen:?}");
    let settled = harbor.follow(create, saved.clone(), Some(Evidence::Unknown), &mut notes).await;
    assert_eq!((matches!(&settled, Ok(Conclusion::Refused(_))), harbor.written()), (written == 2, 1), "{settled:?}");
    let ended = harbor.follow(create, saved, None, &mut notes).await;
    assert_matches!(&ended, Ok(Conclusion::Settled(Some(_))), "{ended:?}");
    assert_eq!((harbor.objects.lock().len(), harbor.written()), (1, written));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_order_whose_token_ends_while_it_is_saved_waits_for_no_answer() -> Outcome {
    const LEFT: Duration = Duration::from_millis(100);
    let harbor = Harbor::new(Guarantees { idempotency: Idempotency::Token { valid: HOUR }, .. }, [Loss::Request]);
    let (create, mut notes) = (Intent::<Disk>::Create(&"data"), Notes { is_closed: true, ..Notes::default() });
    assert_matches!(harbor.follow(create, create.order(OWNER)?, None, &mut notes).await, Err(()));
    notes.saved["stage"]["sent"]["at"] = json!(Timestamp::now() - HOUR.saturating_sub(LEFT));
    let began = Instant::now();
    let ended = harbor.follow(create, HARBOR.decode::<Order>(&notes.saved)?, None, &mut Notes { saving: LEFT, ..Notes::default() }).await;
    assert_matches!(&ended, Ok(Conclusion::Unresolved(_)), "{ended:?}");
    assert!(began.elapsed() < MINUTE && harbor.written() == 1, "{} requests, and an end after {:?}", harbor.written(), began.elapsed());
    Ok(())
}

#[rstest]
#[case::accepted_without_effect(None, &["gigabytes", "iops"])]
#[case::refused_read(Some(Answer { after: Some(MINUTE), .. }), &["the list was refused"])]
#[tokio::test(start_paused = true)]
async fn an_order_waits_for_its_effect_and_says_what_is_missing(#[case] refused: Option<Answer>, #[case] missing: &[&str]) -> Outcome {
    let harbor = Harbor::new(Guarantees { .. }, [Loss::Effect; 60]).refusing_reads(iter::repeat_n(refused, 60));
    let (reference, mut notes) = (harbor.hold(Some(OWNER)), Notes::default());
    let enlarge = Intent::<Disk>::Change { object: &reference, change: &LARGER, forced: None };
    let ended = timeout(WITHIN, harbor.follow(enlarge, enlarge.order(NEXT)?, None, &mut notes)).await;
    assert!(ended.is_err(), "an order without an effect ended with {ended:?}");
    assert!(!notes.reasons.is_empty() && notes.reasons.iter().all(|reason| missing.iter().all(|part| reason.contains(part))), "{:?}", notes.reasons);
    Ok(())
}

// --- [REFERENCES]

#[rstest]
#[case::another_kind(|reference| ObjectReference { kind: "snapshot".into(), ..reference }, Refusal::Invalid(""))]
#[case::another_account(|reference| ObjectReference { account: Some("pier".to_owned()), ..reference }, Refusal::Invalid(""))]
#[case::another_provider(|reference| ObjectReference { scope: Some(NativeScope { provider: Provider::Aws.name(), location: Location { .. } }), ..reference }, Refusal::Invalid(""))]
#[case::replaced_object(|reference: ObjectReference| ObjectReference { identity: Identity { immutable: "6".to_owned(), ..reference.identity }, ..reference }, Refusal::Replaced)]
#[case::another_owner(|reference| ObjectReference { owner: Some(NEXT), ..reference }, Refusal::Foreign)]
#[case::an_owner_nobody_recorded(|reference| ObjectReference { owner: None, ..reference }, Refusal::Invalid(""))]
#[tokio::test]
async fn a_reference_to_something_else_changes_and_removes_nothing(#[case] edit: fn(ObjectReference) -> ObjectReference, #[case] want: Refusal) {
    let harbor = Harbor::new(Guarantees { .. }, []);
    let (disks, other) = (harbor.disks(), edit(harbor.hold(Some(OWNER))));
    let refused = [disks.change(&other, &LARGER, NEXT, WITHIN).await.err(), disks.remove(&other, NEXT, WITHIN).await.err()];
    let refused = refused.map(|error| error.and_then(|error| error.refusal()).as_ref().map(discriminant));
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
) -> Outcome {
    let harbor = Harbor::new(Guarantees { ownership, .. }, []);
    let found = harbor.disks().require(&harbor.hold(owner)).await?;
    let adopted = harbor.disks().adopt(&found, NEXT, lost, WITHIN).await;
    let holder = adopted.as_ref().map(|(object, _)| object.owner).map_err(ProviderError::refusal);
    assert_eq!((holder, harbor.written()), (want.map(|()| Some(NEXT)), written), "{adopted:?}");
    Ok(())
}
