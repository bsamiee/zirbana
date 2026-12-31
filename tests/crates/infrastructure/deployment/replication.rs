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
use zirbana_deployment::state::work::Work;
use zirbana_deployment::state::work::failover::{Cause, Takeover};
use zirbana_deployment::state::work::lifecycle::MachineStage;
use zirbana_postgres::replication::{Loss, Promotion};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{self, Request};

use crate::environments::{declared, lost, request, served_image};
use crate::ownership::{SERVER, Stored};
use crate::plan::certified;
use crate::suppliers::{suppliers, vps};
use crate::{closed, server, supplied};

// --- [VALUES] --------------------------------------------------------------------------

const SINCE: Timestamp = Timestamp::UNIX_EPOCH;

// --- [FIXTURES] ------------------------------------------------------------------------

struct Trouble {
    cause: Cause,
    minutes: i64 = 2,
    took_over: Option<i64> = None,
    refused: Option<i64> = None,
}

impl Trouble {
    fn decided(self, standbys: Standbys) -> Outcome<Vec<Option<Takeover>>> {
        let Self { cause, minutes, took_over, refused } = self;
        let after = |minutes| SINCE + SignedDuration::from_mins(minutes);
        let mut state = Snapshot::default();
        Stored { machines: &["web", "db"], protected: Some(SERVER), .. }.record(&mut state)?;
        let server = SERVER.parse::<Address>()?;
        let promotion = Promotion { member: "web".parse()?, former: "db".parse()?, end: "7-1-0/1000000".parse()?, position: "7-2-0/1000060".parse()?, loss: Loss::Nothing };
        let former = Replication::new(literal!(Id<Machine>, "db"), promotion.end);
        state.writers.extend(took_over.map(|ago| (server.clone(), former.promoted(literal!(Id<Machine>, "web"), &promotion, Evidence::Halted, after(minutes - ago)))));
        let work = request(Action::Run, takeover(cause.clone(), 0));
        let refusal = refused.map(|minutes| Request { outcome: Some(record::Outcome { at: after(minutes), result: Err("no member can take over".to_owned()) }), ..work });
        refusal.into_iter().for_each(|request| state.place(&server.operation(), request));
        let silence = match cause {
            Cause::Failure => Some(Silence { since: SINCE, at: after(minutes) }),
            Cause::MachineLoss | Cause::Switchover { .. } => {
                state.place(&"operation/machine:web".parse()?, Request { at: SINCE, ..lost(MachineStage::Fencing) });
                None
            }
        };
        let production = environment("production").machines(["web", "db"].map(closed)).instances(instance(ResourceKind::Postgres, "store").standbys(standbys));
        let due = Due::of(&state, &declared(production)?, &"store".parse()?, silence).into_iter().map(|due| match due {
            Due::Takeover(work) => Some(work),
            Due::Continuation { .. } | Due::Decision(_) | Due::Return(_) | Due::Proof => None,
        });
        Ok(due.collect())
    }
}

fn takeover(cause: Cause, max_lag: u64) -> Takeover { Takeover { former: literal!(Id<Machine>, "web"), cause, max_lag } }

fn lossless() -> Standbys { Standbys::new(1).synchronous(1) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::lossless(lossless(), None, Some(0))]
#[case::up_to_a_lag(Standbys::new(1).failover(Failover::max_lag("16 MB")), None, Some(16_000_000))]
#[case::by_a_person(Standbys::new(1), None, None)]
#[case::by_a_person_once_that_was_refused(lossless(), Some(1), None)]
#[case::lossless_though_an_earlier_trouble_was_refused(lossless(), Some(-1), Some(0))]
fn a_writer_that_is_lost_or_silent_is_replaced_as_its_policy_says(
    #[case] standbys: Standbys,
    #[case] refused: Option<i64>,
    #[case] max_lag: Option<u64>,
    #[values(Cause::MachineLoss, Cause::Failure)] cause: Cause,
) -> Outcome {
    let want = max_lag.map(|max_lag| takeover(cause.clone(), max_lag));
    assert_eq!(Trouble { cause, refused, .. }.decided(standbys)?, [want], "nothing where a person has to choose");
    Ok(())
}

#[rstest]
#[case::not_a_minute_after_it_was_heard(1, None, &[])]
#[case::by_a_person_within_an_hour_of_the_last_takeover(2, Some(59), &[None])]
#[case::by_itself_an_hour_after_that(2, Some(60), &[Some(0)])]
fn a_silent_writer_gets_time_to_start_again_and_no_second_one_is_replaced_at_once(#[case] minutes: i64, #[case] took_over: Option<i64>, #[case] want: &[Option<u64>]) -> Outcome {
    let decided = Trouble { cause: Cause::Failure, minutes, took_over, .. }.decided(lossless())?;
    assert_eq!(decided.into_iter().map(|work| work.map(|work| work.max_lag)).collect::<Vec<_>>(), want);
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
        let [server, member, certificate] = ["runtime", "machine:web", "machine:web/certificate"].map(|part| format!("{SERVER}/{part}").parse::<Address>());
        let (server, member, certificate, issued) = (server?, member?, certificate?, certified("web.example.com")?);
        let checkout = Stored { machines: &["db", "web"], .. }.within(&backend).await?;
        let recording = checkout.update(|state| {
            state.hosts.clear();
            state.records.insert(certificate.clone(), issued);
            state.place(&server, Request { dependencies: BTreeSet::from([certificate.clone()]), ..Request::completed((), ()) });
        });
        recording.await?;
        checkout.place("operation/machine:web", lost(MachineStage::Fencing)).await?;
        let plan = checkout.inspect().await?;
        let Some(Kept(changes)) = &plan.graph else { return Err(plan.to_string().into()) };
        let step = |address: &Address| changes.iter().find(|change| change.address == *address);
        let on = step(&server).and_then(|change| if let Work::Server(placed) = &change.work { Some(placed.on.machines().cloned().collect()) } else { None });
        let members = ["machine:db", "machine:web"].map(str::parse).into_iter().collect::<Result<BTreeSet<_>, _>>()?;
        assert_eq!((on, step(&member), step(&certificate)), (Some(members), None, None), "{plan}");
        Ok(())
    })
}
