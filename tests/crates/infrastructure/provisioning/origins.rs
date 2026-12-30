use core::{assert_matches, num::NonZero};

use rstest::rstest;
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use zirbana_accounts::{Idempotency, ObjectReference, Observation, Progress, Refusal};
use zirbana_faults::{Fault, SweepError, sweep};
use zirbana_provisioning::errors::{self, AbandonedObject, ChangeError, Failure};
use zirbana_provisioning::execution::{Execution, Run, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_provisioning::supplier::Origin;
use zirbana_state::{Claim, Scope};
use zirbana_state_tests::{Memory, holder, over};

use crate::servers::{Server, Servers, Update};
use crate::{TestError, TestResources, change, claim_state};

// --- [TYPES] ---------------------------------------------------------------------------

type Machines = TestResources<String, Declared, (), Acquired>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Declared {
    Create,
    CreateThenResize,
    ReplaceThenResize,
    AdoptThenResize(String),
    Removed,
    Adopt(String),
    Existing(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Acquired(Option<ObjectReference>);

impl<'outputs> TryFrom<&'outputs Acquired> for &'outputs ObjectReference {
    type Error = ();

    fn try_from(Acquired(object): &'outputs Acquired) -> Result<Self, ()> { object.as_ref().ok_or(()) }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn address() -> String { "server".to_owned() }

fn adopt(id: &str) -> Declared { Declared::Adopt(id.to_owned()) }

fn existing(id: &str) -> Declared { Declared::Existing(id.to_owned()) }

async fn apply(claim: &Claim<String, Record<Machines>>, servers: &Servers, declared: Declared) -> Result<ObjectReference, TestError> {
    let basis = claim.state().get(&address()).and_then(Record::basis);
    let action = if declared == Declared::Removed { Action::Remove } else { Action::Update };
    let graph = Graph::new([Change { basis, ..change(address(), action, declared) }], claim.state().iter())?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(claim), .. };
    let execution = graph.execute(&run, async |step| {
        let (declared, held) = (&step.change.work, step.current().and_then(|outputs| outputs.values.0.clone()));
        let (origin, current) = match declared {
            Declared::Create | Declared::CreateThenResize => (Origin::Create, held),
            Declared::ReplaceThenResize => (Origin::Create, None),
            Declared::Adopt(id) => (Origin::Adopt { id, owner: None }, held.filter(|held| held.identity.id == *id)),
            Declared::AdoptThenResize(id) => (Origin::Adopt { id, owner: None }, None),
            Declared::Existing(id) => (Origin::Existing(id), None),
            Declared::Removed => {
                step.remove(servers, &held.ok_or(TestError::Fixture)?).await?;
                return Ok(Outputs::default());
            }
        };
        let (object, _) = step.obtain(servers, origin, current, async |step| Ok(step.create(servers, 1).await?)).await?;
        if matches!(declared, Declared::CreateThenResize | Declared::ReplaceThenResize | Declared::AdoptThenResize(_)) {
            step.change(servers, &object, Update::Resize(2), None).await?;
        }
        Ok(Outputs::new(Acquired(Some(object))))
    });
    let Execution { mut completed, mut unfinished } = execution.await;
    match (completed.remove(&address()), unfinished.remove(&address())) {
        (Some(Outputs { values: Acquired(Some(object)), .. }), _) => Ok(object),
        (_, Some(Unfinished::Pending(failure) | Unfinished::Failed(failure))) => Err(failure),
        (Some(_) | None, _) => Err(TestError::Fixture),
    }
}

async fn after_failure(claim: &Claim<String, Record<Machines>>, servers: &Servers) {
    servers.set_outcome(Progress::Failed { reason: "no capacity".to_owned() }, true);
    drop(apply(claim, servers, Declared::Create).await);
    servers.set_outcome(Progress::Finished, true);
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nothing_recorded(async |_: &_, _: &_| (), Declared::Create, "object-1", true)]
#[case::server_whose_change_was_refused(async |claim: &_, servers: &_| drop(apply(claim, servers, Declared::CreateThenResize).await), Declared::Create, "object-1", true)]
#[case::created_server_kept(async |claim: &_, servers: &_| drop(apply(claim, servers, Declared::Create).await), Declared::Create, "object-1", true)]
#[case::created_server_released(async |claim: &_, servers: &_| drop(apply(claim, servers, Declared::Create).await), existing("object-1"), "object-1", false)]
#[case::failed_server_adopted(async |claim: &_, servers: &_| after_failure(claim, servers).await, adopt("object-1"), "object-1", true)]
#[case::failed_server_released(async |claim: &_, servers: &_| after_failure(claim, servers).await, existing("object-1"), "object-1", false)]
#[case::foreign_server_adopted(async |_: &_, servers: &Servers| drop(servers.insert(Server::new(1), None)), adopt("object-1"), "object-1", true)]
#[case::foreign_server_read(async |_: &_, servers: &Servers| drop(servers.insert(Server::new(1), None)), existing("object-1"), "object-1", false)]
#[tokio::test(start_paused = true)]
async fn the_declared_origin_decides_which_server_a_step_holds_and_whether_it_carries_the_mark(
    #[case] earlier: impl AsyncFn(&Claim<String, Record<Machines>>, &Servers),
    #[case] declared: Declared,
    #[case] id: &str,
    #[case] is_managed: bool,
) -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Idempotency::None));
    earlier(&claim, &servers).await;
    let object = apply(&claim, &servers, declared).await?;
    let marks = servers.objects().iter().map(|found| (found.identity.id.clone(), found.owner.as_ref().and_then(|_| found.owning_request()).filter(|owner| !owner.is_nil()))).collect::<Vec<_>>();
    assert_eq!((object.identity.id.as_str(), object.owner.is_some()), (id, is_managed));
    assert_eq!(marks, [(id.to_owned(), object.owner)]);
    Ok(claim.release().await?)
}

#[rstest]
#[case::order_again(Declared::Create)]
#[case::read_another(existing("object-2"))]
#[case::adopt_another(adopt("object-2"))]
#[tokio::test(start_paused = true)]
async fn a_failed_server_stops_a_declaration_that_does_not_name_it(#[case] declared: Declared) -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Idempotency::None));
    after_failure(&claim, &servers).await;
    servers.insert(Server::new(1), None);
    let request = claim.state().get(&address()).and_then(|record| Some(record.abandoned.first()?.id)).ok_or(TestError::Fixture)?;
    let before = servers.objects();
    let refusal = apply(&claim, &servers, declared).await.err();
    let left = AbandonedObject { request, id: "object-1".to_owned(), failure: Some("no capacity".to_owned()) };
    assert_matches!(&refusal, Some(TestError::Supplier(Failure::Change(ChangeError { fault: errors::Fault::Abandoned(objects), .. }))) if *objects == [left], "{refusal:?}");
    assert_eq!(servers.objects(), before);
    Ok(claim.release().await?)
}

#[rstest]
#[case::of_the_first_order(&[Declared::CreateThenResize], "object-1")]
#[case::of_an_order_beside_a_server_that_left(&[Declared::Create, Declared::ReplaceThenResize, Declared::Removed], "object-2")]
#[tokio::test(start_paused = true)]
async fn a_server_taken_from_a_refused_request_belongs_to_the_next_one_alone(#[case] earlier: &[Declared], #[case] id: &str, #[values(true, false)] is_refused_again: bool) -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Idempotency::None));
    for declared in earlier.iter().cloned().chain(is_refused_again.then_some(Declared::CreateThenResize)) {
        drop(apply(&claim, &servers, declared).await);
    }
    let left = |claim: &Claim<String, Record<Machines>>| claim.state().get(&address()).map(|record| (record.current.is_some(), record.abandoned.len()));
    assert_eq!(left(&claim), Some((false, 1)), "a refused request holds nothing, and its server stays known");
    let taken = apply(&claim, &servers, Declared::Create).await?;
    assert_eq!((taken.identity.id.as_str(), left(&claim)), (id, Some((true, 0))));
    let kept = [apply(&claim, &servers, Declared::Create).await?, apply(&claim, &servers, Declared::Create).await?];
    assert_eq!((kept, servers.objects().len()), ([taken.clone(), taken], 1), "nothing holds up the changes after it");
    Ok(claim.release().await?)
}

#[tokio::test(start_paused = true)]
async fn a_server_whose_adoption_was_refused_is_not_taken_for_an_order() -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Idempotency::None));
    let held = servers.insert(Server::new(1), None);
    drop(apply(&claim, &servers, Declared::AdoptThenResize(held.identity.id.clone())).await);
    let refusal = apply(&claim, &servers, Declared::Create).await.err();
    assert_matches!(&refusal, Some(TestError::Supplier(Failure::Change(ChangeError { fault: errors::Fault::Abandoned(objects), .. }))) if objects.len() == 1, "{refusal:?}");
    let adopted = apply(&claim, &servers, adopt(&held.identity.id)).await?;
    assert_eq!((adopted.identity, claim.state().get(&address()).map(|record| record.abandoned.len())), (held.identity, Some(0)));
    Ok(claim.release().await?)
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_refused_adoption_of_the_server_a_resource_holds_leaves_nothing(#[values(Declared::Create, adopt("object-1"))] declared: Declared) -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Idempotency::None).unmarked());
    let held = apply(&claim, &servers, Declared::Create).await?;
    drop(apply(&claim, &servers, Declared::AdoptThenResize(held.identity.id.clone())).await);
    let left = || claim.state().get(&address()).map(|record| (record.current.is_some(), record.abandoned.len()));
    assert_eq!(left(), Some((true, 1)));
    let kept = [apply(&claim, &servers, declared).await?, apply(&claim, &servers, Declared::Create).await?];
    assert_eq!((kept, left(), servers.objects().len()), ([held.clone(), held], Some((true, 0)), 1));
    Ok(claim.release().await?)
}

#[tokio::test]
async fn a_declared_server_that_is_gone_is_refused() -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Idempotency::None));
    let refusal = apply(&claim, &servers, existing("object-1")).await.err();
    assert_matches!(&refusal, Some(TestError::Supplier(Failure::Effect(error))) if error.refusal() == Some(Refusal::Absent), "{refusal:?}");
    Ok(claim.release().await?)
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_release_cut_off_at_any_call_ends_with_the_next_run(
    #[values(true, false)] has_failed: bool,
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<TestError>> {
    sweep(fault, 1, async |point| {
        let (memory, servers) = (Memory::default(), Servers::new(Idempotency::None));
        let environment = over(memory.clone());
        let claim = environment.claim(Scope::everything(), &holder("ann")).await?;
        if has_failed {
            after_failure(&claim, &servers).await;
        } else {
            apply(&claim, &servers, Declared::Create).await?;
        }
        claim.release().await?;
        let interrupted = async { apply(&over(memory.behind(point)).claim(Scope::everything(), &holder("ann")).await?, &servers.behind(point), existing("object-1")).await };
        drop(point.run(interrupted).await);
        sleep(environment.lease * 2).await;
        let claim = environment.claim(Scope::everything(), &holder("ann")).await?;
        let object = apply(&claim, &servers, existing("object-1")).await?;
        let marked = servers.objects().iter().filter_map(Observation::owning_request).filter(|owner| !owner.is_nil()).count();
        assert_eq!((object.identity.id.as_str(), object.owner, marked), ("object-1", None, 0), "{point}");
        Ok(())
    })
    .await
    .map(drop)
}
