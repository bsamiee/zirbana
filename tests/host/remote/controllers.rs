use core::assert_matches;
use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp, ToSpan, tz::TimeZone};
use tokio::time::timeout;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{MissedTimes, Overlap, Process, ProcessRun, Schedule, app, environment, image, place, volume};
use zirbana_deployment::FailureClass;
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::inspection::Inspection;
use zirbana_deployment::releases::runs::{Action, RunReport, RunState};
use zirbana_deployment::requests::programs::{Skip, Status};
use zirbana_deployment::state::DeploymentIdentity;
use zirbana_deployment::state::work::Secrets;
use zirbana_docker_tests::{Call, Outage};
use zirbana_faults::Fault;

use super::tasks::{ended, finish, gated, history, outcome};
use crate::support::checkout::revise;
use crate::support::deployment::{APPLY, Deployment};
use crate::support::machines::Machine;
use crate::support::programs::{idle, unrouted};
use crate::support::{BUSYBOX, Invocation, WITHIN};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn settled<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> Outcome<[Option<DeploymentIdentity>; 2]> {
    let Inspection { state, .. } = shop.until(WITHIN, async || shop.inspect().await, |inspection| inspection.holders.is_empty()).await?;
    Ok(state.map(|state| [state.applied, state.pending]).ok_or("nothing is recorded of the environment")?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn one_controller_leads_on_under_a_new_name_and_whoever_follows_a_run_it_has_to_begin_hears_that_it_is_silent() -> Outcome {
    let shop = Deployment::start("leader").await?.with_shared_state().await?;
    let ([web], page) = (&shop.machines, unrouted("web", "page"));
    shop.declare(&shop.backend().apps(&page).environments(shop.production()))?;
    shop.install_controller(web).await?;

    let outage = web.interrupt(Outage::Freeze).await?;
    let run = shop.hand_off().await?;
    let mut following = shop.run(Action::Follow, run.id).args(["--progress", "json", "--json"]).start()?;
    following.hears(|notice| matches!(notice, Progress::Takeover { id, .. } if id == run.id).then_some(())).await?;
    outage.end().await?;
    let followed: RunReport = following.answer().await?;
    assert_matches!(followed.status, RunState::Succeeded { .. }, "{followed:?}");

    let leading = async || -> Outcome<_> { Ok((shop.leadership().await?, web.state_of(&shop.controller_unit(), "MainPID")?)) };
    let led = leading().await?;
    shop.deploy(&shop.backend().apps(&page).environments(environment("production").machines(web.called("edge").aliases("machine:web")))).await?;
    let status = shop.reported("edge", Timestamp::now()).await?;
    assert_eq!((&status.leader, status.machines.len()), (&Some(literal!(Name, "edge")), 1), "{status:?}");
    assert_eq!(leading().await?, led, "the controller neither restarted nor lost the lead with the name of its machine");
    Ok(())
}

#[tokio::test]
async fn a_standby_finishes_the_release_of_a_frozen_leader_that_changes_nothing_once_it_wakes() -> Outcome {
    const SERVE: &str = "app:web/process:web/replica:1";
    const MIGRATE: &str = "app:web/process:migrate";
    let shop = Deployment::on("takeover", ["edge", "web"]).await?.with_shared_state().await?;
    let [leader, standby] = &shop.machines;
    let app = unrouted("web", "page").processes("migrate", gated().run(ProcessRun::release()));
    shop.declare(&shop.backend().apps(&app).environments(shop.production().place(["migrate", "web"].map(|process| place(app.select(process)).on(standby)))))?;
    shop.install_controller(leader).await?;
    shop.install_controller(standby).await?;

    let run = shop.hand_off().await?;
    let migrating = shop.started(standby, MIGRATE, Timestamp::UNIX_EPOCH).await?;
    let outage = leader.interrupt(Outage::Freeze).await?;
    shop.expire_claims().await?;
    shop.controllers_until(|status| status.leader == Some(literal!(Name, "web"))).await?;

    let finished = Timestamp::now();
    finish(standby, &migrating).await?;
    shop.started(standby, SERVE, finished).await?;
    let follow = async || shop.run(Action::Follow, run.id).answer::<RunReport>().await;
    let report = follow().await?;
    assert_matches!(
        &report.status,
        RunState::Failed { failure } if failure.class == FailureClass::Unavailable && failure.message.contains("machine:edge"),
        "only the frozen machine is left: {report:?}"
    );

    let waking = async {
        let woken = Timestamp::now();
        outage.end().await?;
        shop.reported(leader.name(), woken).await?;
        shop.reported(leader.name(), Timestamp::now()).await
    };
    let (status, changes) = standby.changes(waking).await?;
    assert_eq!(status.leader, Some(literal!(Name, "web")), "{status:?}");
    assert_eq!((changes, follow().await?.end), (Vec::new(), report.end), "the former leader went on with its release or wrote to a run that it had lost: {status:?}");
    Ok(())
}

#[tokio::test]
async fn a_repair_beside_a_machine_that_hangs_restores_the_rest_and_leaves_the_release_as_it_was() -> Outcome {
    const SERVE: &str = "app:web/process:web";
    let shop = Deployment::on("repair", ["edge", "web"]).await?.with_shared_state().await?;
    let [edge, web] = &shop.machines;
    let [alone, bound, spread] = ["web", "bound", "spread"].map(|name| unrouted(name, name));
    let places = [place(&alone).on(web), place(&bound).on(edge), place(&spread).replicas(2)];
    let production = environment("production").machines(shop.machines.each_ref().map(Machine::impatient)).place(places);
    shop.deploy(&shop.backend().apps([alone, bound, spread]).environments(production)).await?;
    let released = settled(&shop).await?;
    assert_matches!(released, [Some(_), None]);

    let served = SERVE.parse::<Address>()?;
    let beside = async || -> Outcome<BTreeMap<_, _>> { Ok(web.components().await?.into_iter().filter(|(component, _)| !served.contains(component)).collect()) };
    let (distant, others, removed) = (edge.components().await?, beside().await?, web.copy(SERVE).await?);
    let bound = edge.copy("app:bound/process:web").await?;
    assert_eq!(distant.len(), 2, "a copy of the app on both machines runs on the one that hangs: {distant:?}");
    let next_repair = async || {
        web.exec(&["systemctl", "restart", &shop.controller_unit()])?;
        shop.until(WITHIN, async || web.newest(SERVE).await, Option::is_some).await?;
        settled(&shop).await
    };

    let failing = Fault::LostRequest.at(0);
    let _wire = web.intercept(&failing, Call::is_create)?;
    let hang = edge.interrupt(Outage::Freeze).await?;
    web.docker.remove(&removed).await?;
    shop.install_controller(web).await?;
    timeout(WITHIN, failing.reached()).await.map_err(|elapsed| format!("no repair began: {elapsed}\n{}", shop.controller_journals()))?;
    let repairs = [settled(&shop).await?, next_repair().await?];
    assert_eq!((repairs, beside().await?), ([released.clone(), released.clone()], others.clone()), "after a failed repair and the one that follows it");
    hang.end().await?;
    assert_eq!(edge.components().await?, distant, "the machine that woke up runs what it ran before");

    let _other_wire = edge.intercept(&Fault::Unreachable.at(0), Call::is_create)?;
    web.exec(&["systemctl", "stop", &shop.controller_unit()])?;
    edge.docker.remove(&bound).await?;
    let expired = shop.engine(&[APPLY, &["--timeout", "30s"]].concat()).within(WITHIN).await?;
    let [applied, _] = released;
    let unfinished = [applied.clone(), applied];
    assert_eq!((expired.status.success(), settled(&shop).await?), (false, unfinished.clone()), "the release is applied again and not finished: {expired:?}");
    let _hang = edge.interrupt(Outage::Freeze).await?;
    web.docker.remove(&web.copy(SERVE).await?).await?;
    assert_eq!((next_repair().await?, beside().await?), (unfinished, others), "a repair beside an unfinished release");
    Ok(())
}

#[tokio::test]
async fn missed_runs_happen_once_and_in_order_across_a_power_loss_while_another_machine_hangs() -> Outcome {
    const MINUTES: i64 = 3 * 60;
    const RETAINED: i64 = 128;
    let shop = Deployment::on("calendar", ["edge", "web"]).await?.with_shared_state().await?;
    let [edge, web] = &shop.machines;
    let month = TimeZone::UTC.to_datetime(Timestamp::now()).date().checked_sub(1.months())?;
    let first = TimeZone::UTC.to_timestamp(month.first_of_month().at(2, 0, 0, 0))?;
    let scheduled = |script: &str, times: &str, overlap: Overlap| {
        let schedule = Schedule::new(format!("{times} {} *", month.month())).missed(MissedTimes::All).overlap(overlap);
        Process::new().entry(["sh", "-c", script]).run(ProcessRun::schedule(schedule))
    };
    let runs = volume("runs");
    let export = scheduled("echo run >> /data/runs; wc -l < /data/runs; [ $(wc -l < /data/runs) -gt 1 ] || exec sleep infinity", "0 2 1-3", Overlap::Queue).mounts("/data", &runs);
    let near = app("web", image(BUSYBOX)).processes("export", export).processes("poll", scheduled("echo polling; exec sleep infinity", "* 2-4 1", Overlap::Skip));
    let distant = app("distant", image(BUSYBOX)).processes("settle", scheduled("true", "0 2 1", Overlap::Skip));
    let [export, poll, settle] = [near.select("export"), near.select("poll"), distant.select("settle")];
    let places = [place(&near).on(web), place(&settle).on(edge)];
    let production = environment("production").machines(shop.machines.each_ref().map(Machine::impatient)).volumes(runs).place(places);
    let released = |version: &str| shop.backend().apps([near.clone().processes("serve", idle().env("VERSION", version)), distant.clone()]).environments(production.clone());
    shop.deploy(&released("1")).await?;
    revise(&shop.store, &literal!(Name, "production"), |state| {
        let scheduled = state.records.values_mut().filter_map(|record| if let Secrets::Process(registration) = &mut record.outputs_mut()?.secrets { registration.as_mut() } else { None });
        scheduled.for_each(|registration| registration.registered = first - SignedDuration::from_mins(1));
        Ok(())
    })
    .await?;
    shop.deploy(&released("2")).await?;

    let hang = edge.interrupt(Outage::Freeze).await?;
    shop.install_controller(web).await?;
    shop.started(web, &export.address(), Timestamp::UNIX_EPOCH).await?;
    let minute = |index: i64| Some(first + SignedDuration::from_mins(index));
    shop.until(WITHIN, async || history(&shop, &poll.address()).await, |runs| runs.first().is_some_and(|run| run.due == minute(MINUTES - 1))).await?;
    let outage = web.interrupt(Outage::PowerLoss).await?;
    shop.expire_claims().await?;
    outage.end().await?;

    let exports = ended(&shop, &export.address()).await?;
    let outcomes = exports.iter().rev().map(|run| Ok((run.due, outcome(run)?))).collect::<Outcome<Vec<_>>>()?;
    let days = [0, 1, 2].map(|day| minute(day * 24 * 60));
    assert_matches!(outcomes.as_slice(), [(one, (1.., false, "1")), (two, (0, false, "2")), (three, (0, false, "3"))] if [*one, *two, *three] == days, "{exports:?}");

    let polls = ended(&shop, &poll.address()).await?;
    let (long, skipped) = polls.split_last().ok_or("no run is recorded")?;
    assert_matches!((long.due, outcome(long)?), (due, (1.., false, "polling")) if due == minute(0), "the run that lasted keeps its outcome behind those it displaced: {long:?}");
    let overlaps = skipped.iter().map(|run| (run.due, matches!(run.status, Status::Skipped { reason: Skip::Overlap }))).collect::<Vec<_>>();
    assert_eq!(overlaps, (MINUTES - RETAINED..MINUTES).rev().map(|index| (minute(index), true)).collect::<Vec<_>>());

    let waiting = history(&shop, &settle.address()).await?;
    assert!(waiting.iter().all(|run| run.status.is_pending()), "nothing ran on the machine that hangs: {waiting:?}");
    hang.end().await?;
    let late = ended(&shop, &settle.address()).await?;
    assert_matches!(late.as_slice(), [run] if run.due == minute(0) && outcome(run)? == (0, false, ""), "{late:?}");
    Ok(())
}
