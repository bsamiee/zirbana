use core::{error::Error, time::Duration};

use futures::FutureExt;
use proptest::collection::vec;
use proptest::option;
use proptest::prelude::{Strategy, prop_assert_eq};
use proptest::property_test;
use proptest::sample::select;
use rstest::rstest;
use tokio::time::sleep;
use zirbana_accounts::{Guarantees, Idempotency, Ownership};
use zirbana_faults::{Fault, Schedule, SweepError, block_on_paused, sweep};
use zirbana_provisioning::execution::Finding;
use zirbana_provisioning::graph::{Change, Conflict};
use zirbana_provisioning::record::{Record, Request};
use zirbana_provisioning::resources::Resources;
use zirbana_provisioning::supplier::Origin;
use zirbana_state::{Scope, StateFailure};

use crate::procedures::{Command, Replacement};
use crate::servers::{Answer, NO_CAPACITY, Server, Servers};
use crate::site::{CREATE, Call, HOUR, MINUTE, Machines, Outcome, Signal, Site, Work, address};

// --- [VALUES] --------------------------------------------------------------------------

const INTERRUPTIONS: [(Fault, Option<Signal>); 7] = [
    (Fault::LostRequest, None),
    (Fault::LostReply, None),
    (Fault::CrashBefore, None),
    (Fault::CrashAfter, None),
    (Fault::DelayedRequest, Some(Signal::Stop)),
    (Fault::DelayedRequest, Some(Signal::Drain)),
    (Fault::DelayedRequest, Some(Signal::TakeOver)),
];

const GUARANTEES: [Guarantees; 3] = [Guarantees { idempotency: Idempotency::Name, .. }, Guarantees { .. }, Guarantees { ownership: Ownership::Unrecorded, .. }];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Attempt {
    work: Work,
    answers: Vec<Answer>,
    interruption: Option<((Fault, Option<Signal>), usize)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_in_order(commands: &[Command]) -> bool {
    const FORWARD: [Command; 5] = [Command::Ordering, Command::Reviewing, Command::Stopping, Command::Switching, Command::Removing];
    commands.split_inclusive(|command| *command == Command::Restoring).all(|attempt| {
        let mut passed = attempt.to_vec();
        passed.dedup();
        match passed.as_slice() {
            [forward @ .., Command::Restoring] => FORWARD[..3].starts_with(forward),
            forward => FORWARD.starts_with(forward),
        }
    })
}

async fn redeclared(guarantees: Guarantees, attempts: Vec<Attempt>) -> Result<(Outcome, Result<Vec<Server>, Record<Machines>>), StateFailure> {
    let site = Site { patience: Some(Duration::ZERO), ..Site::new(guarantees) };
    for Attempt { work, answers, interruption } in attempts {
        site.servers.answer(answers);
        let change = site.change(work).await?;
        match interruption {
            Some(((fault, signal), call)) => _ = site.interrupted(&change, signal, &fault.at(call)).await?,
            None => drop(site.perform(&change).await?),
        }
        assert_eq!(site.unrecorded(&site.record().await?), [], "servers without a record after {change:?}");
    }
    site.servers.answer([]);
    for _ in 0..8 {
        let record = site.record().await?;
        let Some(open) = record.open() else { break };
        site.finish(&open.resumed(address())).await?;
        sleep(HOUR).await;
    }
    Ok((site.apply(declared(9)).await?, site.settled().await?))
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn declared(size: u32) -> Work { [Call::Clear, CREATE, Call::Resize(size)].into() }

fn attempts() -> impl Strategy<Value = Attempt> {
    let works = vec![declared(1), declared(2), declared(3), Replacement { size: 2, .. }.into(), Replacement { size: 3, .. }.into(), [Call::Remove].into()];
    let answers = vec![
        Answer::Done,
        Answer::Done,
        Answer::After(MINUTE),
        Answer::Refused,
        Answer::Failed,
        Answer::Ignored,
        Answer::Expired,
        Answer::Awaiting(HOUR),
        Answer::Vanishing(MINUTE),
        Answer::Vanishing(MINUTE / 60),
    ];
    let interruptions = option::of((select(INTERRUPTIONS.to_vec()), 0_usize..50));
    (select(works), vec(select(answers), 0..6), interruptions).prop_map(|(work, answers, interruption)| Attempt { work, answers, interruption })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_creation_that_takes_its_time(vec![], |servers: &Servers| servers.answer([Answer::After(MINUTE); 2]), [CREATE, Call::Resize(2)].into(), Ok(vec![Server { size: 2, .. }]))]
#[case::two_creations(vec![], |_: &Servers| (), [Call::Clear, Call::Create(1), Call::Create(2)].into(), Ok(vec![Server { size: 1, .. }, Server { size: 2, .. }]))]
#[case::a_change(vec![[CREATE].into()], |_: &Servers| (), [Call::Resize(2)].into(), Ok(vec![Server { size: 2, .. }]))]
#[case::a_change_of_a_stopped_server(vec![[CREATE, Call::Stop].into()], |_: &Servers| (), [Call::Resize(2)].into(), Ok(vec![Server { size: 2, .. }]))]
#[case::a_change_that_has_to_force_its_stop(vec![[CREATE].into()], |servers: &Servers| {
        servers.alter(|server| server.observed.has_agent = false);
        servers.answer([Answer::Refused]);
    }, [Call::Resize(2)].into(), Ok(vec![Server { size: 2, has_agent: false, .. }]))]
#[case::a_change_beyond_the_limit(vec![[CREATE].into()], |servers: &Servers| servers.limit(1), [Call::Resize(2)].into(), Err(vec![Server { size: 1, .. }]))]
#[case::a_removal(vec![[CREATE].into()], |_: &Servers| (), [Call::Remove].into(), Ok(vec![]))]
#[case::a_release(vec![[CREATE].into()], |_: &Servers| (), [Call::Obtain(Origin::Existing("object-1".to_owned()))].into(), Ok(vec![Server { size: 1, .. }]))]
#[case::a_replacement_after_a_broken_offer(vec![[CREATE].into()], |servers: &Servers| servers.answer([Answer::Failed]), Replacement { size: 2, offers: 3, .. }.into(),
    Ok(vec![Server { size: 2, .. }]))]
#[case::a_replacement_without_an_offer(vec![[CREATE].into()], |servers: &Servers| servers.limit(0), Replacement { size: 2, .. }.into(), Err(vec![Server { size: 1, .. }]))]
#[case::a_replacement_beyond_the_limit(vec![[CREATE].into()], |servers: &Servers| servers.limit(1), Replacement { size: 2, .. }.into(), Err(vec![Server { size: 1, .. }]))]
#[tokio::test(start_paused = true)]
async fn an_interrupted_change_ends_like_a_whole_one(
    #[case] earlier: Vec<Work>,
    #[case] prepared: fn(&Servers),
    #[case] work: Work,
    #[case] expected: Result<Vec<Server>, Vec<Server>>,
    #[values(Guarantees { idempotency: Idempotency::Name, .. }, Guarantees { .. }, Guarantees { ownership: Ownership::Unrecorded, .. })] guarantees: Guarantees,
) -> Result<(), Box<dyn Error>> {
    let prepare = async || {
        let site = Site::with(guarantees, earlier.clone()).await?;
        prepared(&site.servers);
        let change = site.change(work.clone()).await?;
        Ok::<_, StateFailure>((site, change))
    };
    let (whole, change) = prepare().await?;
    whole.perform(&change).await?;
    for (fault, signal) in INTERRUPTIONS {
        let sweeping = sweep(fault, 1, async |point| {
            let (site, change) = prepare().await?;
            let (later, begun) = (site.interrupted(&change, signal, point).await?, site.record().await?);
            let is_refused = begun.last().is_some_and(|request| request.rejection().is_some());
            assert!(later == 0 || signal == Some(Signal::Drain) && is_refused, "{point}: {later} orders after {signal:?}");
            assert_eq!(site.unrecorded(&begun), [], "{point}: servers without a record after {signal:?}");
            let (_, finding) = site.finish(&change).await?;
            let is_unanswered = guarantees.idempotency == Idempotency::None && !matches!(signal, Some(Signal::Stop | Signal::Drain));
            assert!(finding.is_none() || is_unanswered, "{point}, {signal:?}: an operator had to say {finding:?}");
            let record = site.record().await?;
            let is_undone = record.last().and_then(Request::rejection).is_some_and(|reason| reason.contains(NO_CAPACITY));
            let ended = site.settled().await?.map(|servers| if is_undone { Err(servers) } else { Ok(servers) });
            assert_eq!(ended, Ok(expected.clone()), "{point}, {signal:?}");
            let (commands, route) = (site.commands.lock().clone(), site.route.lock().clone());
            assert!(is_in_order(&commands), "{point}, {signal:?}: {commands:?}");
            assert!(route.is_none() || route == record.outputs().and_then(Machines::supplied), "{point}, {signal:?}: visitors go to {route:?}");
            if !is_undone {
                assert!(!is_refused || matches!(fault, Fault::LostRequest | Fault::LostReply), "{point}, {signal:?}: a change that nothing refused was undone");
                let id = |record: &Record<Machines>| record.last().map(|request| request.id);
                assert!(id(&begun) != id(&record) || site.servers.history() == whole.servers.history(), "{point}, {signal:?}: {:?}", site.servers.history());
                let sent = site.servers.sent();
                assert_eq!((site.perform(&change).await?, site.record().await?, site.servers.sent()), (Outcome::Completed, record, sent), "{point}, {signal:?}: a finished change does nothing again");
            }
            Ok::<_, StateFailure>(())
        });
        sweeping.await?;
    }
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_cut_request_goes_on_for_amended_work(
    #[values(Guarantees { idempotency: Idempotency::Name, .. }, Guarantees { ownership: Ownership::Unrecorded, .. })] guarantees: Guarantees,
    #[values(Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let site = Site::new(guarantees);
        site.interrupted(&site.change([CREATE, Call::Resize(2)]).await?, None, point).await?;
        let begun = site.record().await?.open().map(|open| open.id);
        let amended = Change { conflict: Conflict::Amend, ..site.change([CREATE, Call::Resize(3)]).await? };
        let (ended, finding) = site.finish(&amended).await?;
        assert_eq!((ended, site.settled().await?), (Outcome::Completed, Ok(vec![Server { size: 3, .. }])), "{point}, and an operator said {finding:?}");
        assert!(begun.is_none() || matches!(finding, Some(Finding::Nothing(_))) || site.record().await?.basis() == begun, "{point}: another request took the place of {begun:?}");
        Ok(())
    })
    .await
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_step_that_could_not_save_orders_nothing_more(#[values(Fault::LostRequest, Fault::LostReply)] fault: Fault) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let site = Site::new(Guarantees { .. });
        site.servers.insert();
        let change = site.change([Call::AdoptOrCreate("object-1".to_owned())]).await?;
        drop(Site { memory: site.memory.behind(point), ..site.clone() }.perform(&change).await);
        assert_eq!(site.servers.objects().len(), 1, "{point}: a second server was ordered");
        Ok(())
    })
    .await
}

#[property_test]
fn whatever_happened_to_an_environment_its_next_declaration_holds(#[strategy = select(GUARANTEES.to_vec())] guarantees: Guarantees, #[strategy = vec(attempts(), 0..6)] attempts: Vec<Attempt>) {
    let ended = block_on_paused(redeclared(guarantees, attempts))??;
    prop_assert_eq!(ended, (Outcome::Completed, Ok(vec![Server { size: 9, .. }])));
}

#[tokio::test(start_paused = true)]
async fn an_order_under_review_whose_reply_was_lost_is_not_given_up() -> Result<(), StateFailure> {
    for call in 0..50 {
        let attempt = Attempt { work: declared(1), answers: vec![Answer::Awaiting(HOUR)], interruption: Some(((Fault::LostReply, None), call)) };
        let ended = redeclared(Guarantees { ownership: Ownership::Unrecorded, .. }, vec![attempt]).await?;
        assert_eq!(ended, (Outcome::Completed, Ok(vec![Server { size: 9, .. }])), "the reply of call {call}");
    }
    Ok(())
}

#[property_test]
fn a_takeover_at_any_moment_leaves_one_server(
    schedule: Schedule,
    #[strategy = select(GUARANTEES.to_vec())] guarantees: Guarantees,
    #[strategy = select(vec![(vec![], Work::from([CREATE, Call::Resize(2)])), (vec![[CREATE].into()], Replacement { size: 2, .. }.into())])] works: (Vec<Work>, Work),
) {
    let ended = block_on_paused(async {
        let (earlier, work) = works;
        let site = Site::with(guarantees, earlier).await?;
        let change = site.change(work).await?;
        let takeover = async {
            site.environment().take_over(&Scope::everything()).await?;
            site.perform(&change).await
        };
        schedule.run([site.perform(&change).boxed_local(), takeover.boxed_local()]).await;
        let (outcome, _) = site.finish(&change).await?;
        let sizes = site.settled().await?.map(|servers| servers.iter().map(|server| server.size).collect::<Vec<_>>());
        Ok::<_, StateFailure>((outcome, sizes))
    })??;
    prop_assert_eq!(ended, (Outcome::Completed, Ok(vec![2])));
}
