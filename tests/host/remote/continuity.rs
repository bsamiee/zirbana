use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use tokio::time::{sleep, timeout};
use zirbana::daemon::{HostDuty, MEMBER};
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::state::availability::Evidence;
use zirbana_deployment::state::replication::Replication;
use zirbana_deployment::state::work::continuity::FormerData;
use zirbana_docker_tests::Outage;
use zirbana_object_storage::REGION;
use zirbana_postgres::docker::Commit;
use zirbana_postgres::replication::{Loss, Lsn};
use zirbana_provisioning::graph::Interruption;

use super::lost_machines::{HOST, UNATTENDED, impatient, primaries, routed, till};
use crate::support::checkout::with;
use crate::support::deployment::{Deployment, Plan, eventually, internet, undisturbed};
use crate::support::machines::Machine;
use crate::support::stores::archive_store_on;
use crate::support::suppliers::Incus;
use crate::support::{succeeded, variant};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Deserialize)]
struct Archives {
    #[serde(default)]
    continuous: Vec<ServerArchive>,
}

#[derive(Debug, Deserialize)]
struct ServerArchive {
    intervals: Vec<Interval>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Interval {
    pub(super) from: Timestamp,
    pub(super) until: Timestamp,
    pub(super) is_current: bool,
}

#[derive(Debug, Deserialize)]
struct Returned {
    retained: Vec<FormerData>,
}

#[derive(Debug, Deserialize)]
struct Status {
    replication: Replication,
    members: Vec<Member>,
    #[serde(default)]
    divergences: Vec<Divergence>,
}

#[derive(Debug, Deserialize)]
struct Member {
    machine: Id<{ Kind::Machine }>,
    writes: bool,
    silent: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Divergence {
    machine: Id<{ Kind::Machine }>,
    commits: Vec<Commit>,
}

// --- [SALES]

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

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn unattended<T, const MACHINES: usize>(shop: &Deployment<MACHINES>, visit: impl AsyncFn() -> Outcome<T>) -> Outcome<T> {
    let mut last = None;
    let reaching = async {
        loop {
            match visit().await {
                Ok(reached) => break reached,
                Err(failure) => last = Some(failure),
            }
            sleep(Duration::from_millis(250)).await;
        }
    };
    let reached = timeout(UNATTENDED, reaching).await;
    Ok(reached.map_err(|elapsed| format!("{elapsed}: {last:?}\n{}", shop.controller_journals()))?)
}

pub(super) async fn recoverable<const MACHINES: usize>(shop: &Deployment<MACHINES>, is_reached: impl Fn(&Interval) -> bool) -> Outcome {
    let listed = async || {
        let archives: Archives = shop.answer(&["backup", "list", "production"]).await?;
        let is_listed = archives.continuous.iter().flat_map(|server| &server.intervals).any(&is_reached);
        Ok(is_listed.ok_or_else(|| format!("nobody can return there yet: {archives:?}"))?)
    };
    eventually(listed).await
}

async fn status<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> Outcome<Status> { shop.answer(&["database", "status", "production", "ledger"]).await }

async fn sales_of(server: &Machine) -> Outcome<BTreeSet<String>> { Ok(server.query("till_db", "select number, timeline from sale").await?.lines().map(str::to_owned).collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_dropped_table_returns_as_it_was_and_after_the_loss_of_its_writer_a_team_knows_the_fate_of_every_sale() -> Outcome {
    const SELL: &str = "app:till/process:sell";
    const SALE: &str = "begin; insert into sale default values returning number, timeline, pg_current_xact_id(); commit; \
        select pg_current_wal_flush_lsn(), to_json(clock_timestamp()) #>> '{}'";
    const DROP: &str = "insert into sale (timeline) values ('before');
        select to_json(clock_timestamp()) #>> '{}';
        insert into sale (timeline) values ('after');
        drop table sale";
    const STOP_SENDING: &str = r#"copy (select pid from pg_stat_replication) to program 'xargs sh -c ''kill -STOP "$@"'' sh'"#;
    const FOLLOWERS: &str = "select count(*) from pg_stat_replication where state = 'streaming'";
    const STARTED: &str = "select pg_postmaster_start_time()";
    let mut shop = Deployment::on("continuity", ["north", "south", "west"]).await?.with_shared_state().await?;
    let (endpoint, [_, [(_, id), (_, secret)]], _joined) = archive_store_on(&shop.network, "archives").await?;
    shop.credentials.extend([("S3_ACCESS_KEY_ID", id), ("S3_SECRET_ACCESS_KEY", secret)].map(|(name, value)| (name.to_owned(), value.to_owned())));
    let incus = Incus::serve(&shop).await?;
    let environment = json!({
        "machines": shop.machines.each_ref().map(|machine| impatient(incus.declaration(machine, "adopt"))).as_slice(),
        "networks": shop.networks(),
        "instances": [{ "id": "instance:ledger", "service": "postgres", "serves": ["app:till"], "standbys": { "count": 2, "failover": { "maxLag": "16 MB" } } }],
        "place": [{ "workload": SELL, "replicas": 2 }],
        "backup": {
            "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } },
            "continuous": { "keep": "7d", "recoveryPointObjective": "1 min" }
        }
    });
    let routes = json!([{ "target": SELL, "visibility": "private", "subdomain": "till" }]);
    shop.define(&json!([till(SALE)]), &with(environment, &routed(&["machine:north", "machine:south", "machine:west"], &routes)))?;
    shop.converge().await?;
    for machine in &shop.machines {
        shop.install_controller(machine).await?;
    }

    let machine = |id: &Id<{ Kind::Machine }>| shop.machines.iter().find(|machine| id.name().as_ref() == machine.name()).ok_or_else(|| format!("no machine of the case is {id}"));
    let before = status(&shop).await?.replication;
    let former = machine(&before.writer)?;
    let entrance = shop.machines.iter().find(|machine| machine.name() != former.name()).ok_or("two machines stay")?;
    let sales = RefCell::new(Vec::new());
    let sell = async || -> Outcome {
        let sale = entrance.served(&format!("till.{HOST}")).await?.parse::<Sale>()?;
        sales.borrow_mut().push(sale);
        Ok(())
    };
    let more_sales = async |count: usize| {
        let sold = sales.borrow().len();
        eventually(async || Ok((sales.borrow().len() >= sold + count).ok_or("nobody can buy")?)).await
    };
    let visitors = async || -> Outcome {
        drop(sell().await);
        Ok(())
    };

    let returning = async {
        more_sales(1).await?;
        let unit = format!("{}{}.service", service_prefix(&shop.project), HostDuty::BaseBackup);
        former.exec(&["systemctl", "start", "--no-block", &unit])?;
        let journal = || former.exec(&["journalctl", "--no-pager", "--lines=30", "--unit", &unit]).unwrap_or_else(|error| error.to_string());
        recoverable(&shop, |interval| interval.is_current).await.map_err(|error| format!("{error}\n{}", journal()))?;
        more_sales(1).await?;

        let told = sales.borrow().iter().map(|sale| sale.row.clone()).collect::<BTreeSet<_>>();
        let instant = former.query("till_db", DROP).await?.parse::<Timestamp>()?;
        recoverable(&shop, |interval| (interval.from..=interval.until).contains(&instant)).await?;
        let restore = ["backup", "restore", "--json", "production", "ledger", "--at", &instant.to_string(), "--apply"];
        let restored = timeout(UNATTENDED, shop.engine(&restore).envs(internet()).output()).await??;
        let Returned { retained } = variant(succeeded(restored)?.as_bytes())?;
        drop(sales.take());
        more_sales(1).await?;

        let marks = former.query("till_db", "select timeline from sale where timeline in ('before', 'after')").await?;
        assert_eq!(
            (marks.as_str(), &told - &sales_of(former).await?),
            ("before", BTreeSet::new()),
            "the table is as it was at {instant}: with each sale a visitor was told of until then, and none that came later"
        );
        let kept = retained.iter().exactly_one().map_err(|found| format!("{} former databases stay", found.count()))?;
        let is_there = former.query("postgres", &format!("select count(*) from pg_database where datname = '{}'", kept.location)).await?;
        assert_eq!((kept.data.to_string().as_str(), is_there.as_str()), ("ledger/till_db", "1"), "what the restore replaced stays until somebody forgets it");
        Ok::<_, Box<dyn Error>>(())
    };
    undisturbed(&visitors, returning).await?;

    let replacing = async {
        let leader = shop.controllers().await?.leader;
        let switched = former.query("postgres", "select pg_switch_wal()").await?;
        let level = async || {
            let standbys = former.query("postgres", &format!("select count(*) from pg_stat_replication where flush_lsn >= '{switched}'")).await?;
            Ok((standbys == "2").ok_or_else(|| format!("{standbys} standbys have the log of the writer until {switched}"))?)
        };
        eventually(level).await?;
        former.query("postgres", STOP_SENDING).await?;
        more_sales(2).await?;
        drop(former.interrupt(Outage::Freeze).await?);
        if leader.is_some_and(|leader| leader.as_ref() == former.name()) {
            shop.expire_claims().await?;
        }

        let taken_over = unattended(&shop, async || {
            let status = status(&shop).await?;
            Ok((status.replication.writer != before.writer).then_some(status.replication).ok_or("no standby has taken over")?)
        });
        let replication = taken_over.await?;
        more_sales(1).await?;
        let successor = machine(&replication.writer)?;
        let told = sales.borrow().clone();
        let recorded = sales_of(successor).await?;
        let failover = replication.failovers.iter().exactly_one().map_err(|failovers| format!("{} failovers after the loss of one writer", failovers.count()))?;
        assert_eq!(failover.former, before.writer, "the team reads which server was replaced");
        assert_matches!(failover.evidence, Evidence::Off { .. }, "a standby writes once the supplier has the frozen server off");
        let Loss::AtLeast { until, at, .. } = failover.loss else { return Err(format!("a frozen server told nobody how far it wrote: {failover:?}").into()) };
        let is_named = |sale: &Sale| sale.timeline == before.timeline && sale.position > failover.divergence.lsn && (sale.position <= until.lsn || sale.at > at);
        let missing = told.iter().filter(|sale| !recorded.contains(&sale.row)).collect::<Vec<_>>();
        assert!(!missing.is_empty(), "no standby had the last sales of the frozen server, yet none is missing: {failover:?}");
        assert_eq!(missing, told.iter().filter(|sale| is_named(sale)).collect::<Vec<_>>(), "the sales that are missing are those the failover names as lost or uncertain: {failover:?}");

        let returned = unattended(&shop, async || {
            let status = status(&shop).await?;
            let answering = status.members.iter().filter(|member| member.silent.is_none()).count();
            let followers = successor.query("postgres", FOLLOWERS).await?;
            let is_back = answering == shop.machines.len() && followers == "2" && status.divergences.iter().any(|divergence| divergence.machine == before.writer);
            is_back.ok_or_else(|| format!("{followers} standbys follow, and the former writer is not back: {status:?}"))?;
            Ok(status)
        });
        let Status { members, divergences, .. } = returned.await?;
        let writing = members.iter().filter(|member| member.writes).map(|member| &member.machine).collect::<Vec<_>>();
        let writers = primaries(&shop).await.into_iter().map(Machine::name).collect::<Vec<_>>();
        assert_eq!((writing, writers), (vec![&replication.writer], vec![successor.name()]), "the former writer follows its successor");
        let listed = divergences.iter().flat_map(|divergence| &divergence.commits).map(|commit| commit.transaction).collect::<BTreeSet<_>>();
        let unlisted = missing.iter().filter(|sale| !listed.contains(&sale.transaction)).collect::<Vec<_>>();
        assert_eq!(unlisted, Vec::<&&Sale>::new(), "once the former writer is back, the team reads each sale that only it had: {divergences:?}");

        let duty = format!("{}ledger.{MEMBER}.service", service_prefix(&shop.project));
        let member = format!("instance:ledger/{}", before.writer).parse::<Address>()?;
        let started = successor.query("postgres", STARTED).await?;
        shop.converge().await?;
        former.exec(&["systemctl", "stop", &duty])?;
        let plan: Plan = shop.answer(&["plan", "production"]).await?;
        let drifted = plan.differences(&member).into_iter().filter(|field| field.is_drifted()).map(|field| field.name.as_str()).collect::<Vec<_>>();
        assert_eq!((plan.interruptions().get(&member), drifted), (Some(&Interruption::None), vec!["process"]), "a plan names the unit of a standby that somebody stopped");
        shop.converge().await?;
        let attended = former.exec(&["systemctl", "is-active", &duty])?;
        assert_eq!((attended.as_str(), successor.query("postgres", STARTED).await?), ("active", started), "the unit runs again, and no deployment after the failover restarted the new writer");
        Ok::<_, Box<dyn Error>>(())
    };
    undisturbed(&visitors, replacing).await
}
