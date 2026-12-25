use core::assert_matches;
use core::cell::Cell;
use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::errors::Subject;
use zirbana::project::{Document, DocumentError};
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts_tests::{Loss, Outcome, swept};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::Apps;
use zirbana_deployment::rollout::Applied;
use zirbana_faults::Fault;
use zirbana_provisioning::execution::{self, ChangeError};
use zirbana_registry::sha256;
use zirbana_state::StateFailure;

use crate::supplier::{IMAGE, Studio, at, id, joined, machine, named, supplied};

// --- [VALUES] --------------------------------------------------------------------------

const KINDS: [&str; 7] = ["droplets", "firewalls", "reserved_ips", "snapshots", "volumes", "vpc_peerings", "vpcs"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Create,
    Adopt,
    Change,
    Remove,
    Leave,
}

impl Operation {
    fn orders(self) -> Vec<&'static str> {
        let orders = match self {
            Self::Create =>
                "POST droplets,POST firewalls,POST firewalls,POST reserved_ips,POST snapshots,POST tags,POST tags,POST volumes,POST volumes,\
                POST vpc_peerings,POST vpcs,POST vpcs,assign reserved_ips,attach volumes",
            Self::Adopt => "POST resources,POST resources,POST tags,POST tags,power_on droplets,resize droplets,resize volumes",
            Self::Change => "attach volumes,detach volumes,resize volumes,snapshot droplets",
            Self::Remove => "DELETE droplets,DELETE reserved_ips,DELETE snapshots,DELETE volumes,shutdown droplets",
            Self::Leave => "DELETE firewalls,DELETE firewalls,DELETE vpc_peerings,DELETE vpcs,DELETE vpcs",
        };
        orders.split(',').collect()
    }

    fn stated(self) -> (Vec<Value>, Value) {
        let [web, spare] = ["web", "spare"].map(|name| machine(name, json!({ "image": "debian-13-x64" })));
        let adopted = |size: &str| joined(machine("web", json!({ "size": size })), json!({ "adopt": "1" }));
        let first = json!([{ "id": "snapshot:first", "source": "disk:data" }]);
        let provider = json!({ "digitalocean.vpc": { "region": "fra1" } });
        let networks = json!([
            { "id": "network:apps", "blocks": ["10.20.0.0/16"], "peers": ["network:data"], "provider": provider },
            { "id": "network:data", "blocks": ["10.30.0.0/16"], "provider": provider },
        ]);
        match self {
            Self::Create => {
                let copy = joined(detached("copy", 20), json!({ "snapshot": "snapshot:first" }));
                let entry = json!([{ "id": "address:entry", "on": "machine:web" }]);
                (Vec::new(), json!({ "machines": [web], "disks": [disk("data", "web", 20), copy], "snapshots": first, "addresses": entry, "networks": networks }))
            }
            Self::Adopt => {
                let read = json!({ "id": "disk:read", "on": "machine:web", "detached": true, "existing": "3" });
                (Vec::new(), json!({ "machines": [adopted("s-2vcpu-2gb")], "disks": [joined(detached("ledger", 30), json!({ "adopt": "2" })), read] }))
            }
            Self::Change => {
                let golden = json!([{ "id": "image:golden", "machine": "machine:web" }]);
                (vec![json!({ "machines": [web, spare], "disks": [disk("data", "web", 20)] })], json!({ "machines": [web, spare], "disks": [disk("data", "spare", 37)], "images": golden }))
            }
            Self::Remove => {
                let entry = json!([{ "id": "address:entry", "on": "machine:web", "detached": true }]);
                let retired = json!({ "machine": "machine:web", "capacity": at(&machine("web", json!({})), "/capacity"), "providerId": "1", "storage": "delete" });
                (vec![json!({ "machines": [adopted("s-1vcpu-1gb")], "disks": [detached("data", 20)], "snapshots": first, "addresses": entry }), json!({})], json!({ "retireMachines": [retired] }))
            }
            Self::Leave => (vec![json!({ "networks": networks }), json!({})], json!({})),
        }
    }

    async fn stage(self, studio: &Studio<'_>) -> Outcome<Document> {
        let (earlier, wanted) = self.stated();
        studio.internet.reset().await?;
        if matches!(self, Self::Adopt | Self::Remove) {
            studio.supplier.put("droplets", &json!({ "name": "web", "region": "fra1", "tags": [] })).await;
        }
        if self == Self::Adopt {
            for name in ["ledger", "read"] {
                studio.supplier.put("volumes", &json!({ "name": name, "region": "fra1", "size_gigabytes": 20, "tags": [] })).await;
            }
        }
        for stated in earlier {
            studio.apply(&studio.declared(&json!([]), stated)?).await?;
        }
        Ok(studio.declared(&json!([]), wanted)?)
    }

    async fn run(self, studio: &Studio<'_>, document: &Document) -> Outcome<Vec<(Address, Uuid)>> {
        if matches!(self, Self::Remove | Self::Leave) {
            studio.destroy(document, &["disk:data", "snapshot:first"]).await?;
            return Ok(Vec::new());
        }
        if self == Self::Adopt {
            studio.repair(document).await?;
        }
        Ok(unresolved(&studio.apply(document).await?))
    }

    async fn finished(self, studio: &Studio<'_>, document: &Document) -> Outcome<Vec<String>> {
        settled(studio, document, async || self.run(studio, document).await).await?;
        let (ended, sent) = (ending(studio).await?, studio.supplier.sent());
        self.run(studio, document).await?;
        assert_eq!((studio.supplier.sent(), ending(studio).await?), (sent, ended.clone()), "{self:?} is done, and another run changes something");
        Ok(ended)
    }

    async fn uninterrupted(self, studio: &Studio<'_>) -> Outcome<Vec<String>> {
        let (document, earlier) = (self.stage(studio).await?, studio.supplier.sent().len());
        let applied = studio.apply(&document).await?;
        panic!("{:#?}", applied.outcome);
        assert_eq!(studio.supplier.sent().into_iter().skip(earlier).sorted().collect::<Vec<_>>(), self.orders(), "{self:?} orders each part once");
        self.finished(studio, &document).await
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn disk(name: &str, on: &str, gibibytes: u64) -> Value { json!({ "id": format!("disk:{name}"), "on": format!("machine:{on}"), "size": format!("{gibibytes}GiB") }) }

fn detached(name: &str, gibibytes: u64) -> Value { joined(disk(name, "web", gibibytes), json!({ "detached": true })) }

fn holding(studio: &Studio<'_>, disk: &Value, others: Value) -> Result<Document, DocumentError> {
    studio.declared(&json!([]), joined(json!({ "machines": [machine("web", json!({ "image": "debian-13-x64" }))], "disks": [disk] }), others))
}

fn unresolved(applied: &Applied) -> Vec<(Address, Uuid)> {
    let requests = applied.outcome.failures.iter().filter_map(|failure| match failure {
        DeploymentError::At { source, .. } => unanswered(source),
        failure => unanswered(failure),
    });
    requests.collect()
}

fn unanswered(failure: &DeploymentError) -> Option<(Address, Uuid)> {
    match failure {
        DeploymentError::Change(ChangeError { address, request: Some(request), fault: execution::Fault::Unresolved(_) }) => Some((address.clone(), *request)),
        _ => None,
    }
}

fn unfinished(applied: &Applied) -> BTreeSet<Address> {
    let failed = applied.outcome.failures.iter().filter_map(|failure| match failure {
        DeploymentError::At { subject: Subject::Declared(address), .. } | DeploymentError::Change(ChangeError { address, .. }) => Some(address),
        _ => None,
    });
    failed.chain(applied.outcome.withheld.keys()).cloned().collect()
}

async fn settled(studio: &Studio<'_>, document: &Document, run: impl AsyncFn() -> Outcome<Vec<(Address, Uuid)>>) -> Outcome {
    loop {
        let unanswered = run().await?;
        if unanswered.is_empty() {
            break Ok(());
        }
        let recorded = studio.recorded().await?;
        for (address, request) in unanswered {
            let unseen = studio.decide(document, request, Some("elsewhere")).await?.pending;
            assert_matches!(unseen, Some(_), "{address} is not settled by an object its supplier does not show");
            let reserved = studio.supplier.all("reserved_ips").await;
            let made = reserved.iter().map(id).find(|ip| address.kind() == Kind::Address && !recorded.contains_key(ip));
            assert_eq!(studio.decide(document, request, made.as_deref()).await?.pending, None, "{address} is settled as {made:?}");
        }
    }
}

async fn ending(studio: &Studio<'_>) -> Outcome<Vec<String>> {
    let (state, recorded) = (studio.state().await?, studio.recorded().await?);
    let known = |native: &String| recorded.get(native).map(ToString::to_string);
    let mut ended = Vec::new();
    for kind in KINDS {
        ended.extend(studio.supplier.all(kind).await.iter().map(|object| {
            let uses = ["/droplet_ids", "/droplet/id", "/resource_id", "/vpc_ids"].map(|field| named(at(object, field)).iter().map(known).collect::<Vec<_>>());
            json!([kind, known(&id(object)), uses, at(object, "/size_gigabytes"), at(object, "/size_slug"), at(object, "/status")]).to_string()
        }));
    }
    let standing = state.records.iter().filter(|(_, record)| !record.is_vacant());
    ended.extend(standing.map(|(address, record)| format!("{address} stands: {}, open: {}", record.standing.is_some(), record.open().is_some())));
    ended.sort();
    Ok(ended)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn an_operation_cut_at_any_write_is_finished_by_the_next_run(
    #[values(Operation::Create, Operation::Adopt, Operation::Change, Operation::Remove, Operation::Leave)] operation: Operation,
    #[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Outcome {
    supplied(async |studio| {
        let whole = operation.uninterrupted(studio).await?;
        swept(fault, async |line| {
            let document = operation.stage(studio).await?;
            drop(studio.internet.losing_writes(line, Loss::Closed, line.until_killed(Box::pin(operation.run(studio, &document)))).await);
            assert_eq!(operation.finished(studio, &document).await?, whole, "{operation:?} cut by {line}");
            Ok(())
        })
        .await
    })
}

#[rstest]
#[case::volumes("volumes", "disk:data", &["POST snapshots", "POST volumes", "attach volumes"])]
#[case::servers("droplets", "machine:web", &["POST droplets", "POST firewalls", "POST tags", "assign reserved_ips", "attach volumes"])]
#[case::offers("sizes", "machine:web", &["POST droplets", "assign reserved_ips", "attach volumes"])]
#[case::addresses("reserved_ips", "address:entry", &["POST reserved_ips", "assign reserved_ips"])]
fn an_unreadable_kind_holds_back_what_needs_it_and_nothing_else(#[case] part: &'static str, #[case] unread: Address, #[case] held_back: &[&str]) -> Outcome {
    supplied(async |studio| {
        let whole = Operation::Create.uninterrupted(studio).await?;
        let document = Operation::Create.stage(studio).await?;
        studio.supplier.hide(Some(part));
        let applied = studio.apply(&document).await?;
        assert!(unfinished(&applied).contains(&unread), "{unread} is reported: {:?}", applied.outcome);
        let expected = Operation::Create.orders().into_iter().filter(|order| !held_back.contains(order)).collect::<Vec<_>>();
        assert_eq!(studio.supplier.sent().into_iter().sorted().collect::<Vec<_>>(), expected);
        studio.supplier.hide(None);
        assert_eq!(Operation::Create.finished(studio, &document).await?, whole);
        Ok(())
    })
}

#[rstest]
#[case::marked_by_another_owner(json!([format!("owning-request:{}", Uuid::nil())]), detached("data", 20))]
#[case::declared_as_another_object(Value::Null, json!({ "id": "disk:data", "on": "machine:web", "detached": true, "existing": "1" }))]
fn a_managed_disk_that_is_no_longer_the_declared_one_keeps_its_record_and_supplies_nothing(#[case] marks: Value, #[case] declared: Value) -> Outcome {
    supplied(async |studio| {
        let data = "disk:data".parse::<Address>()?;
        studio.supplier.put("volumes", &json!({ "name": "other", "region": "fra1", "tags": [] })).await;
        studio.apply(&holding(studio, &detached("data", 20), json!({}))?).await?;
        let (held, sent) = (studio.state().await?.held(&data)?.ok_or("the disk is not recorded")?, studio.supplier.sent());
        assert!(marks.is_null() || studio.supplier.edit(&format!("volumes/{}", held.identity.id), &json!({ "tags": marks })).await);
        let applied = studio.apply(&holding(studio, &declared, json!({ "snapshots": [{ "id": "snapshot:first", "source": "disk:data" }] }))?).await?;
        assert!(unfinished(&applied).contains(&data), "{:?}", applied.outcome);
        assert_eq!((studio.state().await?.held(&data)?, studio.supplier.sent()), (Some(held), sent));
        Ok(())
    })
}

#[test]
fn a_repair_settles_a_lost_resize_by_what_was_sent_and_not_by_a_later_declaration() -> Outcome {
    supplied(async |studio| {
        let data = "disk:data".parse::<Address>()?;
        let sized = |gibibytes| holding(studio, &detached("data", gibibytes), json!({}));
        studio.apply(&sized(20)?).await?;
        studio.supplier.hide(Some("actions/"));
        studio.apply(&sized(37)?).await?;
        studio.supplier.hide(None);
        let (later, sent) = (sized(53)?, studio.supplier.sent());
        let refused = studio.apply(&later).await?.outcome.failures;
        assert!(refused.iter().any(|failure| matches!(failure, DeploymentError::Change(ChangeError { address, fault: execution::Fault::Open, .. }) if *address == data)), "{refused:?}");
        assert_eq!((studio.repair(&later).await?.resources.get(&data), studio.supplier.sent()), (Some(&Ok(())), sent), "the disk holds the 37 GiB it was sent");
        Ok(())
    })
}

#[test]
fn runs_of_two_apps_finish_side_by_side_and_two_of_one_app_never_order_twice() -> Outcome {
    let refused = Cell::new(0_usize);
    supplied(async |studio| {
        let image = format!("{}/shop@{}", studio.internet.address.trim_start_matches("http://"), sha256(IMAGE.as_bytes()));
        let apps = ["blog", "shop"].map(|app| json!({ "id": format!("app:{app}"), "source": { "image": { "reference": image } }, "processes": { "serve": { "entry": ["serve"] } } }));
        let machines = ["web", "spare"].map(|name| machine(name, json!({ "image": "debian-13-x64" })));
        let place = [("blog", "web"), ("shop", "spare")].map(|(app, on)| json!({ "workload": format!("app:{app}/process:serve"), "on": format!("machine:{on}") }));
        let document = studio.declared(&json!(apps), json!({ "machines": machines, "place": place }))?;
        let (blog, shop) = (Apps::from([Id::parse_name("blog")?]), Apps::from([Id::parse_name("shop")?]));
        let apply = async |chosen| studio.applied(Run::new("apply", Timestamp::now()), &document, chosen).await;
        swept(Fault::KilledAfter, async |line| {
            studio.internet.reset().await?;
            studio.supplier.hide(Some("droplets"));
            studio.apply(&document).await?;
            studio.supplier.hide(None);
            assert_eq!(studio.supplier.sent(), Vec::<String>::new());

            let mut first = Box::pin(apply(&blog));
            drop(studio.internet.losing_writes(line, Loss::Closed, line.until_killed(&mut first)).await);
            apply(&shop).await?;
            assert_matches!(studio.state().await?.held(&"machine:spare".parse()?)?, Some(_), "the other app gets its server while {line} holds the first run");
            let sent = studio.supplier.sent();
            match apply(&blog).await {
                Err(DeploymentError::Store(StateFailure::Held { address, holder, .. })) => {
                    assert_eq!((address.as_str(), holder.command.as_str(), studio.supplier.sent()), ("app:blog", "apply production app:blog", sent));
                    refused.set(refused.get() + 1);
                }
                second => drop(second?),
            }
            drop(first);
            settled(studio, &document, async || Ok(unresolved(&studio.apply(&document).await?))).await?;
            assert_eq!(studio.supplier.all("droplets").await.len(), 2, "one server for each app, after {line}");
            Ok(())
        })
        .await
    })?;
    assert_ne!(refused.get(), 0, "no run met the claim of the first");
    Ok(())
}
