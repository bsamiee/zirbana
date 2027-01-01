use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::str::FromStr;
use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use zirbana::daemon::{HostDuty, MEMBER};
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts_tests::Outcome;
use zirbana_backup_tests::ArchiveStore;
use zirbana_declarations::{Backups, ContinuousArchiving, Failover, ResourceKind, Standbys, Visibility, app, backups, environment, external_zone, image, ingress, instance, place, postgres, route};
use zirbana_deployment::continuity::RecoverableInterval;
use zirbana_deployment::continuity::failover::reports::ClusterStatus;
use zirbana_deployment::continuity::recovery::data::Restored;
use zirbana_deployment::state::availability::{Availability, Evidence};
use zirbana_deployment::state::replication::Replication;
use zirbana_docker_tests::Outage;
use zirbana_postgres::replication::{Loss, Lsn};
use zirbana_provisioning::graph::Interruption;

use super::lost_machines::{FOLLOWED, STARTED, UNATTENDED, primaries, take_down, till};
use crate::support::deployment::{Deployment, HOST};
use crate::support::fixtures::{eventually, undisturbed};
use crate::support::machines::Machine;
use crate::support::programs::idle;
use crate::support::stores::bucket_of;
use crate::support::suppliers::Incus;
use crate::support::{BUSYBOX, Invocation, succeeded, variant};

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
    _held: (ArchiveStore, Incus),
    before: Replication,
    sales: RefCell<Vec<Sale>>,
}

impl Selling {
    async fn start(name: &str) -> Outcome<Self> {
        const SALE: &str = "begin; insert into sale default values returning number, timeline, pg_current_xact_id(); commit; \
            select pg_current_wal_flush_lsn(), to_json(clock_timestamp()) #>> '{}'";
        let (shop, stored) = Deployment::on(name, ["north", "south", "west"]).await?.with_shared_state().await?.with_archives().await?;
        let incus = Incus::serve(&shop).await?;
        let till = till(SALE);
        let sell = till.select("sell");
        let desk = app("desk", image(BUSYBOX)).resources("db", postgres()).processes("serve", idle());
        let ledger = instance(ResourceKind::Postgres, "ledger").serves([&till, &desk]).standbys(Standbys::new(2).failover(Failover::max_lag("16 MB")));
        let production =
            environment("production").machines(shop.machines.each_ref().map(|machine| incus.adopted(machine))).networks(shop.office()).zone(external_zone(HOST)).ingress(ingress(&shop.machines));
        let production = production.instances(ledger).routes(route(&sell).visibility(Visibility::Private).subdomain("till")).place(place(&sell).replicas(2)).backup(continuous(&stored));
        shop.deploy(&shop.backend().apps([&till, &desk]).environments(production)).await?;
        for machine in &shop.machines {
            shop.install_controller(machine).await?;
        }
        let before = status(&shop).await?.replication.ok_or("the server has no record of its standbys")?;
        Ok(Self { shop, _held: (stored, incus), before, sales: RefCell::default() })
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

pub(super) async fn recoverable<const MACHINES: usize>(shop: &Deployment<MACHINES>, is_reached: impl Fn(&RecoverableInterval) -> bool) -> Outcome {
    let listed = async || {
        let backups = shop.backups().await?;
        let is_listed = backups.servers().flat_map(|server| &server.intervals).any(&is_reached);
        Ok(is_listed.ok_or_else(|| format!("nobody can return there yet: {backups:?}"))?)
    };
    eventually(listed).await.map_err(|error| format!("{error}\n{}", shop.journals("*")).into())
}

pub(super) async fn status<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> Outcome<ClusterStatus> { shop.answer(&["database", "status", "production", "ledger"]).await }

async fn sales_of(server: &Machine) -> Outcome<BTreeSet<String>> { Ok(server.query("till_db", "select number, timeline from sale").await?.lines().map(str::to_owned).collect()) }

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn continuous(stored: &ArchiveStore) -> Backups { backups(bucket_of(stored).credential("ARCHIVE_DELETE")).continuous(ContinuousArchiving::new("7d").recovery_point_objective("1 min")) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_dropped_table_returns_as_it_was_with_every_sale_until_then_beside_a_plan_that_names_a_standby_somebody_stopped() -> Outcome {
    const DROP: &str = "insert into sale (timeline) values ('before');
        select to_json(clock_timestamp()) #>> '{}';
        insert into sale (timeline) values ('after');
        drop table sale";
    let selling = Selling::start("dropped").await?;
    let (shop, former) = (&selling.shop, selling.writer()?);
    let returning = async {
        selling.archived().await?;
        former.query("desk_db", "create table kept as select 'before' as word").await?;
        let told = selling.sales.borrow().iter().map(|sale| sale.row.clone()).collect::<BTreeSet<_>>();
        let instant = former.query("till_db", DROP).await?.parse::<Timestamp>()?;
        former.query("desk_db", "update kept set word = 'after'").await?;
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
        former.holds("desk_db", "word = 'before' from kept").await.map_err(|error| format!("both databases of the server return to one instant: {error}"))?;
        let replaced = retained.iter().map(|former| former.data.to_string()).collect::<BTreeSet<_>>();
        assert_eq!(replaced, ["ledger/desk_db", "ledger/till_db"].map(str::to_owned).into(), "what the restore replaced stays until somebody forgets it");
        let names = retained.iter().map(|former| format!("'{}'", former.location)).join(", ");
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
    let selling = Selling::start("continuity").await?;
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
        let Loss::AtLeast { until, at, .. } = failover.loss else { return Err(format!("a frozen server told nobody how far it wrote: {failover:?}").into()) };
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
        let writers = primaries(shop).await.into_iter().map(Machine::name).collect_vec();
        assert_eq!((writing, writers), (vec![&replication.writer], vec![successor.name()]), "the former writer follows its successor");
        let listed = divergences.iter().flat_map(|divergence| &divergence.commits).map(|commit| commit.transaction).collect::<BTreeSet<_>>();
        let unlisted = missing.iter().filter(|sale| !listed.contains(&sale.transaction)).collect_vec();
        assert_eq!(unlisted, Vec::<&&Sale>::new(), "once the former writer is back, the team reads each sale that only it had: {divergences:?}");
        recoverable(shop, |interval| interval.is_current && interval.timeline == replication.timeline).await?;

        let started = successor.query("postgres", STARTED).await?;
        super::lost_machines::until(shop, former.name(), |status| status.availability == Availability::Active && status.stage.is_none()).await?;
        shop.converge().await?;
        assert_eq!(successor.query("postgres", STARTED).await?, started, "no deployment after the failover restarted the new writer");
        Ok::<_, Box<dyn Error>>(())
    };
    undisturbed(async || selling.visit().await, replacing).await
}
