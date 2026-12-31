use core::assert_matches;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};

use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::nebts;
use rstest::rstest;
use russh::keys::ssh_key::LineEnding;
use serde_json::json;
use uuid::Uuid;
use zirbana::errors::Subject;
use zirbana::literal;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{ProviderError, Refusal};
use zirbana_accounts_tests::{Loss, Outcome};
use zirbana_certificates::Domain;
use zirbana_certificates::acme::Order;
use zirbana_compute::machines::DiskRetention;
use zirbana_declarations::{Disk, Environment, MachineConnection, StorageDisposition};
use zirbana_declarations::{backend, backups, disk, disk_snapshot, environment, machine, retire_machine, s3_compatible, ssh};
use zirbana_deployment::inspection::{self, Requests};
use zirbana_deployment::plan::drift;
use zirbana_deployment::retirement::Selection;
use zirbana_deployment::retirement::report::{Effect, Reason, Settlement, Target};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::work::certificates::{CertificateRequest, Issuer, OrderProgress};
use zirbana_deployment::state::work::machines::HostKey;
use zirbana_deployment::{DeploymentError, SuggestedCall};
use zirbana_faults::Fault;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{self, Record, Request};

use crate::aliases::HOST_KEY;
use crate::connections::key;
use crate::environments::{Checkout, OWNER, naming};
use crate::plan::certified;
use crate::provisioning::{Studio, studio, volume_path};
use crate::server;

// --- [FIXTURES] ------------------------------------------------------------------------

impl Studio<'_> {
    async fn release(&self, declared: &Environment) -> Outcome {
        self.apply(declared).await?;
        self.commit().await
    }

    async fn commit(&self) -> Outcome { Ok(self.checkout.update(|state| state.commit_release(&BTreeSet::from([Segment::Release.into()])).map(drop)).await??) }

    async fn enroll(&self, declared: &Environment) -> Outcome {
        self.recorded(declared).await?;
        let machines = self.declaring(declared)?.document.environments.into_iter().flat_map(|named| named.machines);
        Ok(self.checkout.update(|state| state.hosts.extend(machines.map(|machine| (machine.id, HOST_KEY.to_owned())))).await?)
    }

    async fn remove(&self, declared: &Environment, data: &[&str]) -> Outcome<BTreeSet<String>> {
        let outcomes = match self.declaring(declared)?.remove(naming(data)?).await {
            Err(DeploymentError::Destination { .. }) => Vec::new(),
            applied => applied?.outcomes,
        };
        let ended = outcomes.into_iter().filter(|outcome| matches!(outcome.settlement, Settlement::Removed | Settlement::Absent | Settlement::Released));
        Ok(ended.map(|outcome| outcome.target.to_string()).collect())
    }

    async fn remove_unanswered(&self, declared: &Environment, data: &[&str], meanwhile: impl FnOnce()) -> Outcome<BTreeSet<String>> {
        let lost = Fault::LostReply.at(0);
        let mut removing = pin!(self.internet.losing_writes(&lost, Loss::Closed, self.remove(declared, data)));
        tokio::select! {
            biased;
            removed = removing.as_mut() => Err(format!("no deletion was sent: {removed:?}").into()),
            () = lost.reached() => {
                meanwhile();
                removing.await
            }
        }
    }

    async fn state(&self) -> Outcome<Snapshot> { Ok(self.checkout.state().await?) }

    fn fail(&self, reason: Option<&str>) {
        let operation = json!({ "status_code": reason.map_or(200, |_| 400), "err": reason.unwrap_or_default() });
        self.incus.change(|objects| objects.publish("operations", &operation));
    }

    fn stands(&self, path: &str) -> bool { self.incus.change(|objects| objects.get(path).is_some()) }

    fn volumes(&self) -> usize { self.incus.change(|objects| objects.rows("storage-pools/default/volumes/custom").count()) }
}

fn objects(state: &Snapshot) -> BTreeMap<String, String> {
    let path = |id: &str| match id.split('/').collect_vec().as_slice() {
        [_, volume] => volume_path(volume),
        [_, volume, snapshot] => format!("{}/snapshots/{snapshot}", volume_path(volume)),
        _ => format!("instances/{id}"),
    };
    state.records.keys().filter_map(|address| Some((address.to_string(), path(&state.object(address)?.identity.id)))).collect()
}

fn owned(addresses: &[&str]) -> BTreeSet<String> { addresses.iter().map(ToString::to_string).collect() }

fn left(state: &Snapshot, address: &str) -> Outcome<String> {
    let owner = address.parse::<Address>()?;
    let order = state.record(&owner).and_then(|record| Some(record.abandoned.first()?.id)).ok_or("no failed order is recorded")?;
    Ok(owner.child(Segment::Order(order)).to_string())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ENVIRONMENTS]

#[rstest]
#[case::with_its_workloads(Selection::Workloads, true, true)]
#[case::after_its_last_machine(Selection::Obsolete { data: BTreeSet::new() }, false, true)]
#[case::while_a_machine_stands(Selection::Obsolete { data: BTreeSet::new() }, true, false)]
fn a_removal_ends_and_names_the_archives_that_outlive_it_while_their_store_is_down(#[case] selection: Selection, #[case] has_machine: bool, #[case] is_told: bool) -> Outcome {
    studio(async |studio| {
        let archived = environment("production").backup(backups(s3_compatible("archives", "http://127.0.0.1:1", "main")));
        let applied = studio.declaring(&archived.machines(has_machine.then(|| studio.server("web"))))?.remove(selection).await?;
        let told = applied.outcomes.iter().filter(|outcome| matches!(&outcome.settlement, Settlement::Kept(Reason::Archived { prefix, .. }) if **prefix == *"tools/production/"));
        assert_eq!((told.count(), applied.is_partial()), (usize::from(is_told), has_machine), "only a machine that does not answer holds it up: {applied}");
        Ok(())
    })
}

#[rstest]
#[case::that_answer(true, false)]
#[case::whose_renewal_is_ordered(true, true)]
#[case::whose_first_order_is_unfinished(false, true)]
#[tokio::test]
async fn an_environment_that_leaves_takes_its_certificates_along(#[case] is_issued: bool, #[case] is_ordered: bool) -> Outcome {
    let order = Some(Order { names: nebts!["example.com".parse::<Domain>()?], .. });
    let request = CertificateRequest { issuer: Issuer::Public { directory: "https://ca.example/directory".to_owned(), profile: None } };
    let (checkout, certificate) = (Checkout::declaring(&backend("tools").environments(environment("production")))?, "route:example.com/certificate".parse::<Address>()?);
    let issued = is_issued.then(|| certified("example.com")).transpose()?;
    let recording = checkout.update(|state| {
        state.records.extend(issued.map(|record| (certificate.clone(), record)));
        is_ordered.then(|| state.place(&certificate, Request::open(request, OrderProgress { order, .. })));
    });
    recording.await?;
    let applied = checkout.remove(Selection::Workloads).await?;
    let is_recorded = checkout.state().await?.record(&certificate).is_some_and(|record| !record.is_vacant());
    assert_eq!((applied.is_partial(), is_recorded), (false, false), "{applied}");
    Ok(())
}

// --- [SERVERS]

#[rstest]
#[case::as_it_was_ordered("default")]
#[case::whose_next_disks_went_to_another_storage_pool("fast")]
fn a_retired_server_takes_its_boot_disk_along_and_leaves_every_other(#[case] pool: &str) -> Outcome {
    studio(async |studio| {
        studio.store("ledger", None);
        studio.stand("worker", 102, Some("ledger"));
        let worker = studio.server("worker");
        studio.enroll(&environment("production").machines(&worker)).await?;
        let retiring = environment("production").retire_machines(retire_machine(&worker, studio.capacity().pool(pool), "worker").storage(StorageDisposition::Delete));
        let planned = studio.declaring(&retiring)?.removal(naming(&[])?).await?;
        let disks = planned.removals.resources.values().find_map(|effect| if let Effect::Server(removal) = effect { Some(&removal.allocation.as_ref()?.disks) } else { None });
        let retained = disks.ok_or("the plan omits the retired server")?.iter().map(|disk| (disk.id.as_deref(), disk.retention)).collect::<BTreeMap<_, _>>();
        assert_eq!(retained, BTreeMap::from([(None, DiskRetention::Delete), (Some("default/ledger"), DiskRetention::Retain)]));
        assert_eq!(studio.remove(&retiring, &[]).await?, owned(&["machine:worker"]));
        assert_eq!([studio.stands("instances/worker"), studio.stands(&volume_path("ledger"))], [false, true]);
        Ok(())
    })
}

#[test]
fn a_jump_host_stays_until_the_silent_machine_behind_it_is_forgotten() -> Outcome {
    studio(async |studio| {
        studio.stand("web", 102, None);
        let web = studio.server("web");
        let app = machine("app", ssh("127.0.0.1").port(1)).connection(MachineConnection::new().jump(&web));
        studio.enroll(&environment("production").machines(&web)).await?;
        let declared = studio.declaring(&environment("production").machines([&web, &app]))?.document.environments.pop();
        let recording = studio.checkout.update(|state| {
            state.hosts.extend([(literal!(Id<Machine>, "app"), key(2).public_key().to_string())]);
            state.declared = declared.map(Box::new);
        });
        recording.await?;
        let retiring = environment("production").retire_machines(retire_machine(&web, studio.capacity(), "web").storage(StorageDisposition::Delete));
        assert_eq!((studio.remove(&retiring, &[]).await?, studio.stands("instances/web")), (owned(&[]), true), "nothing else leads to the machine that did not answer");
        studio.remove(&retiring, &["machine:app"]).await?;
        assert_eq!((studio.stands("instances/web"), studio.state().await?.hosts), (false, BTreeMap::new()));
        Ok(())
    })
}

#[test]
fn a_living_machine_behind_a_server_that_is_gone_is_neither_lost_nor_given_up() -> Outcome {
    let login = key(1).to_openssh(LineEnding::LF)?;
    let reviewing = || {
        studio(async |studio| {
            let web = studio.server("web");
            let api = machine("api", ssh("10.0.0.2")).connection(MachineConnection::new().jump(&web));
            studio.enroll(&environment("production").machines(&web)).await?;
            let checkout = studio.declaring(&environment("production").machines([&web, &api]))?;
            let [web, api] = ["machine:web", "machine:api"].try_map(str::parse::<Address>)?;
            let recording = checkout.update(|state| {
                state.hosts.insert(literal!(Id<Machine>, "api"), HOST_KEY.to_owned());
                state.place(&api, Request::completed(HostKey { key: Some(HOST_KEY.to_owned()) }, ()));
            });
            recording.await?;

            let plan = checkout.inspect().await?;
            let report = plan.drift.as_ref().ok_or("the plan compares nothing")?;
            let is_lost = |machine: &Address| report.differences.iter().any(|difference| difference.address == *machine && difference.fields.iter().any(|field| field.name == "resource"));
            let is_unread = |machine: &Address| report.unread.iter().any(|unread| unread.address.as_ref() == Some(machine));
            assert_eq!([&web, &api].map(|machine| (is_lost(machine), is_unread(machine))), [(true, true), (false, true)], "lost and unread, of the gone server and of the machine behind it: {plan}");
            let is_blamed = |failure: &&DeploymentError| {
                matches!(failure, DeploymentError::At { subject: Subject::Declared(machine), source: deref!(DeploymentError::At { subject: Subject::Declared(jump), source }) }
                    if *machine == api && *jump == web && source.find::<ProviderError>().and_then(ProviderError::refusal) == Some(Refusal::Absent))
            };
            assert_eq!(plan.inventory.failures.iter().filter(is_blamed).count(), 1, "the machine is unread for what happened to its jump host: {:?}", plan.inventory.failures);

            let removal = checkout.removal(naming(&[])?).await?;
            let settled = |machine: &Address| removal.outcomes.iter().filter(|outcome| outcome.target == Target::from(machine.clone())).map(|outcome| &outcome.settlement).collect_vec();
            assert_matches!((settled(&web).as_slice(), settled(&api).as_slice()), ([Settlement::Kept(Reason::Vanished)], [Settlement::Unavailable(_)]), "{:?}", removal.outcomes);
            Ok(())
        })
    };
    temp_env::with_var("ZIRBANA_MACHINE_API_KEY", Some(login.as_str()), reviewing)
}

#[test]
fn a_server_whose_adoption_failed_counts_as_missing_and_runs_on_once_it_is_retired() -> Outcome {
    studio(async |studio| {
        studio.stand("spare", 102, None);
        let worker = server("worker", studio.capacity().cpus(4)).adopt("spare").mark(OWNER.to_string());
        let (declared, address) = (environment("production").machines(&worker), "machine:worker".parse::<Address>()?);
        studio.losing(&Fault::LostRequest.at(1), Loss::Denied, &declared).await?;
        studio.edit("instances/spare", &json!({ "status_code": 102 }));

        let checkout = studio.declaring(&declared)?;
        let plan = checkout.inspect().await?;
        let planned = plan.changes.as_ref().and_then(|changes| changes.find(&address)).map(|change| change.action);
        assert_eq!((planned, plan.drift.as_ref().map(drift::Report::is_drifted)), (Some(Action::Adopt), Some(false)), "{plan}");
        let repaired = checkout.operate("state repair", async |operator| operator.settle(Requests::All).await).await?;
        assert_eq!(repaired.resources.get(&address).map(inspection::Settlement::is_open), Some(false), "{repaired}");

        studio.commit().await?;
        studio.edit("instances/spare", &json!({ "status_code": 103 }));
        let retiring = environment("production").retire_machines(retire_machine(&worker, studio.capacity(), "spare").storage(StorageDisposition::Delete));
        let released = studio.remove(&retiring, &[]).await?;
        let status = studio.incus.change(|objects| objects.get("instances/spare").map(|server| server["status_code"].clone()));
        assert_eq!((released, status), (owned(&["machine:worker"]), Some(json!(103))));
        Ok(())
    })
}

// --- [DATA]

#[rstest]
#[case::protected(None, |ledger: Disk| ledger.adopt("default/ledger"), true, &[(["disk:restored"].as_slice(), false), (["disk:ledger"].as_slice(), true)])]
#[case::needed_by_what_stays(None, |ledger: Disk| ledger.adopt("default/ledger"), false, &[
    (["disk:data"].as_slice(), false),
    (["snapshot:daily"].as_slice(), false),
    (["disk:restored"].as_slice(), true),
    (["disk:data", "snapshot:daily"].as_slice(), true),
])]
#[case::read_alone(None, |ledger: Disk| ledger.existing("default/ledger"), false, &[(["disk:ledger"].as_slice(), false), (["disk:restored"].as_slice(), true)])]
#[case::of_another_owner(Some(OWNER), |ledger: Disk| ledger.adopt("default/ledger"), false, &[(["disk:ledger"].as_slice(), false), (["disk:restored"].as_slice(), true)])]
fn a_removal_deletes_what_was_named_and_nothing_else(#[case] owner: Option<Uuid>, #[case] origin: fn(Disk) -> Disk, #[case] is_protected: bool, #[case] steps: &[(&[&str], bool)]) -> Outcome {
    studio(async |studio| {
        studio.store("ledger", owner);
        let web = studio.server("web");
        let detached = |name: &str| disk(name, &web).detached(true);
        let data = detached("data").size("20GiB");
        let daily = disk_snapshot("daily", &data);
        let restored = detached("restored").size("20GiB").snapshot(&daily).protect(is_protected);
        studio.release(&environment("production").machines(&web).disks([data, restored, origin(detached("ledger"))]).snapshots(daily)).await?;
        let ordered = objects(&studio.state().await?);
        assert!(["disk:data", "disk:restored", "snapshot:daily"].iter().all(|address| ordered.contains_key(*address)), "{ordered:?}");
        let mut kept = ordered.clone();
        for (named, is_removed) in steps {
            let gone = named.iter().copied().filter(|_| *is_removed).collect_vec();
            let reported = studio.remove(&environment("production"), named).await?;
            kept.retain(|address, _| !gone.contains(&address.as_str()));
            let standing = ordered.iter().filter(|(_, path)| studio.stands(path)).map(|(address, path)| (address.clone(), path.clone())).collect::<BTreeMap<_, _>>();
            assert_eq!((reported, objects(&studio.state().await?), standing), (owned(&gone), kept.clone(), kept.clone()), "after {named:?} was named");
            assert_eq!(studio.stands(&volume_path("ledger")), !gone.contains(&"disk:ledger"), "after {named:?} was named");
        }
        Ok(())
    })
}

#[rstest]
#[case::by_what_the_error_suggests(|order: &str| vec![order.to_owned()], true)]
#[case::by_both_of_its_names(|order: &str| vec!["disk:data".to_owned(), order.to_owned()], true)]
#[case::by_its_address_once_it_left_the_definition(|_: &str| vec!["disk:data".to_owned()], false)]
fn a_disk_that_a_failed_order_left_stays_until_it_is_named_and_then_makes_room_for_the_next(#[case] names: fn(&str) -> Vec<String>, #[case] is_declared: bool) -> Outcome {
    studio(async |studio| {
        let web = studio.server("web");
        let declaring = |is_declared: bool| environment("production").machines(&web).disks(is_declared.then(|| disk("data", &web).size("20GiB").detached(true)));
        let (declared, staying) = (declaring(true), declaring(is_declared));
        studio.fail(Some("No space left on device"));
        studio.release(&declared).await?;
        studio.fail(None);
        let order = left(&studio.state().await?, "disk:data")?;
        let failures = studio.apply(&declared).await?.outcome.into_errors();
        let suggested = failures
            .filter_map(|failure| failure.at("environment:production".parse::<Address>().ok()?).advice())
            .find_map(|call| if let SuggestedCall::Destroy(removal) = call { Some(removal.delete) } else { None });
        assert_eq!((suggested, studio.volumes()), (Some(BTreeSet::from([order.parse()?])), 1), "another order would leave a second disk");
        studio.commit().await?;

        assert_eq!((studio.remove(&staying, &[]).await?, studio.volumes()), (owned(&[]), 1), "nobody named it");
        let named = names(&order);
        let named = named.iter().map(String::as_str).collect_vec();
        assert_eq!((studio.remove(&staying, &named).await?, studio.volumes()), (owned(&[order.as_str()]), 0), "after {named:?} was named");
        studio.release(&declared).await?;
        assert_eq!((objects(&studio.state().await?).len(), studio.volumes()), (1, 1), "after the next apply");
        Ok(())
    })
}

#[test]
fn a_disk_whose_adoption_failed_stays_until_it_is_named_and_is_then_free_for_another() -> Outcome {
    studio(async |studio| {
        studio.store("ledger", None);
        let web = studio.server("web");
        let sized = |size: &str| environment("production").machines(&web).disks(disk("data", &web).adopt("default/ledger").size(size).detached(true));
        studio.losing(&Fault::LostRequest.at(1), Loss::Denied, &sized("30GiB")).await?;
        studio.commit().await?;
        let order = left(&studio.state().await?, "disk:data")?;
        assert_eq!(studio.remove(&environment("production"), &[]).await?, owned(&[]), "nobody named it");
        let released = studio.remove(&environment("production"), &["disk:data", &order]).await?;
        assert_eq!((released.contains(&order), studio.volumes(), studio.state().await?.record(&"disk:data".parse()?)), (true, 1, None), "the environment lets go of it");
        studio.release(&sized("20GiB")).await?;
        assert_eq!(objects(&studio.state().await?), BTreeMap::from([("disk:data".to_owned(), volume_path("ledger"))]), "another adoption takes it");
        Ok(())
    })
}

#[test]
fn a_disk_that_a_failed_replacement_left_goes_without_the_one_in_use() -> Outcome {
    studio(async |studio| {
        let web = studio.server("web");
        let [data, other] = ["data", "other"].map(|name| disk(name, &web).size("20GiB").detached(true));
        studio.release(&environment("production").machines(&web).disks([&data, &other])).await?;
        let ordered = objects(&studio.state().await?);
        let leaving = studio.checkout.update(|state| {
            let request = state.records.remove(&"disk:other".parse()?).and_then(|record| record.current).ok_or("the replacement has no request")?;
            let outcome = Some(record::Outcome { at: request.at, result: Err("the replacement failed at its supplier".to_owned()) });
            state.records.entry("disk:data".parse()?).or_default().abandoned.push(Request { outcome, ..request });
            Outcome::<_>::Ok(())
        });
        leaving.await??;
        let order = left(&studio.state().await?, "disk:data")?;
        assert_eq!(studio.remove(&environment("production").machines(&web).disks(&data), &[&order]).await?, owned(&[order.as_str()]));
        let standing = ordered.into_iter().filter(|(_, path)| studio.stands(path)).collect::<BTreeMap<_, _>>();
        assert_eq!((objects(&studio.state().await?), standing.len()), (standing, 1), "the disk in use");
        Ok(())
    })
}

// --- [UNKNOWN_OUTCOMES]

#[rstest]
#[case::of_a_disk("disk:data")]
#[case::of_a_server("machine:worker")]
fn an_unconfirmed_deletion_stays_one_request_until_its_object_is_known_to_be_gone(#[case] address: &str) -> Outcome {
    studio(async |studio| {
        studio.stand("worker", 102, None);
        let (web, worker) = (studio.server("web"), studio.server("worker"));
        studio.release(&environment("production").machines(&web).disks(disk("data", &web).size("20GiB").detached(true))).await?;
        studio.enroll(&environment("production").machines(&worker)).await?;
        let retiring = environment("production").retire_machines((address == "machine:worker").then(|| retire_machine(&worker, studio.capacity(), "worker").storage(StorageDisposition::Delete)));
        let data = Some(address).filter(|address| address.starts_with("disk:"));
        let path = objects(&studio.state().await?).remove(address).ok_or("the object is not recorded")?;
        studio.internet.written();

        let first = studio.remove_unanswered(&retiring, data.as_slice(), || studio.incus.change(|objects| objects.hide(&path, StatusCode::FORBIDDEN))).await?;
        let open = async || Outcome::<_>::Ok(studio.state().await?.record(&address.parse()?).and_then(|record| Some(record.open()?.id)));
        let request = open().await?.ok_or("the deletion left no open request")?;
        assert_eq!((first, studio.remove(&retiring, data.as_slice()).await?, open().await?), (owned(&[]), owned(&[]), Some(request)), "nobody knows whether {address} is gone");

        studio.incus.change(|objects| objects.show(&path));
        assert_eq!(studio.remove(&retiring, data.as_slice()).await?, owned(&[address]));
        let state = studio.state().await?;
        let settled = state.record(&address.parse()?).and_then(Record::removed).map(|removal| removal.id);
        assert_eq!((settled, state.hosts.is_empty(), studio.internet.written()), (Some(request), address == "machine:worker", 1), "the first request ends, and no other was sent");
        Ok(())
    })
}

#[test]
fn a_removal_without_an_answer_is_done_once_another_disk_has_that_name() -> Outcome {
    studio(async |studio| {
        let web = studio.server("web");
        studio.release(&environment("production").machines(&web).disks(disk("data", &web).size("20GiB").detached(true))).await?;
        let path = objects(&studio.state().await?).remove("disk:data").ok_or("the disk is not recorded")?;
        let name = path.rsplit('/').next().unwrap_or_default();
        let gone = studio.remove_unanswered(&environment("production"), &["disk:data"], || studio.store(name, Some(OWNER))).await?;
        assert_eq!((gone, objects(&studio.state().await?)), (owned(&["disk:data"]), BTreeMap::new()), "the disk of this environment is gone, whoever made the next one");
        studio.remove(&environment("production"), &["disk:data"]).await?;
        assert!(studio.stands(&path), "nobody deletes the disk of somebody else");
        Ok(())
    })
}
