use core::assert_matches;
use core::cell::Cell;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::errors::Subject;
use zirbana::project::{Document, DocumentError};
use zirbana::reference::{Address, Id, Segment};
use zirbana_accounts_tests::{Loss, Outcome, swept};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::Apps;
use zirbana_deployment::retirement::report::Settlement;
use zirbana_deployment::rollout::Applied;
use zirbana_faults::Fault;
use zirbana_provisioning::execution::{self, ChangeError};
use zirbana_registry::sha256;
use zirbana_state::StateFailure;

use crate::supplier::{IMAGE, Studio, at, id, joined, machine, named, supplied};

// --- [VALUES] --------------------------------------------------------------------------

const KINDS: [&str; 7] = ["droplets", "firewalls", "reserved_ips", "snapshots", "volumes", "vpc_peerings", "vpcs"];

// --- [TYPES] ---------------------------------------------------------------------------

type Failures = BTreeMap<String, Option<Uuid>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Create,
    Connect,
    Adopt,
    Change,
    Move,
    Remove,
    Leave,
}

impl Operation {
    fn orders(self) -> Vec<&'static str> {
        let orders = match self {
            Self::Create => "POST droplets,POST reserved_ips,POST snapshots,POST volumes,POST volumes,assign reserved_ips,attach volumes",
            Self::Connect => "POST firewalls,POST firewalls,POST tags,POST tags,POST vpc_peerings,POST vpcs,POST vpcs",
            Self::Adopt => "POST resources,POST resources,POST tags,POST tags,power_on droplets,resize droplets,resize volumes",
            Self::Change => "power_on droplets,resize volumes,snapshot droplets",
            Self::Move => "attach volumes,detach volumes,power_on droplets",
            Self::Remove => "DELETE droplets,DELETE reserved_ips,DELETE snapshots,DELETE volumes,shutdown droplets",
            Self::Leave => "DELETE firewalls,DELETE firewalls,DELETE vpc_peerings,DELETE vpcs,DELETE vpcs",
        };
        orders.split(',').collect()
    }

    fn stated(self) -> (Vec<Value>, Value) {
        let machines = json!(["web", "spare"].map(|name| machine(name, json!({ "image": "debian-13-x64" }))));
        let adopted = |size: &str| joined(machine("web", json!({ "size": size })), json!({ "adopt": "1" }));
        let (first, entry) = (json!([{ "id": "snapshot:first", "source": "disk:data" }]), json!({ "id": "address:entry", "on": "machine:web" }));
        let network = |name: &str, block: &str| json!({ "id": format!("network:{name}"), "blocks": [block], "provider": { "digitalocean.vpc": { "region": "fra1" } } });
        let networks = json!({ "networks": [joined(network("apps", "10.20.0.0/16"), json!({ "peers": ["network:data"] })), network("data", "10.30.0.0/16")] });
        let attached = json!({ "machines": machines, "disks": [disk("data", "web", 20)] });
        match self {
            Self::Create => {
                let copy = joined(detached("copy", 20), json!({ "snapshot": "snapshot:first" }));
                (Vec::new(), json!({ "machines": [at(&machines, "/0")], "disks": [disk("data", "web", 20), copy], "snapshots": first, "addresses": [entry] }))
            }
            Self::Connect => (Vec::new(), networks),
            Self::Adopt => {
                let read = json!({ "id": "disk:read", "on": "machine:web", "detached": true, "existing": "3" });
                (Vec::new(), json!({ "machines": [adopted("s-2vcpu-2gb")], "disks": [joined(detached("ledger", 30), json!({ "adopt": "2" })), read] }))
            }
            Self::Change => (vec![attached], json!({ "machines": machines, "disks": [disk("data", "web", 37)], "images": [{ "id": "image:golden", "machine": "machine:web" }] })),
            Self::Move => (vec![attached], json!({ "machines": machines, "disks": [disk("data", "spare", 20)] })),
            Self::Remove => {
                let stands = json!({ "machines": [adopted("s-1vcpu-1gb")], "disks": [detached("data", 20)], "snapshots": first, "addresses": [joined(entry, json!({ "detached": true }))] });
                let retired = json!({ "machine": "machine:web", "capacity": at(&machine("web", json!({})), "/capacity"), "providerId": "1", "storage": "delete" });
                (vec![stands, json!({})], json!({ "retireMachines": [retired] }))
            }
            Self::Leave => (vec![networks, json!({})], json!({})),
        }
    }

    async fn stage(self, studio: &Studio<'_>) -> Outcome<Document> {
        let (earlier, wanted) = self.stated();
        studio.internet.reset().await?;
        if matches!(self, Self::Adopt | Self::Remove) {
            studio.supplier.put("droplets", &json!({ "name": "web", "region": "fra1", "status": "off", "tags": [] })).await;
            for name in ["ledger", "read"] {
                studio.supplier.put("volumes", &json!({ "name": name, "region": "fra1", "size_gigabytes": 20, "tags": [] })).await;
            }
        }
        for stated in earlier {
            stand(studio, &studio.declared(&json!([]), stated)?).await?;
        }
        self.stop(studio).await?;
        Ok(studio.declared(&json!([]), wanted)?)
    }

    async fn stop(self, studio: &Studio<'_>) -> Outcome {
        if matches!(self, Self::Change | Self::Move) {
            let web = studio.state().await?.held(&"machine:web".parse()?)?.ok_or("the server is not recorded")?.identity.id;
            assert!(studio.supplier.edit(&format!("droplets/{web}"), &json!({ "status": "off" })).await, "an operator stops the server");
        }
        Ok(())
    }

    async fn run(self, studio: &Studio<'_>, document: &Document) -> Outcome<Failures> {
        let at = (tokio::time::Instant::now(), std::time::Instant::now());
        let ran = self.ran(studio, document).await;
        eprintln!("TIME {self:?} virtual {:?} real {:?}", at.0.elapsed(), at.1.elapsed());
        ran
    }

    async fn ran(self, studio: &Studio<'_>, document: &Document) -> Outcome<Failures> {
        if matches!(self, Self::Remove | Self::Leave) {
            let left = studio.destroy(document, &["disk:data", "snapshot:first"]).await?.outcomes;
            let left = left.into_iter().filter(|outcome| !matches!(outcome.settlement, Settlement::Removed | Settlement::Absent));
            return Ok(left.map(|outcome| (outcome.to_string(), None)).collect());
        }
        if self == Self::Adopt {
            studio.repair(document).await?;
        }
        Ok(failures(&studio.apply(document).await?))
    }

    async fn finished(self, studio: &Studio<'_>, document: &Document) -> Outcome<Vec<String>> {
        let run = async || {
            self.stop(studio).await?;
            self.run(studio, document).await
        };
        assert_eq!(settled(studio, document, run).await?, unreached(document), "{self:?} fails nowhere but at the login");
        let (ended, sent) = (ending(studio).await?, studio.supplier.sent());
        let again = (self.run(studio, document).await?, studio.supplier.sent(), ending(studio).await?);
        assert_eq!(again, (unreached(document), sent, ended.clone()), "{self:?} is done, and another run changes something");
        Ok(ended)
    }

    async fn uninterrupted(self, studio: &Studio<'_>) -> Outcome<Vec<String>> {
        let (document, earlier) = (self.stage(studio).await?, studio.supplier.sent().len());
        assert_eq!(self.run(studio, &document).await?, unreached(&document), "{self:?} fails nowhere but at the login");
        assert_eq!(studio.supplier.sent().into_iter().skip(earlier).sorted().collect::<Vec<_>>(), self.orders(), "{self:?} orders each part once");
        self.finished(studio, &document).await
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn disk(name: &str, on: &str, gibibytes: u64) -> Value { json!({ "id": format!("disk:{name}"), "on": format!("machine:{on}"), "size": format!("{gibibytes}GiB") }) }

fn detached(name: &str, gibibytes: u64) -> Value { joined(disk(name, "web", gibibytes), json!({ "detached": true })) }

fn holding(studio: &Studio<'_>, disk: &Value) -> Result<Document, DocumentError> {
    studio.declared(&json!([]), json!({ "machines": [machine("web", json!({ "image": "debian-13-x64" }))], "disks": [disk] }))
}

fn failures(applied: &Applied) -> Failures {
    applied.outcome.failures.iter().for_each(|failure| eprintln!("CAUSE {failure:?}"));
    let told = applied.outcome.failures.iter().map(|failure| match failure {
        DeploymentError::At { subject: Subject::Declared(address), source } => (of(address), unanswered(source)),
        DeploymentError::Change(ChangeError { address, .. }) => (of(address), unanswered(failure)),
        failure => (failure.to_string(), None),
    });
    told.collect()
}

fn of(address: &Address) -> String {
    match address.segments() {
        [machine @ Segment::Machine(_), Segment::Runtime] => Address::from(machine.clone()).to_string(),
        _ => address.to_string(),
    }
}

const fn unanswered(failure: &DeploymentError) -> Option<Uuid> {
    match failure {
        DeploymentError::Change(ChangeError { request, fault: execution::Fault::Unresolved(_), .. }) => *request,
        _ => None,
    }
}

fn unreached(document: &Document) -> Failures {
    let machines = document.environments.iter().flat_map(|environment| &environment.machines).map(|machine| machine.id.to_string());
    machines.chain(document.apps.iter().map(|app| format!("{}/release", app.id))).map(|failed| (failed, None)).collect()
}

async fn stand(studio: &Studio<'_>, document: &Document) -> Outcome {
    assert_eq!(failures(&studio.apply(document).await?), unreached(document), "the world a case starts from stands");
    Ok(())
}

async fn settled(studio: &Studio<'_>, document: &Document, run: impl AsyncFn() -> Outcome<Failures>) -> Outcome<Failures> {
    loop {
        let failed = run().await?;
        let lost = failed.iter().filter_map(|(address, request)| Some((address, (*request)?))).collect::<Vec<_>>();
        if lost.is_empty() {
            break Ok(failed);
        }
        let recorded = studio.recorded().await?;
        for (address, request) in lost {
            let unseen = studio.decide(document, request, Some("elsewhere")).await?.pending;
            assert_matches!(unseen, Some(_), "{address} is not settled by an object its supplier does not show");
            let reserved = studio.supplier.all("reserved_ips").await;
            let made = reserved.iter().map(id).find(|ip| address.starts_with("address:") && !recorded.contains_key(ip));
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
    #[values(Operation::Create, Operation::Connect, Operation::Adopt, Operation::Change, Operation::Move, Operation::Remove, Operation::Leave)] operation: Operation,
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
#[case::volumes("volumes", &["disk:data"], &["POST snapshots", "POST volumes", "attach volumes"])]
#[case::servers("droplets", &["machine:web"], &["POST droplets", "assign reserved_ips", "attach volumes"])]
#[case::offers("sizes", &["machine:web"], &["POST droplets", "assign reserved_ips", "attach volumes"])]
#[case::addresses("reserved_ips", &["address:entry"], &["POST reserved_ips", "assign reserved_ips"])]
fn an_unreadable_kind_holds_back_what_needs_it_and_nothing_else(#[case] part: &'static str, #[case] unread: &[&str], #[case] held_back: &[&str]) -> Outcome {
    supplied(async |studio| {
        let whole = Operation::Create.uninterrupted(studio).await?;
        let document = Operation::Create.stage(studio).await?;
        studio.supplier.hide(Some(part));
        assert_eq!(failures(&studio.apply(&document).await?).into_keys().collect::<Vec<_>>(), unread, "what cannot be read is named");
        let expected = Operation::Create.orders().into_iter().filter(|order| !held_back.contains(order)).collect::<Vec<_>>();
        assert_eq!(studio.supplier.sent().into_iter().sorted().collect::<Vec<_>>(), expected, "the rest is ordered");
        studio.supplier.hide(None);
        assert_eq!(Operation::Create.finished(studio, &document).await?, whole);
        Ok(())
    })
}

#[test]
fn a_managed_disk_gives_its_place_to_no_other() -> Outcome {
    supplied(async |studio| {
        let data = "disk:data".parse::<Address>()?;
        studio.supplier.put("volumes", &json!({ "name": "other", "region": "fra1", "size_gigabytes": 20, "tags": [] })).await;
        stand(studio, &holding(studio, &detached("data", 20))?).await?;
        let (held, sent) = (studio.state().await?.held(&data)?, studio.supplier.sent());
        for origin in ["existing", "adopt"] {
            let other = holding(studio, &json!({ "id": "disk:data", "on": "machine:web", "detached": true, (origin): "1" }))?;
            assert_eq!(failures(&studio.apply(&other).await?).into_keys().collect::<Vec<_>>(), ["disk:data", "machine:web"], "`{origin}` names another disk");
            assert_eq!((studio.state().await?.held(&data)?, studio.supplier.sent()), (held.clone(), sent.clone()), "`{origin}` names another disk");
        }
        Ok(())
    })
}

#[test]
fn a_repair_settles_a_lost_resize_by_what_was_sent_and_not_by_a_later_declaration() -> Outcome {
    supplied(async |studio| {
        let sized = |gibibytes| holding(studio, &detached("data", gibibytes));
        stand(studio, &sized(20)?).await?;
        studio.supplier.hide(Some("actions/"));
        assert_eq!(failures(&studio.apply(&sized(37)?).await?).into_keys().collect::<Vec<_>>(), ["disk:data", "machine:web"], "the reply of the resize is lost");
        studio.supplier.hide(None);
        let (later, sent) = (sized(53)?, studio.supplier.sent());
        let refused = studio.apply(&later).await?.outcome.failures;
        assert!(refused.iter().any(|failure| matches!(failure, DeploymentError::Change(ChangeError { fault: execution::Fault::Open, .. }))), "{refused:?}");
        let repaired = studio.repair(&later).await?.resources;
        assert_eq!((repaired.get(&"disk:data".parse()?), studio.supplier.sent()), (Some(&Ok(())), sent), "the disk holds the 37 GiB it was sent");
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
        let failed = |applied: &Applied| failures(applied).into_keys().collect::<Vec<_>>();
        swept(Fault::KilledAfter, async |line| {
            studio.internet.reset().await?;
            studio.supplier.hide(Some("droplets"));
            assert_eq!((failed(&studio.apply(&document).await?), studio.supplier.sent()), (unreached(&document).into_keys().collect(), Vec::new()), "no server is ordered while none can be read");
            studio.supplier.hide(None);

            let mut first = Box::pin(apply(&blog));
            drop(studio.internet.losing_writes(line, Loss::Closed, line.until_killed(&mut first)).await);
            assert_eq!(failed(&apply(&shop).await?), ["app:shop/release", "machine:spare"], "the other app gets its server while {line} holds the first run");
            let sent = studio.supplier.sent();
            match apply(&blog).await {
                Err(DeploymentError::Store(StateFailure::Held { address, holder, .. })) => {
                    assert_eq!((address.as_str(), holder.command.as_str(), studio.supplier.sent()), ("app:blog", "apply production app:blog", sent));
                    refused.set(refused.get() + 1);
                }
                second => assert_eq!(failed(&second?), ["app:blog/release", "machine:web"], "{line} left no claim"),
            }
            drop(first);
            let ended = settled(studio, &document, async || Ok(failures(&studio.apply(&document).await?))).await?;
            assert_eq!((ended, studio.supplier.all("droplets").await.len()), (unreached(&document), 2), "one server for each app, after {line}");
            Ok(())
        })
        .await
    })?;
    assert_ne!(refused.get(), 0, "no run met the claim of the first");
    Ok(())
}
