use core::assert_matches;
use core::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::errors::Subject;
use zirbana::project::{Document, DocumentError};
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts_tests::{Loss, Outcome, Shelf, swept};
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::{Apps, Proposal};
use zirbana_deployment::rollout::Applied;
use zirbana_deployment::{Cancel, DeploymentError};
use zirbana_faults::Fault;
use zirbana_provisioning::execution::{self, ChangeError};
use zirbana_provisioning::record::{Record, Request};
use zirbana_registry::sha256;
use zirbana_state::StateFailure;

use crate::supplier::{Answer, IMAGE, Studio, digitalocean, id, joined, machine, named, supplied};

// --- [VALUES] --------------------------------------------------------------------------

const KINDS: [&str; 7] = ["droplets", "firewalls", "reserved_ips", "snapshots", "volumes", "vpc_peerings", "vpcs"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Operation {
    Create,
    Adopt,
    Change,
    Remove,
    Leave,
}

impl Operation {
    const fn writes(self) -> &'static [&'static str] {
        match self {
            Self::Create => &[
                "POST droplets",
                "POST firewalls",
                "POST firewalls",
                "POST reserved_ips",
                "POST snapshots",
                "POST tags",
                "POST tags",
                "POST volumes",
                "POST volumes",
                "POST vpc_peerings",
                "POST vpcs",
                "POST vpcs",
                "assign reserved_ips",
                "attach volumes",
            ],
            Self::Adopt => &["POST resources", "POST resources", "POST tags", "POST tags", "power_on droplets", "resize droplets", "resize volumes"],
            Self::Change => &["attach volumes", "detach volumes", "resize volumes", "snapshot droplets"],
            Self::Remove => &["DELETE droplets", "DELETE reserved_ips", "DELETE snapshots", "DELETE volumes", "shutdown droplets"],
            Self::Leave => &["DELETE firewalls", "DELETE firewalls", "DELETE vpc_peerings", "DELETE vpcs", "DELETE vpcs"],
        }
    }

    fn document(self, studio: &Studio<'_>) -> Result<Document, DocumentError> {
        let [web, spare] = ["web", "spare"].map(|name| machine(name, json!({ "image": "debian-13-x64" })));
        let stated = match self {
            Self::Create => json!({
                "machines": [web],
                "disks": [disk("data", "web", 20), detached(joined(disk("copy", "web", 20), json!({ "snapshot": "snapshot:first" })))],
                "snapshots": [{ "id": "snapshot:first", "source": "disk:data" }],
                "addresses": [{ "id": "address:entry", "on": "machine:web" }],
                "networks": networks(),
            }),
            Self::Adopt => json!({
                "machines": [joined(machine("old", json!({ "size": "s-2vcpu-2gb" })), json!({ "adopt": "1" }))],
                "disks": [detached(joined(disk("ledger", "old", 30), json!({ "adopt": "2" })))],
            }),
            Self::Change => json!({ "machines": [web, spare], "disks": [disk("data", "spare", 37)], "images": [{ "id": "image:golden", "machine": "machine:web" }] }),
            Self::Remove => {
                let capacity = machine("old", json!({}))["capacity"].clone();
                json!({ "retireMachines": [{ "machine": "machine:old", "capacity": capacity, "providerId": "1", "storage": "delete" }] })
            }
            Self::Leave => json!({}),
        };
        studio.declared(&json!([]), stated)
    }

    async fn stage(self, studio: &Studio<'_>) -> Outcome {
        studio.internet.reset().await?;
        let server = json!({ "name": "old", "region": "fra1", "status": "off", "tags": [] });
        match self {
            Self::Create => (),
            Self::Adopt => {
                drop(studio.supplier.put("droplets", &server).await);
                drop(studio.supplier.put("volumes", &json!({ "name": "ledger", "region": "fra1", "size_gigabytes": 20, "tags": [] })).await);
            }
            Self::Change => {
                let machines = ["web", "spare"].map(|name| machine(name, json!({ "image": "debian-13-x64" })));
                studio.apply(&studio.declared(&json!([]), json!({ "machines": machines, "disks": [disk("data", "web", 20)] }))?).await?;
                let web = studio.state().await?.held(&"machine:web".parse()?)?.ok_or("the server is not recorded")?;
                studio.supplier.edit(&format!("droplets/{}", web.identity.id), &json!({ "status": "off" })).await.ok_or("the server is gone")?;
            }
            Self::Remove => {
                drop(studio.supplier.put("droplets", &server).await);
                let stated = json!({
                    "machines": [joined(machine("old", json!({})), json!({ "adopt": "1" }))],
                    "disks": [detached(disk("data", "old", 20))],
                    "snapshots": [{ "id": "snapshot:first", "source": "disk:data" }],
                    "addresses": [{ "id": "address:entry", "on": "machine:old", "detached": true }],
                });
                studio.apply(&studio.declared(&json!([]), stated)?).await?;
                withdrawn(studio).await?;
            }
            Self::Leave => {
                studio.apply(&studio.declared(&json!([]), json!({ "networks": networks() }))?).await?;
                withdrawn(studio).await?;
            }
        }
        Ok(())
    }

    async fn run(self, studio: &Studio<'_>, document: &Document) -> Outcome<Vec<(Address, Uuid)>> {
        match self {
            Self::Create | Self::Change => Ok(unresolved(&studio.apply(document).await?)),
            Self::Adopt => {
                studio.repair(document).await?;
                Ok(unresolved(&studio.apply(document).await?))
            }
            Self::Remove | Self::Leave => {
                studio.destroy(document, &["disk:data", "snapshot:first"]).await?;
                Ok(Vec::new())
            }
        }
    }

    async fn finished(self, studio: &Studio<'_>) -> Outcome<Vec<String>> {
        let document = self.document(studio)?;
        settled(studio, &document, async || self.run(studio, &document).await).await?;
        let (ended, sent) = (ending(studio).await?, studio.supplier.writes());
        self.run(studio, &document).await?;
        assert_eq!(studio.supplier.writes(), sent, "{self:?} is done, and another run writes");
        assert_eq!(ending(studio).await?, ended, "{self:?} is done, and another run changes what stands");
        Ok(ended)
    }

    async fn uninterrupted(self, studio: &Studio<'_>) -> Outcome<Vec<String>> {
        self.stage(studio).await?;
        let earlier = studio.supplier.writes().len();
        assert_eq!(self.run(studio, &self.document(studio)?).await?, Vec::new(), "{self:?} asks nobody to settle a request");
        assert_eq!(studio.supplier.writes().into_iter().skip(earlier).sorted().collect::<Vec<_>>(), self.writes(), "{self:?} orders each part once");
        self.finished(studio).await
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DECLARATIONS]

fn disk(name: &str, on: &str, gibibytes: u64) -> Value { json!({ "id": format!("disk:{name}"), "on": format!("machine:{on}"), "size": format!("{gibibytes}GiB") }) }

fn detached(disk: Value) -> Value { joined(disk, json!({ "detached": true })) }

fn networks() -> Value {
    let provider = json!({ "digitalocean.vpc": { "region": "fra1" } });
    json!([
        { "id": "network:apps", "blocks": ["10.20.0.0/16"], "peers": ["network:data"], "provider": provider },
        { "id": "network:data", "blocks": ["10.30.0.0/16"], "provider": provider },
    ])
}

fn holding(studio: &Studio<'_>, disks: &[Value]) -> Result<Document, DocumentError> { studio.declared(&json!([]), json!({ "machines": [machine("site", json!({}))], "disks": disks })) }

fn sized(studio: &Studio<'_>, gibibytes: u64) -> Result<Document, DocumentError> { holding(studio, &[detached(disk("data", "site", gibibytes))]) }

fn disowned(object: Value) -> Option<Value> { Some(joined(object, json!({ "tags": [format!("owning-request:{}", Uuid::from_u128(7))] }))) }

// --- [OUTCOMES]

fn unresolved(applied: &Applied) -> Vec<(Address, Uuid)> {
    let requests = applied.outcome.failures.iter().filter_map(|failure| {
        let cause = if let DeploymentError::At { source, .. } = failure { source.as_ref() } else { failure };
        match cause {
            DeploymentError::Change(ChangeError { address, request: Some(request), fault: execution::Fault::Unresolved(_) }) => Some((address.clone(), *request)),
            _ => None,
        }
    });
    requests.collect()
}

fn unfinished(applied: &Applied) -> BTreeSet<Address> {
    let failed = applied.outcome.failures.iter().filter_map(|failure| match failure {
        DeploymentError::At { subject: Subject::Declared(address), .. } | DeploymentError::Change(ChangeError { address, .. }) => Some(address),
        _ => None,
    });
    failed.chain(applied.outcome.withheld.keys()).cloned().collect()
}

async fn withdrawn(studio: &Studio<'_>) -> Outcome {
    let applied = studio.apply(&studio.empty()?).await?;
    assert!(applied.outcome.failures.is_empty(), "nothing is declared, and the run fails: {:?}", applied.outcome.failures);
    Ok(())
}

async fn settled(studio: &Studio<'_>, document: &Document, run: impl AsyncFn() -> Outcome<Vec<(Address, Uuid)>>) -> Outcome {
    loop {
        let unanswered = run().await?;
        if unanswered.is_empty() {
            break Ok(());
        }
        let recorded = studio.recorded().await?;
        for (address, request) in unanswered {
            let reserved = studio.supplier.all("reserved_ips").await;
            let made = reserved.iter().map(id).find(|ip| address.kind() == Kind::Address && !recorded.contains_key(ip));
            let decided = studio.decide(document, request, made.as_deref()).await?;
            assert_eq!(decided.pending, None, "{address} is settled as {made:?}");
        }
    }
}

async fn record(studio: &Studio<'_>, address: &str) -> Outcome<Record<Address>> { Ok(studio.state().await?.record(&address.parse()?).cloned().unwrap_or_default()) }

async fn open(studio: &Studio<'_>, address: &str) -> Outcome<Request<Address>> { Ok(record(studio, address).await?.open().cloned().ok_or("no request is open")?) }

async fn ending(studio: &Studio<'_>) -> Outcome<Vec<String>> {
    let (state, recorded) = (studio.state().await?, studio.recorded().await?);
    let of = |references: &Value| named(references).iter().map(|native| recorded.get(native).map(ToString::to_string)).collect::<Vec<_>>();
    let mut ended = Vec::new();
    for kind in KINDS {
        let held = studio.supplier.all(kind).await;
        ended.extend(held.iter().map(|object| {
            let address = recorded.get(&id(object)).map(ToString::to_string);
            let uses = [&object["droplet_ids"], &object["droplet"]["id"], &object["resource_id"], &object["vpc_ids"]].map(of);
            json!([kind, address, uses, object["size_gigabytes"], object["size_slug"], object["status"]]).to_string()
        }));
    }
    let standing = state.records.iter().filter(|(_, record)| !record.is_vacant());
    ended.extend(standing.map(|(address, record)| format!("{address} stands: {}, open: {}", record.standing.is_some(), record.open().is_some())));
    ended.sort();
    Ok(ended)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [INTERRUPTIONS]

#[rstest]
fn an_operation_cut_at_any_write_is_finished_by_the_next_run(
    #[values(Operation::Create, Operation::Adopt, Operation::Change, Operation::Remove, Operation::Leave)] operation: Operation,
    #[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Outcome {
    supplied(digitalocean(), async |studio| {
        let whole = operation.uninterrupted(studio).await?;
        swept(fault, async |line| {
            operation.stage(studio).await?;
            let document = operation.document(studio)?;
            drop(studio.internet.losing_writes(line, Loss::Closed, line.until_killed(operation.run(studio, &document))).await);
            assert_eq!(operation.finished(studio).await?, whole, "{operation:?} cut by {line}");
            Ok(())
        })
        .await
    })
}

#[test]
fn a_stopped_run_closes_the_order_it_never_sent_and_a_corrected_one_goes_out() -> Outcome {
    supplied(digitalocean(), async |studio| {
        let stopping = CancellationToken::new();
        studio.supplier.hide("volumes", Answer::Stopping(stopping.clone()));
        let run = Run::new("apply", Timestamp::now()).with_cancellation(stopping);
        let stopped = studio.applied(run, &sized(studio, 20)?, &Apps::new()).await?.outcome.failures;
        assert!(stopped.iter().any(|failure| matches!(failure, DeploymentError::Ended { cancel: Cancel::Requested, .. })), "the run says that it was stopped: {stopped:?}");
        let closed = record(studio, "disk:data").await?.latest.ok_or("the request is not recorded")?;
        assert_matches!((closed.receipt, closed.outcome, studio.supplier.writes().as_slice()), (None, Some(Err(_)), []));

        studio.supplier.show();
        studio.apply(&sized(studio, 37)?).await?;
        let sizes = studio.supplier.all("volumes").await.into_iter().map(|volume| volume["size_gigabytes"].clone()).collect::<Vec<_>>();
        assert_eq!(sizes, [37]);
        Ok(())
    })
}

// --- [EVIDENCE]

#[rstest]
#[case::absent_after_a_lost_reply(20, None, "volumes", Answer::Shown(|_| None))]
#[case::unreadable_after_a_lost_reply(20, None, "volumes", Answer::Forbidden)]
#[case::marked_by_another_owner(20, None, "volumes", Answer::Shown(disowned))]
#[case::absent_after_its_reply(20, Some("volumes/"), "volumes/", Answer::Shown(|_| None))]
#[case::growing_still(37, Some("actions/"), "actions/", Answer::Shown(|action| Some(joined(action, json!({ "status": "in-progress" })))))]
#[case::another_action(37, Some("actions/"), "actions/", Answer::Shown(|action| Some(joined(action, json!({ "id": 7 })))))]
fn an_order_stays_open_until_its_own_object_and_action_answer(#[case] size: u64, #[case] unread: Option<&str>, #[case] part: &str, #[case] answer: Answer) -> Outcome {
    supplied(digitalocean(), async |studio| {
        let (data, document) = ("disk:data".parse::<Address>()?, sized(studio, size)?);
        if size > 20 {
            studio.apply(&sized(studio, 20)?).await?;
        }
        match unread {
            Some(part) => studio.supplier.hide(part, Answer::Forbidden),
            None => studio.supplier.garble(true),
        }
        studio.apply(&document).await?;
        studio.supplier.garble(false);
        studio.supplier.show();
        studio.supplier.hide(part, answer);

        let (pending, sent) = (open(studio, "disk:data").await?, studio.supplier.writes());
        assert_matches!(studio.repair(&document).await?.resources.get(&data), Some(Err(_)));
        let other = studio.apply(&sized(studio, 53)?).await?.outcome.failures;
        assert!(other.iter().any(|failure| matches!(failure, DeploymentError::Change(ChangeError { address, fault: execution::Fault::Open, .. }) if *address == data)), "{other:?}");
        assert_eq!(serde_json::to_value(open(studio, "disk:data").await?)?, serde_json::to_value(&pending)?, "the request stays as it was sent");
        assert_eq!(studio.supplier.writes(), sent, "an open order holds against another one");

        studio.supplier.show();
        assert_eq!(studio.repair(&document).await?.resources, BTreeMap::from([(data, Ok(()))]));
        assert_eq!(record(studio, "disk:data").await?.basis(), Some(pending.id));
        studio.apply(&document).await?;
        assert_eq!(studio.supplier.writes(), sent, "the order is found and none follows it");
        Ok(())
    })
}

#[rstest]
#[case::known_by_its_name(
    Shelf::azure(|_| ()),
    json!({ "azure.virtualMachine": { "subscription": "prod", "resourceGroup": "shop", "region": "westus", "size": "Standard_DS3_v2" } }),
    "disks/",
    &["PUT disks", "PUT disks"]
)]
#[case::known_by_its_mark(digitalocean(), json!({ "digitalocean.droplet": { "region": "fra1", "size": "s-1vcpu-1gb" } }), "volumes", &["POST volumes"])]
fn a_lost_order_goes_out_again_only_where_its_name_can_hold_one_object(#[case] shelf: Shelf, #[case] capacity: Value, #[case] part: &str, #[case] sent: &[&str]) -> Outcome {
    supplied(shelf, async |studio| {
        let site = joined(machine("site", json!({})), json!({ "capacity": capacity }));
        let document = studio.declared(&json!([]), json!({ "machines": [site], "disks": [detached(disk("data", "site", 20))] }))?;
        studio.supplier.hide(part, Answer::Shown(|_| None));
        studio.supplier.garble(true);
        studio.apply(&document).await?;
        let pending = open(studio, "disk:data").await?;
        studio.supplier.garble(false);
        studio.apply(&document).await?;
        assert_eq!((open(studio, "disk:data").await?.id, studio.supplier.writes()), (pending.id, sent.iter().map(ToString::to_string).collect()));

        studio.supplier.show();
        studio.apply(&document).await?;
        assert_eq!((record(studio, "disk:data").await?.basis(), studio.supplier.writes().len()), (Some(pending.id), sent.len()));
        Ok(())
    })
}

#[rstest]
#[case::volumes("volumes", "disk:data", &["POST snapshots", "POST volumes", "attach volumes"])]
#[case::servers("droplets", "machine:web", &["POST droplets", "POST firewalls", "POST tags", "assign reserved_ips", "attach volumes"])]
#[case::offers("sizes", "machine:web", &["POST droplets", "assign reserved_ips", "attach volumes"])]
#[case::addresses("reserved_ips", "address:entry", &["POST reserved_ips", "assign reserved_ips"])]
fn an_unreadable_kind_holds_back_what_needs_it_and_nothing_else(#[case] part: &str, #[case] unread: Address, #[case] held_back: &[&str]) -> Outcome {
    supplied(digitalocean(), async |studio| {
        let (operation, whole) = (Operation::Create, Operation::Create.uninterrupted(studio).await?);
        operation.stage(studio).await?;
        studio.supplier.hide(part, Answer::Forbidden);
        let applied = studio.apply(&operation.document(studio)?).await?;
        assert!(unfinished(&applied).contains(&unread), "{unread} is reported: {:?}", applied.outcome);
        let expected = operation.writes().iter().filter(|write| !held_back.contains(write)).copied().collect::<Vec<_>>();
        assert_eq!(studio.supplier.writes().into_iter().sorted().collect::<Vec<_>>(), expected);
        studio.supplier.show();
        assert_eq!(operation.finished(studio).await?, whole);
        Ok(())
    })
}

#[rstest]
#[case::unreadable(Answer::Forbidden)]
#[case::absent(Answer::Shown(|_| None))]
#[case::replaced(Answer::Shown(|volume| Some(joined(volume, json!({ "id": "elsewhere" })))))]
#[case::marked_by_another_owner(Answer::Shown(disowned))]
fn a_recorded_disk_its_supplier_does_not_confirm_supplies_nothing_and_stays(#[case] answer: Answer) -> Outcome {
    supplied(digitalocean(), async |studio| {
        let [data, beside] = ["data", "beside"].map(|name| detached(disk(name, "site", 20)));
        studio.apply(&holding(studio, &[data.clone()])?).await?;
        let native = studio.recorded().await?.into_keys().map(|native| format!("volumes/{native}")).next().ok_or("no disk is recorded")?;
        studio.supplier.hide(&native, answer.clone());
        let document = studio.declared(&json!([]), json!({ "machines": [machine("site", json!({}))], "disks": [data, beside], "snapshots": [{ "id": "snapshot:first", "source": "disk:data" }] }))?;
        let applied = studio.apply(&document).await?;
        assert!(unfinished(&applied).contains(&"disk:data".parse()?), "{:?}", applied.outcome);
        assert_eq!(studio.supplier.writes(), ["POST volumes", "POST volumes"], "the disk beside it is made, and no copy of an unconfirmed one");
        studio.supplier.show();
        studio.apply(&document).await?;
        assert_eq!(studio.supplier.writes().last().map(String::as_str), Some("POST snapshots"));

        withdrawn(studio).await?;
        studio.supplier.hide(&native, answer);
        studio.destroy(&studio.empty()?, &["disk:data", "snapshot:first"]).await?;
        assert_eq!(studio.supplier.all("volumes").await.len(), 2, "what a supplier does not confirm is not deleted");
        Ok(())
    })
}

#[test]
fn a_disk_made_elsewhere_is_read_or_taken_over_and_never_from_its_owner() -> Outcome {
    supplied(digitalocean(), async |studio| {
        let ledger = "disk:ledger".parse::<Address>()?;
        let stated = |origin: Value| holding(studio, &[joined(json!({ "id": "disk:ledger", "on": "machine:site", "detached": true }), origin)]);
        let owner = async || Ok::<_, DeploymentError>(studio.state().await?.held(&ledger)?.map(|held| held.owner));
        let elsewhere = json!({ "name": "ledger", "region": "fra1", "size_gigabytes": 20, "tags": [format!("owning-request:{}", Uuid::from_u128(7))] });
        let native = studio.supplier.put("volumes", &elsewhere).await;
        let (read, adopted) = (stated(json!({ "existing": native }))?, stated(json!({ "adopt": native }))?);

        assert!(unfinished(&studio.apply(&adopted).await?).contains(&ledger), "a disk another project owns is not taken over");
        studio.apply(&read).await?;
        assert_eq!((owner().await?, studio.supplier.writes()), (Some(None), Vec::new()), "a read disk has no owner here and is not marked");

        studio.supplier.edit(&format!("volumes/{native}"), &json!({ "tags": [] })).await.ok_or("the disk is gone")?;
        studio.apply(&adopted).await?;
        let marked = owner().await?;
        assert_matches!(marked, Some(Some(_)));
        assert_eq!(studio.supplier.writes(), ["POST tags", "POST resources"]);
        assert!(unfinished(&studio.apply(&stated(json!({ "existing": "elsewhere" }))?).await?).contains(&ledger), "another disk does not take the place of a managed one");
        assert_eq!(owner().await?, marked);

        studio.apply(&read).await?;
        assert_eq!(owner().await?, Some(None), "`existing` lets go of the disk it names");
        withdrawn(studio).await?;
        assert_eq!((owner().await?, studio.supplier.all("volumes").await.len(), studio.supplier.writes().len()), (None, 1, 2), "a disk that was only read is forgotten and stays");
        Ok(())
    })
}

// --- [DECISIONS]

#[test]
fn an_operator_decides_a_lost_order_and_the_next_run_follows_the_decision() -> Outcome {
    supplied(digitalocean(), async |studio| {
        let document = sized(studio, 20)?;
        studio.supplier.hide("volumes", Answer::Shown(|_| None));
        studio.supplier.garble(true);
        studio.apply(&document).await?;
        let lost = open(studio, "disk:data").await?;
        assert_eq!(unresolved(&studio.apply(&document).await?), [("disk:data".parse::<Address>()?, lost.id)], "the engine asks and does not order again");
        assert_matches!(studio.decide(&document, Uuid::nil(), None).await, Err(DeploymentError::Unsupported { .. }));
        assert_eq!(open(studio, "disk:data").await?.id, lost.id);

        assert_eq!(studio.decide(&document, lost.id, None).await?.pending, None);
        assert_matches!(record(studio, "disk:data").await?.open(), None);
        studio.apply(&document).await?;
        let second = open(studio, "disk:data").await?;
        assert_ne!(second.id, lost.id, "an order that made nothing goes out as a request of its own");

        assert_matches!(studio.decide(&document, second.id, Some("elsewhere")).await?.pending, Some(_), "an object nobody shows proves nothing");
        studio.supplier.show();
        let is_second = |volume: &&Value| volume["name"].as_str().is_some_and(|name| name.ends_with(&second.id.simple().to_string()));
        let made = studio.supplier.all("volumes").await.iter().find(is_second).map(id).ok_or("the second order made nothing")?;
        assert_eq!(studio.decide(&document, second.id, Some(&made)).await?.pending, None);
        studio.supplier.garble(false);
        studio.apply(&document).await?;
        let held = studio.state().await?.held(&"disk:data".parse()?)?.map(|held| (held.identity.id, held.owner));
        assert_eq!((held, studio.supplier.writes()), (Some((made, Some(second.id))), vec!["POST volumes".to_owned(); 2]));
        Ok(())
    })
}

// --- [CLAIMS]

#[test]
fn runs_of_two_apps_finish_side_by_side_and_two_of_one_app_never_order_twice() -> Outcome {
    let refused = Cell::new(0_usize);
    supplied(digitalocean(), async |studio| {
        let image = format!("{}/shop@{}", studio.internet.address.trim_start_matches("http://"), sha256(IMAGE.as_bytes()));
        let apps = ["blog", "shop"].map(|app| json!({ "id": format!("app:{app}"), "source": { "image": { "reference": image } }, "processes": { "serve": { "entry": ["serve"] } } }));
        let machines = ["web", "spare"].map(|name| machine(name, json!({ "image": "debian-13-x64" })));
        let place = [("blog", "web"), ("shop", "spare")].map(|(app, on)| json!({ "workload": format!("app:{app}/process:serve"), "on": format!("machine:{on}") }));
        let document = studio.declared(&json!(apps), json!({ "machines": machines, "place": place }))?;
        let [blog, shop] = ["blog", "shop"].map(|app| Id::parse_name(app).map(|app| Apps::from([app])));
        let (blog, shop) = (blog?, shop?);
        let run = || Run::new("apply", Timestamp::now());

        swept(Fault::KilledAfter, async |line| {
            studio.internet.reset().await?;
            studio.supplier.hide("sizes", Answer::Forbidden);
            studio.apply(&document).await?;
            studio.supplier.show();
            assert_eq!(studio.supplier.writes(), Vec::<String>::new());

            let (reviewing, mut first) = (run(), Box::pin(studio.applied(run(), &document, &blog)));
            let late = Proposal::prepare(&reviewing, &document, &studio.environment, &blog, &studio.host).await?;
            drop(studio.internet.losing_writes(line, Loss::Closed, line.until_killed(&mut first)).await);
            studio.applied(run(), &document, &shop).await?;
            assert_matches!(studio.state().await?.held(&"machine:spare".parse()?)?, Some(_), "the other app gets its server while {line} holds the first run");
            let sent = studio.supplier.writes();
            match studio.applied(run(), &document, &blog).await {
                Err(DeploymentError::Store(StateFailure::Held { address, holder, .. })) => {
                    assert_eq!((address.as_str(), holder.command.as_str(), studio.supplier.writes()), ("app:blog", "apply production app:blog", sent));
                    refused.set(refused.get() + 1);
                }
                second => drop(second?),
            }

            drop(first);
            settled(studio, &document, async || Ok(unresolved(&studio.apply(&document).await?))).await?;
            let sent = studio.supplier.writes();
            assert_eq!(studio.supplier.all("droplets").await.len(), 2, "one server for each app, after {line}");
            assert_matches!(Box::pin(late.apply(&reviewing, None)).await, Err(DeploymentError::Store(StateFailure::Changed { .. })));
            assert_eq!(studio.supplier.writes(), sent, "a plan made before the others orders nothing");
            Ok(())
        })
        .await
    })?;
    assert_ne!(refused.get(), 0, "no run met the claim of the first");
    Ok(())
}
