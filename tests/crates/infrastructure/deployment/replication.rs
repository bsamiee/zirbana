use core::error::Error;
use std::collections::BTreeSet;

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::environment::Environment;
use zirbana::reference::Address;
use zirbana::{Project, project::Version};
use zirbana_accounts_tests::Answers;
use zirbana_deployment::continuity::failover::{Due, Silence};
use zirbana_deployment::definition::disclosure::Kept;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::inspect;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::availability::{Confirmation, Evidence};
use zirbana_deployment::state::release::Replica;
use zirbana_deployment::state::replication::Replication;
use zirbana_deployment::state::volumes::{AnonymousVolume, MountPoint};
use zirbana_deployment::state::work::failover::{Cause, Takeover};
use zirbana_deployment::state::work::lifecycle::{LossStage, MachineLoss};
use zirbana_deployment::state::work::{Infrastructure, Receipt, Work};
use zirbana_postgres::replication::{Loss, Promotion};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;

use crate::environments::{Checkout, WithImage, served_image};
use crate::plan::{certified, supplied, vps_catalog};

// --- [FIXTURES] ------------------------------------------------------------------------

const LOST: Timestamp = Timestamp::UNIX_EPOCH;

enum Answer {
    Nothing,
    Choice(&'static str),
    Takeover(u64),
}

fn declared(standbys: &Value) -> Result<Environment, Box<dyn Error>> {
    let machines = ["web", "db"].map(|name| json!({ "id": format!("machine:{name}"), "capacity": { "ssh": { "host": format!("{name}.example.com") } } }));
    let instance = json!({ "id": "instance:ledger", "service": "postgres", "standbys": standbys });
    let document = json!({ "schema": Version::VERSION, "backend": "shop", "environments": [{ "id": "environment:production", "machines": machines, "instances": [instance] }] });
    Ok(Project::from_json(&serde_json::to_vec(&document)?)?.into_document().environments.into_iter().next().ok_or("no environment")?)
}

fn opened(address: &str, work: Work, receipt: Option<Receipt>, at: Timestamp) -> Result<Record<Infrastructure>, Box<dyn Error>> {
    let mut record = Record::<Infrastructure>::default();
    record.intend(&address.parse()?, Action::Run, work, receipt, None)?;
    record.latest.iter_mut().for_each(|request| request.at = at);
    Ok(record)
}

fn replicated() -> Result<Snapshot, Box<dyn Error>> {
    let ownership = json!({ "category": "postgres", "engine": { "postgres": { "installation": { "spatial": false }, "system": 7 } }, "declared": "instance:ledger", "shares": {} });
    let [writer, standby] = ["web", "db"].map(|slot| json!({ "ports": {}, "slot": slot }));
    let held = json!({ "secrets": {}, "shares": {}, "ownership": ownership, "members": { "machine:web": writer, "machine:db": standby } });
    let mut state = Snapshot::default();
    state.services = serde_path_to_error::deserialize(json!({ "instances": { "ledger": held } }))?;
    state.writers.insert("instance:ledger".parse()?, Replication::new("machine:web".parse()?, "7-1-0/1000000".parse()?));
    Ok(state)
}

fn without_its_writer() -> Result<Snapshot, Box<dyn Error>> {
    let loss = MachineLoss { since: LOST, confirmation: Confirmation::Supplier { reason: "terminated".to_owned() }, abandons: None, resumes: None };
    let mut state = replicated()?;
    state.operations.insert("machine:web".parse()?, opened("operation/machine:web", loss.into(), Some(LossStage::Fencing.into()), LOST)?);
    Ok(state)
}

fn takeover(cause: Cause, max_lag: u64) -> Result<Takeover, Box<dyn Error>> { Ok(Takeover { former: "machine:web".parse()?, cause, max_lag }) }

fn rejected(cause: Cause, at: Timestamp) -> Result<Record<Infrastructure>, Box<dyn Error>> {
    let mut record = opened("operation/instance:ledger", takeover(cause, 0)?.into(), None, LOST)?;
    record.reject("no member can take over".to_owned());
    record.latest.iter_mut().flat_map(|request| &mut request.outcome).for_each(|outcome| outcome.at = at);
    Ok(record)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_failover_keeps_what_the_former_writer_lost_and_drops_the_quorum_of_its_timeline() -> Result<(), Box<dyn Error>> {
    let quorum = json!({ "timeline": 3, "voters": ["db"], "synchronous": 1 });
    let recorded = serde_path_to_error::deserialize::<_, Replication>(json!({ "writer": "machine:web", "system": 7, "timeline": 3, "quorum": quorum }))?;
    let promotion = Promotion { member: "db".parse()?, former: "web".parse()?, end: "7-3-0/5000000".parse()?, position: "7-4-0/5000060".parse()?, loss: Loss::Nothing };
    let promoted = recorded.promoted("machine:db".parse()?, &promotion, Evidence::Halted, Timestamp::UNIX_EPOCH);
    let failover = json!({ "former": "machine:web", "divergence": "7-3-0/05000000", "loss": "nothing", "evidence": { "kind": "halted" }, "at": Timestamp::UNIX_EPOCH });
    assert_eq!(serde_json::to_value(&promoted)?, json!({ "writer": "machine:db", "system": 7, "timeline": 4, "failovers": [failover] }));
    Ok(())
}

#[rstest]
#[case::lossless(json!({ "count": 1, "synchronous": 1 }), None, Some(0))]
#[case::max_lag(json!({ "count": 1, "failover": { "maxLag": "16 MB" } }), None, Some(16_000_000))]
#[case::manual(json!({ "count": 1 }), None, None)]
#[case::refused_since_the_loss(json!({ "count": 1, "synchronous": 1 }), Some(SignedDuration::from_secs(1)), None)]
#[case::refused_in_an_earlier_loss(json!({ "count": 1, "synchronous": 1 }), Some(SignedDuration::from_secs(-1)), Some(0))]
fn a_lost_writer_is_replaced_where_its_policy_allows_it(#[case] standbys: Value, #[case] refused: Option<SignedDuration>, #[case] max_lag: Option<u64>) -> Result<(), Box<dyn Error>> {
    let (environment, mut state) = (declared(&standbys)?, without_its_writer()?);
    if let Some(since) = refused {
        state.operations.insert("instance:ledger".parse()?, rejected(Cause::MachineLoss, LOST + since)?);
    }
    let due = Due::of(&state, &environment, &"ledger".parse()?, None);
    match max_lag {
        Some(max_lag) => assert_eq!(due, [Due::Takeover { former: "machine:web".parse()?, work: Some(takeover(Cause::MachineLoss, max_lag)?) }], "with `standbys` {standbys}"),
        None => assert!(matches!(due.as_slice(), [Due::Decision(_)]), "{due:?} where a person has to choose"),
    }
    Ok(())
}

#[rstest]
#[case::lossless(json!({ "count": 1, "synchronous": 1 }), 2, None, None, Answer::Takeover(0))]
#[case::max_lag(json!({ "count": 1, "failover": { "maxLag": "16 MB" } }), 2, None, None, Answer::Takeover(16_000_000))]
#[case::manual(json!({ "count": 1 }), 2, None, None, Answer::Choice("leaves the choice to you"))]
#[case::heard_a_minute_before(json!({ "count": 1, "synchronous": 1 }), 1, None, None, Answer::Nothing)]
#[case::took_over_within_the_hour(json!({ "count": 1, "synchronous": 1 }), 2, Some(59), None, Answer::Choice("less than an hour before"))]
#[case::took_over_an_hour_before(json!({ "count": 1, "synchronous": 1 }), 2, Some(60), None, Answer::Takeover(0))]
#[case::refused_since_it_was_heard(json!({ "count": 1, "synchronous": 1 }), 2, None, Some(1), Answer::Choice("no member can take over"))]
#[case::refused_before_it_was_heard(json!({ "count": 1, "synchronous": 1 }), 2, None, Some(3), Answer::Takeover(0))]
fn a_writer_nobody_hears_on_a_running_machine_is_replaced_where_its_policy_allows_it(
    #[case] standbys: Value,
    #[case] silent: i64,
    #[case] took_over: Option<i64>,
    #[case] refusal: Option<i64>,
    #[case] answer: Answer,
) -> Result<(), Box<dyn Error>> {
    let (environment, mut state, at) = (declared(&standbys)?, replicated()?, LOST + SignedDuration::from_hours(24));
    let before = |minutes| at - SignedDuration::from_mins(minutes);
    if let Some(minutes) = took_over {
        let promotion = Promotion { member: "web".parse()?, former: "db".parse()?, end: "7-1-0/1000000".parse()?, position: "7-2-0/1000060".parse()?, loss: Loss::Nothing };
        let promoted = Replication::new("machine:db".parse()?, "7-1-0/1000000".parse()?).promoted("machine:web".parse()?, &promotion, Evidence::Halted, before(minutes));
        state.writers.insert("instance:ledger".parse()?, promoted);
    }
    if let Some(minutes) = refusal {
        state.operations.insert("instance:ledger".parse()?, rejected(Cause::Failure, before(minutes))?);
    }
    let due = Due::of(&state, &environment, &"ledger".parse()?, Some(Silence { since: before(silent), at }));
    match answer {
        Answer::Nothing => assert_eq!(due, [], "a server that may only start again"),
        Answer::Choice(reason) => assert!(matches!(due.as_slice(), [Due::Decision(told)] if told.contains(reason)), "{due:?} instead of `{reason}`"),
        Answer::Takeover(max_lag) => assert_eq!(due, [Due::Takeover { former: "machine:web".parse()?, work: Some(takeover(Cause::Failure, max_lag)?) }], "with `standbys` {standbys}"),
    }
    Ok(())
}

#[test]
fn a_deployment_keeps_the_member_of_a_lost_machine_in_its_server_and_changes_nothing_there() -> Result<(), Box<dyn Error>> {
    let ordered = json!({ "hostinger.vps": { "plan": "kvm-2", "dataCenter": 9, "order": { "price": "kvm-2-usd-1m", "template": 1 } } });
    let machines = [("machine:web", json!({ "ssh": { "host": "203.0.113.7" } })), ("machine:db", ordered)];
    let machines = machines.map(|(id, capacity)| json!({ "id": id, "capacity": capacity, "connection": { "identity": { "sshAgent": {} } } }));
    let production = json!({
        "id": "environment:production",
        "machines": machines,
        "networks": [{ "id": "network:main", "blocks": ["10.20.0.0/16"], "subnets": [{ "cidr": "10.20.1.0/24", "machines": ["machine:web", "machine:db"] }] }],
        "instances": [{ "id": "instance:ledger", "service": "postgres", "serves": ["app:shop"], "standbys": { "count": 1 } }]
    });
    let shop = json!({ "id": "app:shop", "source": { "image": { "reference": served_image("shop") } }, "resources": { "db": { "postgres": {} } }, "processes": { "serve": {} } });
    let document = json!({ "schema": Version::VERSION, "backend": "shop", "apps": [shop], "environments": [production] });
    let document = Project::from_json(&serde_json::to_vec(&document)?)?.into_document();

    let [server, member, certificate] = ["instance:ledger/runtime", "instance:ledger/machine:web", "instance:ledger/machine:web/certificate"].map(str::parse::<Address>);
    let (server, member, certificate) = (server?, member?, certificate?);
    let mut serving = opened("instance:ledger/runtime", Work::None, None, LOST)?;
    serving.latest.iter_mut().for_each(|request| request.dependencies = BTreeSet::from([certificate.clone()]));
    serving.complete(Outputs::default());
    let mut state = without_its_writer()?;
    state.writers.insert("instance:ledger".parse()?, Replication::new("machine:db".parse()?, "7-2-0/1000000".parse()?));
    state.records.extend([(server.clone(), serving), (certificate.clone(), certified("web.example.com")?)]);
    let replica = Replica { owner: "instance:ledger".parse()?, target: Some("machine:web".parse()?), number: None };
    state.volumes.anonymous.insert(MountPoint { replica, path: "/var/lib/postgresql".to_owned() }, AnonymousVolume { volume: "ledger".to_owned(), created: None });

    supplied(WithImage(Answers(vps_catalog)), async |_, _| {
        let checkout = Checkout::of(document)?;
        checkout.update(|held| *held = state).await?;
        let plan = inspect(&Run::new("plan", checkout.host.started), &checkout.document, &checkout.environment, &Apps::new(), &checkout.host, false).await?;
        let Some(Kept(changes)) = &plan.graph else { return Err(plan.to_string().into()) };
        let step = |address: &Address| changes.iter().find(|change| change.address == *address);
        let on = step(&server).and_then(|change| if let Work::Server(placed) = &change.work { Some(placed.on.clone()) } else { None });
        let members = ["machine:db", "machine:web"].map(str::parse).into_iter().collect::<Result<BTreeSet<_>, _>>()?;
        assert_eq!((on, step(&member), step(&certificate)), (Some(members), None, None), "{plan}");
        Ok(())
    })
}
