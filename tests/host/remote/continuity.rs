use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::str::FromStr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use tokio::time::timeout;
use zirbana::daemon::{HostDuty, MEMBER};
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts_tests::Outcome;
use zirbana_backup_tests::ArchiveStore;
use zirbana_declarations::{
    App, Backups, ContinuousArchiving, Environment, Exposure, Failover, Process, ProcessRun, Ready, ResourceKind, Standbys, app, backups, external_zone, image, ingress, instance, place, postgres,
    route,
};
use zirbana_deployment::continuity::failover::reports::ClusterStatus;
use zirbana_deployment::continuity::recovery::data::Restored;
use zirbana_deployment::state::availability::{Availability, Evidence};
use zirbana_deployment::state::replication::Replication;
use zirbana_docker_tests::{Call, Outage};
use zirbana_faults::{Fault, Pause};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::pgbackrest::Interval;
use zirbana_postgres::replication::{Loss, Lsn};
use zirbana_provisioning::graph::Interruption;

use super::lost_machines::{self, UNATTENDED, changes_power, page, requested};
use crate::support::deployment::{Deployment, HOST};
use crate::support::fixtures::{eventually, undisturbed};
use crate::support::machines::{Machine, copies};
use crate::support::programs::{kill_on_stop, site};
use crate::support::stores::bucket_of;
use crate::support::suppliers::Incus;
use crate::support::{Invocation, WITHIN, succeeded, variant};

// --- [VALUES] --------------------------------------------------------------------------

const MACHINES: [&str; 3] = ["north", "south", "west"];
const STARTED: &str = "select pg_postmaster_start_time()";
const FOLLOWED: &str = "count(*) = 2 from pg_stat_replication where state = 'streaming'";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct Sale {
    row: String,
    timeline: u32,
    transaction: u32,
    position: Lsn,
    at: Timestamp,
}

impl FromStr for Sale {
    type Err = Box<dyn Error>;

    fn from_str(told: &str) -> Result<Self, Self::Err> {
        let [number, timeline, transaction, position, at] = told.trim().split(['|', '\n']).collect_array().ok_or_else(|| format!("no sale: {told:?}"))?;
        Ok(Self { row: format!("{number}|{timeline}"), timeline: u32::from_str_radix(timeline, 16)?, transaction: transaction.parse()?, position: position.parse()?, at: at.parse()? })
    }
}

struct Selling {
    shop: Deployment<3>,
    incus: Incus,
    before: Replication,
    sales: RefCell<Vec<Sale>>,
}

impl Selling {
    async fn start(shop: Deployment<3>, standbys: Standbys, archives: Option<Backups>) -> Outcome<Self> {
        const SALE: &str = "begin; insert into sale default values returning number, timeline, pg_current_xact_id(); commit; \
            select pg_current_wal_flush_lsn(), to_json(clock_timestamp()) #>> '{}'";
        let (incus, web, till) = (Incus::serve(&shop).await?, site("web", "page").resources("db", postgres()), till(SALE));
        let (sell, ledger) = (till.select("sell"), instance(ResourceKind::Postgres, "ledger").serves([&web, &till]).standbys(standbys));
        let machines = shop.machines.each_ref().map(|machine| incus.adopted(machine).site(machine.name()));
        let routes = [route(&web), route(&sell).subdomain("till")].map(|route| route.exposure(Exposure::private()));
        let production = shop.hosting(machines).networks(shop.office()).zone(external_zone(HOST)).ingress(ingress(&shop.machines)).instances(ledger).routes(routes);
        let production = production.place([place(&web).replicas(2), place(&sell).replicas(2)]);
        shop.deploy(&shop.backend().apps([&web, &till]).environments(archives.into_iter().fold(production, Environment::backup))).await?;
        for machine in &shop.machines {
            shop.install_controller(machine).await?;
        }
        let before = status(&shop).await?.replication.ok_or("the server has no record of its standbys")?;
        Ok(Self { shop, incus, before, sales: RefCell::default() })
    }

    async fn archiving(name: &str) -> Outcome<(Self, ArchiveStore)> {
        let (shop, stored) = Deployment::on(name, MACHINES).await?.with_shared_state().await?.with_archives().await?;
        Ok((Self::start(shop, Standbys::new(2).failover(Failover::max_lag("16 MB")), Some(continuous(&stored))).await?, stored))
    }

    fn machine(&self, id: &Id<{ Kind::Machine }>) -> Outcome<&Machine> {
        Ok(self.shop.machines.iter().find(|machine| id.name().as_ref() == machine.name()).ok_or_else(|| format!("no machine of the case is {id}"))?)
    }

    fn writer(&self) -> Outcome<&Machine> { self.machine(&self.before.writer) }

    async fn visit(&self) -> Outcome {
        let former = self.writer()?;
        let entrance = self.shop.machines.iter().find(|machine| machine.name() != former.name()).ok_or("two machines stay")?;
        let sale = async { entrance.served(&format!("till.{HOST}")).await?.parse::<Sale>() }.await;
        self.sales.borrow_mut().extend(sale.ok());
        Ok(())
    }

    fn told(&self) -> BTreeSet<String> { self.sales.borrow().iter().map(|sale| sale.row.clone()).collect() }

    async fn more(&self, count: usize) -> Outcome {
        let sold = self.sales.borrow().len();
        eventually(async || Ok((self.sales.borrow().len() >= sold + count).ok_or("nobody can buy")?)).await
    }

    async fn archived(&self) -> Outcome {
        self.more(1).await?;
        self.writer()?.exec(&["systemctl", "start", "--no-block", &self.shop.unit(HostDuty::BaseBackup)])?;
        recoverable(&self.shop, |interval| interval.is_current && interval.from < Timestamp::now()).await?;
        self.more(1).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn recoverable<const MACHINES: usize>(shop: &Deployment<MACHINES>, is_reached: impl Fn(&Interval) -> bool) -> Outcome {
    let listed = async || {
        let backups = shop.backups().await?;
        let is_listed = backups.servers().flat_map(|server| &server.intervals).any(&is_reached);
        Ok(is_listed.ok_or_else(|| format!("nobody can return there yet: {backups:?}"))?)
    };
    eventually(listed).await.map_err(|error| format!("{error}\n{}", shop.journals("*")).into())
}

pub(super) async fn status(shop: &Deployment<3>) -> Outcome<ClusterStatus> { shop.answer(&["database", "status", "production", "ledger"]).await }

async fn sales_of(server: &Machine) -> Outcome<BTreeSet<String>> { Ok(server.query("till_db", "select number, timeline from sale").await?.lines().map(str::to_owned).collect()) }

async fn is_primary(machine: &Machine) -> bool { machine.query("postgres", "select pg_is_in_recovery()").await.is_ok_and(|answer| answer == "f") }
pub(super) async fn primaries(shop: &Deployment<3>) -> Vec<&str> { stream::iter(&shop.machines).filter_map(async |machine| is_primary(machine).await.then_some(machine.name())).collect().await }

async fn take_down(shop: &Deployment<3>, machine: &Machine, outage: Outage) -> Outcome {
    let leader = shop.controllers().await?.leader;
    drop(machine.interrupt(outage).await?);
    if leader.is_some_and(|leader| leader.as_ref() == machine.name()) {
        shop.expire_claims().await?;
    }
    Ok(())
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn till(sale: &str) -> App {
    const TABLE: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table if not exists sale (
        number bigint generated always as identity, timeline text not null default left(pg_walfile_name(pg_current_wal_lsn()), 8))""#;
    const SELL: &str = r#"exec /nix/store/*-perl-5*[0-9]/bin/perl -MIO::Socket::INET -e '
        my $listener = IO::Socket::INET->new(LocalPort => 8080, Listen => 64, ReuseAddr => 1) or die $!;
        $SIG{CHLD} = "IGNORE";
        while (my $client = $listener->accept) {
            next if fork;
            $SIG{CHLD} = "DEFAULT";
            defined <$client> or exit;
            while (<$client>) { last if /^\r?\n$/ }
            my $sale = `psql "\$ZIRBANA_DB_POOL_URL" -XAtqc "\$SALE"`;
            my $status = $? ? "503 Service Unavailable" : "200 OK";
            print $client "HTTP/1.1 $status\r\nConnection: close\r\nContent-Length: ", length($sale), "\r\n\r\n", $sale;
            exit;
        }'"#;
    let sell = Process::new().entry(["sh", "-c", SELL]).env("SALE", sale).port(8080).keep(kill_on_stop().ready(Ready::tcp(8080)));
    let migrate = Process::new().entry(["sh", "-c", TABLE]).run(ProcessRun::release());
    app("till", image(ServiceEngine::Postgres.image().to_string())).resources("db", postgres()).processes("migrate", migrate).processes("sell", sell)
}

pub(super) fn continuous(stored: &ArchiveStore) -> Backups { backups(bucket_of(stored).credential("ARCHIVE_DELETE")).continuous(ContinuousArchiving::new("7d").recovery_point_objective("1 min")) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_dropped_table_returns_as_it_was_with_every_sale_until_then_beside_a_plan_that_names_a_standby_somebody_stopped() -> Outcome {
    const DROP: &str = "insert into sale (timeline) values ('before');
        select to_json(clock_timestamp()) #>> '{}';
        insert into sale (timeline) values ('after');
        drop table sale";
    let (selling, _stored) = Selling::archiving("dropped").await?;
    let (shop, former) = (&selling.shop, selling.writer()?);
    let returning = async {
        selling.archived().await?;
        former.query("web_db", "create table kept as select 'before' as word").await?;
        let told = selling.told();
        let instant = former.query("till_db", DROP).await?.parse::<Timestamp>()?;
        former.query("web_db", "update kept set word = 'after'").await?;
        recoverable(shop, |interval| (interval.from..=interval.until).contains(&instant)).await?;
        let restored = shop.restore(&["ledger", "--at", &instant.to_string()]).as_json().within(UNATTENDED).await?;
        let Restored { retained, .. } = variant(succeeded(restored)?.as_bytes())?;
        drop(selling.sales.take());
        selling.more(1).await?;

        let marks = former.query("till_db", "select timeline from sale where timeline in ('before', 'after')").await?;
        assert_eq!(
            (marks.as_str(), &told - &sales_of(former).await?),
            ("before", BTreeSet::new()),
            "the table is as it was at {instant}: with each sale a visitor was told of until then, and none that came later"
        );
        former.holds("web_db", "word = 'before' from kept").await.map_err(|error| format!("both databases of the server return to one instant: {error}"))?;
        let names = retained.iter().map(|former| format!("'{}'", former.location)).join(", ");
        let replaced = retained.iter().map(|former| former.data.to_string()).collect::<BTreeSet<_>>();
        assert_eq!(replaced, ["ledger/till_db", "ledger/web_db"].map(str::to_owned).into(), "what the restore replaced stays until somebody forgets it");
        former.holds("postgres", &format!("count(*) = 2 from pg_database where datname in ({names})")).await?;

        let standby = shop.machines.iter().find(|machine| machine.name() != former.name()).ok_or("a standby")?;
        let (duty, member) = (shop.unit(format_args!("ledger.{MEMBER}")), format!("instance:ledger/{}", standby.handle().address()).parse::<Address>()?);
        standby.exec(&["systemctl", "stop", &duty])?;
        let plan = shop.review().await?;
        let drifted = plan.differences(&member).into_iter().filter(|field| field.is_drifted()).map(|field| field.name.as_str()).collect_vec();
        assert_eq!((plan.interruptions().get(&member), drifted), (Some(&Interruption::None), vec!["process"]), "a plan names the unit of a standby that somebody stopped");
        shop.converge().await?;
        assert_eq!(standby.state_of(&duty, "ActiveState")?, "active", "the unit runs again");
        Ok::<_, Box<dyn Error>>(())
    };
    undisturbed(async || selling.visit().await, returning).await
}

#[tokio::test]
async fn after_the_loss_of_its_writer_a_team_knows_the_fate_of_every_sale_and_no_deployment_restarts_the_next_one() -> Outcome {
    const STOP_SENDING: &str = r#"copy (select pid from pg_stat_replication) to program 'xargs sh -c ''kill -STOP "$@"'' sh'"#;
    let (selling, _stored) = Selling::archiving("continuity").await?;
    let (shop, former, before) = (&selling.shop, selling.writer()?, &selling.before);
    let replacing = async {
        selling.archived().await?;
        former.query("postgres", "alter system set archive_command = 'false'").await?;
        former.query("postgres", "select pg_reload_conf(), pg_sleep(1)").await?;
        let switched = former.query("postgres", "select pg_switch_wal()").await?;
        former.until("postgres", &format!("count(*) = 2 from pg_stat_replication where flush_lsn >= '{switched}'")).await?;
        former.query("postgres", STOP_SENDING).await?;
        selling.more(2).await?;
        take_down(shop, former, Outage::Freeze).await?;

        let taken_over = async || {
            let replication = status(shop).await?.replication.filter(|replication| replication.writer != before.writer);
            Ok(replication.ok_or("no standby has taken over")?)
        };
        let replication = shop.until(UNATTENDED, taken_over, |_| true).await?;
        selling.more(1).await?;
        let successor = selling.machine(&replication.writer)?;
        let told = selling.sales.borrow().clone();
        let recorded = sales_of(successor).await?;
        let failover = replication.failovers.iter().exactly_one().map_err(|failovers| format!("{} failovers after the loss of one writer", failovers.count()))?;
        assert_eq!(failover.former, before.writer, "the team reads which server was replaced");
        assert_matches!(failover.evidence, Evidence::Supplier { reports, .. } if reports.to_string() == "off", "a standby writes once the supplier has the frozen server off");
        let Loss { until, observed: Some(at), .. } = failover.loss else { return Err(format!("a frozen server told nobody how far it wrote: {failover:?}").into()) };
        let is_named = |sale: &Sale| sale.timeline == before.timeline && sale.position > failover.divergence.lsn && (sale.position <= until.lsn || sale.at > at);
        let missing = told.iter().filter(|sale| !recorded.contains(&sale.row)).collect_vec();
        assert!(!missing.is_empty(), "no standby had the last sales of the frozen server, yet none is missing: {failover:?}");
        assert_eq!(missing, told.iter().filter(|sale| is_named(sale)).collect_vec(), "the sales that are missing are those the failover names as lost or uncertain: {failover:?}");

        let returned = async || {
            successor.holds("postgres", FOLLOWED).await?;
            let status = status(shop).await?;
            let is_answering = status.members.iter().filter(|member| member.silent.is_none()).count() == shop.machines.len();
            let is_back = is_answering && status.divergences.iter().any(|divergence| divergence.machine == before.writer);
            is_back.ok_or_else(|| format!("the former writer is not back: {status:?}"))?;
            Ok(status)
        };
        let ClusterStatus { members, divergences, .. } = shop.until(UNATTENDED, returned, |_| true).await?;
        let writing = members.iter().filter(|member| member.writes).map(|member| &member.machine).collect_vec();
        assert_eq!((writing, primaries(shop).await), (vec![&replication.writer], vec![successor.name()]), "the former writer follows its successor");
        let listed = divergences.iter().flat_map(|divergence| &divergence.commits).map(|commit| commit.transaction).collect::<BTreeSet<_>>();
        let unlisted = missing.iter().filter(|sale| !listed.contains(&sale.transaction)).collect_vec();
        assert_eq!(unlisted, Vec::<&&Sale>::new(), "once the former writer is back, the team reads each sale that only it had: {divergences:?}");
        recoverable(shop, |interval| interval.is_current && interval.timeline == replication.timeline).await?;

        let started = successor.query("postgres", STARTED).await?;
        lost_machines::until(shop, former.name(), |status| status.availability == Availability::Active && status.stage.is_none()).await?;
        shop.converge().await?;
        assert_eq!(successor.query("postgres", STARTED).await?, started, "no deployment after the failover restarted the new writer");

        selling.more(1).await?;
        let mut promoting = shop.engine(&["database", "promote", "production", "ledger", "--to", &former.handle().address(), "--apply"]);
        successor.killed(&mut promoting, &Fault::CrashAfter.at(0), Call::is_stop).await?;
        shop.expire_claims().await?;
        let finished = async || {
            let replication = status(shop).await?.replication.filter(|replication| replication.writer == before.writer);
            Ok(replication.ok_or("no controller goes on with the switchover whose command died")?)
        };
        shop.until(UNATTENDED, finished, |_| true).await?;
        selling.more(1).await?;
        let lost = &selling.told() - &sales_of(former).await?;
        assert_eq!(
            (primaries(shop).await, lost),
            (vec![former.name()], missing.iter().map(|sale| sale.row.clone()).collect()),
            "the former writer writes again once a person asks for it, and no sale goes with that"
        );
        Ok::<_, Box<dyn Error>>(())
    };
    undisturbed(async || selling.visit().await, replacing).await
}

#[tokio::test]
async fn a_host_without_power_starts_again_while_visitors_are_served_and_one_database_server_writes() -> Outcome {
    const PATIENCE: Duration = Duration::from_secs(15);
    let selling = Selling::start(Deployment::on("power", MACHINES).await?.with_shared_state().await?, Standbys::new(2).synchronous(1), None).await?;
    let Selling { shop, incus, .. } = &selling;
    let former = selling.writer()?;
    let survivors = shop.machines.iter().filter(|machine| machine.name() != former.name()).collect_array::<2>().ok_or("two machines stay")?;
    let [entrance, other] = survivors;
    let running = async |machines: &[&Machine]| -> Outcome<[usize; 2]> {
        Ok([copies(machines, "app:web/process:web").await?, copies(machines, "app:till/process:sell").await?].map(|counts| counts.into_iter().sum()))
    };
    let started = async || -> Outcome<[String; 2]> { Ok([entrance.query("postgres", STARTED).await?, other.query("postgres", STARTED).await?]) };
    let members = started().await?;
    assert_ne!(running(&[former]).await?, [0, 0], "no copy runs on {}, so nothing has to move once it is lost", former.name());

    undisturbed(async || selling.visit().await, selling.more(1)).await?;
    let (slow, start) = (incus.hold().await, Pause::after(0));
    let _supplier = incus.intercept(&start.point, changes_power)?;
    take_down(shop, former, Outage::PowerLoss).await?;
    let visitors = async || -> Outcome {
        let (served, sold) = tokio::join!(timeout(PATIENCE, eventually(async || page(entrance).await)), selling.visit());
        served.map_err(|elapsed| format!("a visitor who tries again gets no page: {elapsed}"))??;
        sold?;
        Ok((!is_primary(former).await).ok_or("the server that lost its power writes again")?)
    };
    let is_lost = async || -> Outcome<bool> { Ok(matches!(lost_machines::status(shop, former.name()).await?.availability, Availability::Lost { .. })) };
    let recovering = async {
        requested(shop, start).await?;
        let successor = primaries(shop).await;
        assert_eq!((is_lost().await?, successor.len()), (true, 1), "a standby writes before the server may start: {successor:?}");
        shop.until(WITHIN, async || running(&survivors).await, |running| *running == [2, 2]).await.map_err(|error| format!("copies beside the lost machine: {error}"))?;
        selling.more(1).await?;
        assert!(is_lost().await?, "a deployment that has to leave the lost machine out");
        shop.converge().await.map_err(|error| format!("a deployment while a machine is lost: {error}"))?;
        drop(slow);
        lost_machines::until(shop, former.name(), |status| status.availability == Availability::Active && status.stage.is_none()).await?;
        selling.more(1).await?;
        Ok::<_, Box<dyn Error>>(successor)
    };
    let successor = undisturbed(visitors, recovering).await?;

    page(former).await?;
    assert_eq!(primaries(shop).await, successor, "the former writer follows its successor");
    let writer = survivors.into_iter().find(|machine| successor.contains(&machine.name())).ok_or("no database server writes")?;
    writer.until("postgres", FOLLOWED).await?;
    let timelines = selling.sales.borrow().iter().map(|sale| sale.timeline).dedup().collect_vec();
    assert_eq!((timelines, &selling.told() - &sales_of(writer).await?), (vec![1, 2], BTreeSet::new()), "visitors met one writer after the other, and no sale they were told of is lost");
    let plan = shop.review().await?;
    assert_eq!((running(&shop.machines.each_ref()).await?, plan.interruptions()), ([2, 2], BTreeMap::new()), "every machine has the active release, and none a copy too many");
    assert_eq!(started().await?, members, "the servers that stayed ran through all of it");
    Ok(())
}
