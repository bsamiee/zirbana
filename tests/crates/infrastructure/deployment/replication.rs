use core::assert_matches;
use std::collections::BTreeSet;

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Failover, ResourceKind, Standbys};
use zirbana_declarations::{app, backend, environment, image, instance, postgres, ssh, subnet, vpc};
use zirbana_deployment::continuity::failover::{Due, Silence};
use zirbana_deployment::definition::disclosure::Kept;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::availability::Evidence;
use zirbana_deployment::state::replication::Replication;
use zirbana_deployment::state::work::failover::{Cause, Takeover, TakeoverStage};
use zirbana_deployment::state::work::lifecycle::MachineStage;
use zirbana_deployment::state::work::{Infrastructure, Work};
use zirbana_postgres::replication::{Loss, Promotion};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Request, State};

use crate::environments::{declared, lost, request, served_image};
use crate::ownership::{SERVER, Stored};
use crate::plan::certified;
use crate::suppliers::{suppliers, vps};
use crate::{closed, server, supplied};

// --- [VALUES] --------------------------------------------------------------------------

const SINCE: Timestamp = Timestamp::UNIX_EPOCH;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decided<'on>(standbys: Standbys, silent: Option<i64>, took_over: Option<i64>, operations: impl IntoIterator<Item = (&'on str, Request<Infrastructure>)>) -> Outcome<Vec<Option<Takeover>>> {
    let (mut state, server) = (Snapshot::default(), SERVER.parse::<Address>()?);
    Stored { machines: &["web", "db"], protected: Some(SERVER), .. }.record(&mut state)?;
    let promotion = Promotion { member: "web".parse()?, end: "7-1-0/1000000".parse()?, position: "7-2-0/1000060".parse()?, loss: Loss::Nothing };
    let former = Replication::new(literal!(Id<Machine>, "db"), promotion.end);
    state.writers.extend(took_over.map(|minutes| (server, former.promoted(literal!(Id<Machine>, "web"), &promotion, Evidence::Halted, after(minutes)))));
    for (subject, request) in operations {
        state.place(&subject.parse::<Address>()?.operation(), request);
    }
    let production = environment("production").machines(["web", "db"].map(closed)).instances(instance(ResourceKind::Postgres, "store").standbys(standbys));
    let due = Due::of(&state, &declared(production)?, &"store".parse()?, silent.map(|minutes| Silence { since: SINCE, at: after(minutes) }));
    let taking_over = |due| match due {
        Due::Takeover(work) => Some(work),
        Due::Decision(_) | Due::Return(_) | Due::Proof => None,
    };
    Ok(due.into_iter().map(taking_over).collect())
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn after(minutes: i64) -> Timestamp { SINCE + SignedDuration::from_mins(minutes) }
fn takeover(cause: Cause, max_lag: u64) -> Takeover { Takeover { former: literal!(Id<Machine>, "web"), cause, max_lag } }
fn lossless() -> Standbys { Standbys::new(1).synchronous(1) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::lossless(lossless(), None, Some(0))]
#[case::up_to_a_lag(Standbys::new(1).failover(Failover::max_lag("16 MB")), None, Some(16_000_000))]
#[case::by_a_person(Standbys::new(1), None, None)]
#[case::by_a_person_once_that_was_refused(lossless(), Some((1, Cause::Failure)), None)]
#[case::lossless_though_an_earlier_trouble_was_refused(lossless(), Some((-1, Cause::Failure)), Some(0))]
#[case::lossless_though_a_switchover_was_given_back(lossless(), Some((1, Cause::Switchover { to: None })), Some(0))]
fn a_writer_that_is_lost_or_silent_is_replaced_as_its_policy_says(
    #[case] standbys: Standbys,
    #[case] refused: Option<(i64, Cause)>,
    #[case] max_lag: Option<u64>,
    #[values(Cause::MachineLoss, Cause::Failure)] cause: Cause,
) -> Outcome {
    let want = max_lag.map(|max_lag| takeover(cause.clone(), max_lag));
    let loss = (cause == Cause::MachineLoss).then(|| ("machine:web", Request { at: SINCE, ..lost(MachineStage::Fencing) }));
    let refusal = refused.map(|(minutes, attempted)| {
        let state = State::Rejected { at: after(minutes), reason: "no member can take over".to_owned() };
        (SERVER, Request { state, ..request(Action::Run, takeover(attempted, 0)) })
    });
    let silent = (cause == Cause::Failure).then_some(2);
    assert_eq!(decided(standbys, silent, None, loss.into_iter().chain(refusal))?, [want], "nothing where a person has to choose");
    Ok(())
}

#[rstest]
#[case::not_a_minute_after_it_was_heard(Some(1), None, None, &[])]
#[case::by_a_person_within_an_hour_of_the_last_takeover(Some(2), Some(-57), None, &[None])]
#[case::by_itself_an_hour_after_that(Some(2), Some(-58), None, &[Some(0)])]
#[case::as_somebody_began_to(Some(2), None, Some(TakeoverStage::Fencing), &[Some(5)])]
#[case::as_somebody_began_to_though_it_answers_again(None, None, Some(TakeoverStage::Fencing), &[Some(5)])]
#[case::beside_a_takeover_that_only_settles(Some(2), None, Some(TakeoverStage::Settling), &[Some(5), Some(0)])]
fn a_silent_writer_is_replaced(#[case] silent: Option<i64>, #[case] took_over: Option<i64>, #[case] open: Option<TakeoverStage>, #[case] want: &[Option<u64>]) -> Outcome {
    let open = open.map(|stage| (SERVER, Request::open(takeover(Cause::Failure, 5), stage)));
    let due = decided(lossless(), silent, took_over, open)?;
    assert_eq!(due.into_iter().map(|work| work.map(|work| work.max_lag)).collect::<Vec<_>>(), want);
    Ok(())
}

#[test]
fn a_deployment_keeps_the_member_of_a_lost_machine_in_its_server_and_changes_nothing_there() -> Outcome {
    let shop = app("shop", image(served_image("shop"))).resources("db", postgres());
    let machines = [server("web", ssh("203.0.113.7")), server("db", vps())];
    let production = environment("production")
        .networks(vpc("main", "10.20.0.0/16").subnets(subnet("10.20.1.0/24").machines(&machines)))
        .machines(machines)
        .instances(instance(ResourceKind::Postgres, "store").serves(&shop).standbys(Standbys::new(1)));
    let backend = backend("tools").apps(shop).environments(production);
    supplied(suppliers(|_| ()), async || {
        let [server, member, certificate] = ["runtime", "machine:web", "machine:web/certificate"].try_map(|part| format!("{SERVER}/{part}").parse::<Address>())?;
        let issued = certified("web.example.com")?;
        let checkout = Stored { machines: &["db", "web"], .. }.within(&backend).await?;
        let recording = checkout.update(|state| {
            state.hosts.clear();
            state.records.insert(certificate.clone(), issued);
            state.place(&server, Request { dependencies: BTreeSet::from([certificate.clone()]), ..Request::completed((), ()) });
        });
        recording.await?;
        checkout.place("operation/machine:web", lost(MachineStage::Fencing)).await?;
        let plan = checkout.inspect().await?;
        let Kept(changes) = plan.graph.as_ref().ok_or_else(|| plan.to_string())?;
        let steps = [&server, &member, &certificate].map(|address| changes.find(address).map(|change| &change.work));
        let members = BTreeSet::from(["db", "web"].map(|machine| literal!(Id<Machine>, machine)));
        assert_matches!(steps, [Some(Work::Server(placed)), None, None] if placed.on.machines().cloned().collect::<BTreeSet<_>>() == members, "{plan}");
        Ok(())
    })
}
