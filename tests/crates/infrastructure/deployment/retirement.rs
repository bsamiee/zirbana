use core::assert_matches;
use core::convert::identity;
use core::slice;
use std::collections::{BTreeMap, BTreeSet};

use http::StatusCode;
use itertools::Itertools;
use nonempty_collections::nebts;
use rstest::rstest;
use russh::keys::ssh_key::LineEnding;
use serde_json::json;
use zirbana::literal;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{ProviderError, Refusal};
use zirbana_accounts_tests::{Loss, Outcome};
use zirbana_certificates::Domain;
use zirbana_certificates::acme::Order;
use zirbana_compute::machines::DiskRetention;
use zirbana_declarations::{Disk, Environment, MachineConnection, StorageDisposition};
use zirbana_declarations::{backups, disk, disk_snapshot, environment, machine, retire_machine, s3_compatible, ssh};
use zirbana_deployment::inspection;
use zirbana_deployment::plan::drift;
use zirbana_deployment::retirement::report::{self, Effect, Reason, Removal, ServerRemoval, Settlement, Target};
use zirbana_deployment::state::work::Infrastructure;
use zirbana_deployment::state::work::certificates::{CertificateRequest, Issuer, OrderProgress, OrderStage};
use zirbana_deployment::state::work::machines::HostKey;
use zirbana_deployment::{DeploymentError, FailureClass, RemovalSelection, SuggestedCall};
use zirbana_faults::Fault;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request, State};

use crate::aliases::HOST_KEY;
use crate::connections::key;
use crate::environments::{Checkout, OWNER, certified, naming};
use crate::provisioning::{Studio, studio, volume_path};
use crate::{closed, server};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn settlements<'outcomes>(outcomes: &'outcomes [report::Outcome], of: &Address) -> Vec<&'outcomes Settlement> {
    outcomes.iter().filter(|outcome| outcome.target == Target::from(of.clone())).map(|outcome| &outcome.settlement).collect()
}

impl Studio<'_> {
    async fn release(&self, declared: &Environment) -> Outcome {
        self.apply(declared).await?;
        self.commit().await
    }

    async fn commit(&self) -> Outcome { Ok(self.checkout.update(|state| state.commit_release(&BTreeSet::from([Segment::Release.into()])).map(drop)).await??) }

    async fn enroll(&self, name: &str) -> Outcome {
        self.recorded(&environment("production").machines(self.server(name))).await?;
        Ok(self.checkout.update(|state| state.hosts.insert(literal!(Id<Machine>, name), HOST_KEY.to_owned())).await.map(drop)?)
    }

    async fn remove(&self, declared: &Environment, data: &[&str]) -> Outcome<BTreeSet<String>> {
        let outcomes = match self.checkout.next(declared)?.remove(naming(data)?).await {
            Err(failure) if failure.class() == FailureClass::Refused => Vec::new(),
            applied => applied?.outcomes,
        };
        let ended = outcomes.into_iter().filter(|outcome| matches!(outcome.settlement, Settlement::Removed | Settlement::Absent | Settlement::Released));
        Ok(ended.map(|outcome| outcome.target.to_string()).collect())
    }

    async fn remove_unanswered(&self, declared: &Environment, data: &[&str], meanwhile: impl FnOnce()) -> Outcome<BTreeSet<String>> {
        let lost = Fault::LostReply.at(0);
        let (removed, ()) = lost.preempt(self.internet.losing_writes(&lost, Loss::Closed, self.remove(declared, data)), async { meanwhile() }).await;
        removed.ok_or("the removal never ended")?
    }

    async fn objects(&self) -> Outcome<BTreeMap<String, String>> {
        let path = |id: &str| match id.split('/').collect_vec().as_slice() {
            [_, volume] => volume_path(volume),
            [_, volume, snapshot] => format!("{}/snapshots/{snapshot}", volume_path(volume)),
            _ => format!("instances/{id}"),
        };
        let state = self.checkout.state().await?;
        Ok(state.records.keys().filter_map(|address| Some((address.to_string(), path(&state.object(address)?.identity.id)))).collect())
    }

    async fn failed_order(&self) -> Outcome<String> {
        let (state, data) = (self.checkout.state().await?, "disk:data".parse::<Address>()?);
        let order = state.record(&data).and_then(|record| Some(record.abandoned.first()?.id)).ok_or("no failed order is recorded")?;
        Ok(data.child(Segment::Order(order)).to_string())
    }

    fn holding(&self, data: impl FnOnce(Disk) -> Disk) -> Environment {
        let web = self.server("web");
        environment("production").machines(&web).disks(data(disk("data", &web).size("20GiB").detached(true)))
    }

    fn stands(&self, path: &str) -> bool { self.incus.change(|objects| objects.get(path).is_some()) }
    fn volumes(&self) -> usize { self.incus.change(|objects| objects.rows("storage-pools/default/volumes/custom").count()) }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn owned(addresses: &[&str]) -> BTreeSet<String> { addresses.iter().map(ToString::to_string).collect() }
fn retiring(machine: &str) -> Environment { environment("production").retire_machines(retire_machine(machine).storage(StorageDisposition::Delete)) }

fn ordered() -> Outcome<Request<Infrastructure>> {
    let request = CertificateRequest { issuer: Issuer::Public { directory: "https://ca.example/directory".to_owned(), profile: None } };
    let stage = OrderStage::Ordering(Order { names: nebts!["example.com".parse::<Domain>()?], .. });
    Ok(Request::open(request, OrderProgress { stage, .. }))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ENVIRONMENTS]

#[rstest]
#[case::with_its_workloads(RemovalSelection::Workloads, &["web"], 1, Some(FailureClass::Unavailable))]
#[case::after_its_last_machine(RemovalSelection::default(), &[], 1, None)]
#[case::while_a_machine_stands(RemovalSelection::default(), &["web"], 0, Some(FailureClass::Unavailable))]
fn a_removal_names_the_archives_that_outlive_it_while_their_store_is_down_and_fails_for_a_machine_alone_that_it_cannot_read(
    #[case] selection: RemovalSelection,
    #[case] machines: &[&str],
    #[case] told: usize,
    #[case] failed: Option<FailureClass>,
) -> Outcome {
    studio(async |studio| {
        let archived = environment("production").machines(machines.iter().map(|name| studio.server(name))).backup(backups(s3_compatible("archives", "http://127.0.0.1:1", "main")));
        let (outcomes, failures) = studio.checkout.next(&archived)?.remove(selection).await?.into_parts();
        let archives = outcomes.iter().filter(|outcome| matches!(&outcome.settlement, Settlement::Kept(Reason::Archived { prefix, .. }) if **prefix == *"tools/production/"));
        assert_eq!((archives.count(), DeploymentError::all(failures).err().map(|failure| failure.class())), (told, failed), "{outcomes:?}");
        Ok(())
    })
}

#[rstest]
#[case::that_answer(|| certified("example.com"))]
#[case::whose_renewal_is_ordered(|| Outcome::Ok(Record { latest: Some(ordered()?), ..certified("example.com")? }))]
#[case::whose_first_order_is_unfinished(|| Outcome::Ok(Record { latest: Some(ordered()?), .. }))]
#[tokio::test]
async fn an_environment_that_leaves_takes_its_certificates_along(#[case] recorded: fn() -> Outcome<Record<Infrastructure>>) -> Outcome {
    let (certificate, recorded) = ("route:example.com/certificate".parse::<Address>()?, recorded()?);
    let checkout = Checkout::with(&environment("production"))?;
    checkout.update(|state| state.records.insert(certificate.clone(), recorded)).await?;
    let applied = checkout.remove(RemovalSelection::Workloads).await?;
    let left = checkout.state().await?.record(&certificate).cloned().filter(|record| !record.is_vacant());
    assert_eq!((applied.is_partial(), left), (false, None), "{applied}");
    Ok(())
}

// --- [SERVERS]

#[test]
fn a_plan_names_the_disks_that_a_retired_server_takes_along_and_leaves() -> Outcome {
    studio(async |studio| {
        studio.store("ledger", None);
        studio.stand("worker", 102, Some("ledger"));
        studio.enroll("worker").await?;
        let removals = studio.checkout.next(&retiring("machine:worker"))?.removal(naming(&[])?).await?.removals;
        let [Removal { effect: Effect::Server(ServerRemoval { disks, .. }), .. }] = removals.as_slice() else {
            return Err(format!("one server goes: {removals:?}").into());
        };
        let retained = disks.iter().map(|disk| (disk.id.as_deref(), disk.retention)).collect::<BTreeMap<_, _>>();
        assert_eq!(retained, BTreeMap::from([(None, DiskRetention::Delete), (Some("default/ledger"), DiskRetention::Retain)]));
        Ok(())
    })
}

#[test]
fn a_jump_host_stays_for_the_silent_machine_behind_it_which_is_neither_lost_nor_given_up_once_its_server_is_gone() -> Outcome {
    let login = key(1).to_openssh(LineEnding::LF)?;
    let reviewing = || {
        studio(async |studio| {
            studio.stand("web", 102, None);
            studio.enroll("web").await?;
            let web = studio.server("web");
            let behind = machine("api", ssh("10.0.0.2")).connection(MachineConnection::new().jump(&web));
            let checkout = studio.checkout.next(&environment("production").machines([&web, &behind]))?;
            let ([jump, api], host_key) = (["machine:web", "machine:api"].try_map(str::parse::<Address>)?, key(2).public_key().to_string());
            let recording = checkout.update(|state| {
                state.place(&api, Request::completed(HostKey { key: Some(host_key.clone()) }, ()));
                state.hosts.insert(literal!(Id<Machine>, "api"), host_key);
                state.declared = checkout.document.environments.first().cloned().map(Box::new);
            });
            recording.await?;
            let retiring = retiring("machine:web");
            assert_eq!((studio.remove(&retiring, &[]).await?, studio.stands("instances/web")), (owned(&[]), true), "nothing else leads to the machine that did not answer");

            studio.incus.change(|objects| objects.remove("instances/web"));
            let plan = checkout.inspect().await?;
            let report = plan.drift.as_ref().ok_or("the plan compares nothing")?;
            let is_lost = |machine: &Address| report.differences.get(machine).into_iter().flatten().any(|field| field.name == "resource");
            let is_unread = |machine: &Address| report.unread.iter().any(|unread| unread.address.as_ref() == Some(machine));
            assert_eq!([&jump, &api].map(|machine| (is_lost(machine), is_unread(machine))), [(true, true), (false, true)], "lost and unread, of the gone server and of the machine behind it: {plan}");
            let is_blamed = |failure: &&DeploymentError| {
                let is_absent = failure.find().and_then(ProviderError::refusal) == Some(Refusal::Absent);
                is_absent && failure.causes().any(|cause| cause.site().is_some_and(|site| site.subject == api))
            };
            assert_eq!(plan.inventory.failures.iter().filter(is_blamed).count(), 1, "the machine is unread for what happened to its jump host: {:?}", plan.inventory.failures);
            let outcomes = checkout.removal(naming(&[])?).await?.outcomes;
            assert_matches!((settlements(&outcomes, &jump).as_slice(), settlements(&outcomes, &api).as_slice()), ([Settlement::Kept(Reason::Vanished)], [Settlement::Unavailable(_)]), "{outcomes:?}");

            studio.remove(&retiring, &["machine:api"]).await?;
            assert_eq!(studio.checkout.state().await?.hosts, BTreeMap::new(), "one removal forgets both");
            Ok(())
        })
    };
    temp_env::with_var("ZIRBANA_MACHINE_API_KEY", Some(login.as_str()), reviewing)
}

#[tokio::test]
async fn a_saved_removal_goes_on_after_a_cut_that_left_a_machine_forgotten_under_an_unfinished_release() -> Outcome {
    let released = Checkout::with(&environment("production").machines(closed("old")))?;
    released.update(|state| state.hosts.insert(literal!(Id<Machine>, "old"), HOST_KEY.to_owned())).await?;
    released.apply().await?;
    let checkout = released.next(&environment("production"))?;
    let saved = checkout.removal(naming(&["machine:old"])?).await?;
    let applying = async || checkout.operate("destroy", async |operator| saved.apply(operator).await).await;
    let forgotten = async {
        while !checkout.state().await?.hosts.is_empty() {}
        Outcome::Ok(())
    };
    tokio::select! {
        biased;
        seen = forgotten => seen?,
        applied = applying() => drop(applied?),
    }
    let (resumed, state) = (applying().await?, checkout.state().await?);
    let left = (settlements(&resumed.outcomes, &"machine:old".parse()?), state.hosts.len(), state.releases.pending().is_some());
    assert_eq!(left, (vec![&Settlement::Absent], 0, true), "{resumed}");
    Ok(())
}

#[test]
fn a_server_whose_adoption_failed_counts_as_missing_and_runs_on_once_it_is_retired() -> Outcome {
    studio(async |studio| {
        studio.stand("spare", 102, None);
        let worker = server("worker", studio.capacity().cpus(4)).adopt("spare").mark(OWNER.to_string());
        let (declared, address) = (environment("production").machines(&worker), "machine:worker".parse::<Address>()?);
        studio.losing(&Fault::LostRequest.at(1), Loss::Denied, &declared).await?;
        studio.edit("instances/spare", &json!({ "status_code": 102 }));

        let checkout = studio.checkout.next(&declared)?;
        let plan = checkout.inspect().await?;
        let planned = plan.changes.as_ref().and_then(|changes| changes.find(&address)).map(|change| change.action);
        assert_eq!((planned, plan.drift.as_ref().map(drift::Report::is_drifted)), (Some(Action::Adopt), Some(false)), "{plan}");
        let repaired = checkout.operate("state repair", async |operator| operator.settle(None).await).await?;
        assert_eq!(repaired.resources.get(&address).map(inspection::Settlement::is_open), Some(false), "{repaired}");

        studio.commit().await?;
        studio.edit("instances/spare", &json!({ "status_code": 103 }));
        let released = studio.remove(&retiring("machine:worker"), &[]).await?;
        let status = studio.incus.change(|objects| objects.get("instances/spare").map(|server| server["status_code"].clone()));
        assert_eq!((released, status), (owned(&["machine:worker"]), Some(json!(103))));
        Ok(())
    })
}

// --- [DATA]

#[rstest]
#[case::protected(|ledger: Disk| ledger.adopt("default/ledger"), |restored: Disk| restored.protect(true), &["disk:restored"], &[&["disk:ledger"][..]])]
#[case::needed_by_what_stays(
    |ledger: Disk| ledger.adopt("default/ledger"), identity,
    &["disk:data", "snapshot:daily"], &[&["disk:restored"][..], &["disk:data", "snapshot:daily"]]
)]
#[case::read_alone(|ledger: Disk| ledger.existing("default/ledger"), identity, &["disk:ledger"], &[&["disk:restored"][..]])]
fn a_removal_deletes_what_was_named_and_nothing_else(#[case] ledger: fn(Disk) -> Disk, #[case] restored: fn(Disk) -> Disk, #[case] staying: &[&str], #[case] going: &[&[&str]]) -> Outcome {
    studio(async |studio| {
        studio.store("ledger", None);
        let web = studio.server("web");
        let detached = |name: &str| disk(name, &web).detached(true);
        let data = detached("data").size("20GiB");
        let daily = disk_snapshot("daily", &data);
        let restored = restored(detached("restored").size("20GiB").snapshot(&daily));
        studio.release(&environment("production").machines(&web).disks([data, restored, ledger(detached("ledger"))]).snapshots(daily)).await?;
        let ordered = studio.objects().await?;
        assert!(["disk:data", "disk:ledger", "disk:restored", "snapshot:daily"].iter().all(|address| ordered.contains_key(*address)), "{ordered:?}");
        let mut kept = ordered.clone();
        for (named, gone) in staying.iter().map(|address| (slice::from_ref(address), &[][..])).chain(going.iter().map(|named| (*named, *named))) {
            let reported = studio.remove(&environment("production"), named).await?;
            kept.retain(|address, _| !gone.contains(&address.as_str()));
            let standing = ordered.clone().into_iter().filter(|(_, path)| studio.stands(path)).collect();
            assert_eq!((reported, studio.objects().await?, standing), (owned(gone), kept.clone(), kept.clone()), "after {named:?} was named");
        }
        Ok(())
    })
}

#[rstest]
#[case::by_what_the_error_suggests(|studio: &Studio<'_>| studio.holding(identity), |order: &str| vec![order.to_owned()])]
#[case::by_both_of_its_names(|studio: &Studio<'_>| studio.holding(identity), |order: &str| vec!["disk:data".to_owned(), order.to_owned()])]
#[case::by_its_address_once_it_left_the_definition(|studio: &Studio<'_>| environment("production").machines(studio.server("web")), |_: &str| vec!["disk:data".to_owned()])]
fn a_disk_that_a_failed_order_left_stays_until_it_is_named_and_then_makes_room_for_the_next(#[case] staying: fn(&Studio<'_>) -> Environment, #[case] names: fn(&str) -> Vec<String>) -> Outcome {
    studio(async |studio| {
        let (declared, staying) = (studio.holding(identity), staying(studio));
        let ending = |status: u16, reason: &str| studio.incus.change(|objects| objects.publish("operations", &json!({ "status_code": status, "err": reason })));
        ending(400, "No space left on device");
        studio.release(&declared).await?;
        ending(200, "");
        let (order, production) = (studio.failed_order().await?, "environment:production".parse::<Address>()?);
        let mut advice = studio.apply(&declared).await?.outcome.into_errors().filter_map(|failure| failure.at(production.clone()).advice());
        let suggested = advice.find_map(|call| if let SuggestedCall::Destroy(removal) = call { Some(removal.selection) } else { None });
        assert_eq!((suggested, studio.volumes()), (Some(naming(&[&order])?), 1), "another order would leave a second disk");
        studio.commit().await?;

        assert_eq!((studio.remove(&staying, &[]).await?, studio.volumes()), (owned(&[]), 1), "nobody named it");
        let named = names(&order);
        assert_eq!((studio.remove(&staying, &named.iter().map(String::as_str).collect_vec()).await?, studio.volumes()), (owned(&[&order]), 0), "after {named:?} was named");
        studio.release(&declared).await?;
        assert_eq!((studio.objects().await?.len(), studio.volumes()), (1, 1), "after the next apply");
        Ok(())
    })
}

#[test]
fn a_disk_whose_adoption_failed_stays_until_it_is_named_and_is_then_free_for_another() -> Outcome {
    studio(async |studio| {
        studio.store("ledger", None);
        studio.losing(&Fault::LostRequest.at(1), Loss::Denied, &studio.holding(|data| data.adopt("default/ledger").size("30GiB"))).await?;
        studio.commit().await?;
        let order = studio.failed_order().await?;
        assert_eq!(studio.remove(&environment("production"), &[]).await?, owned(&[]), "nobody named it");
        let released = studio.remove(&environment("production"), &["disk:data", &order]).await?;
        assert_eq!((released.contains(&order), studio.volumes(), studio.checkout.state().await?.record(&"disk:data".parse()?)), (true, 1, None), "the environment lets go of it");
        studio.release(&studio.holding(|data| data.adopt("default/ledger"))).await?;
        assert_eq!(studio.objects().await?, BTreeMap::from([("disk:data".to_owned(), volume_path("ledger"))]), "another adoption takes it");
        Ok(())
    })
}

#[test]
fn a_disk_that_a_failed_replacement_left_goes_without_the_one_in_use() -> Outcome {
    studio(async |studio| {
        let web = studio.server("web");
        let [data, other] = ["data", "other"].map(|name| disk(name, &web).size("20GiB").detached(true));
        studio.release(&environment("production").machines(&web).disks([&data, &other])).await?;
        let leaving = studio.checkout.update(|state| -> Outcome {
            let request = state.records.remove(&"disk:other".parse::<Address>()?).and_then(|record| record.current).ok_or("the replacement has no request")?;
            let rejected = State::Rejected { at: request.at, reason: "the replacement failed at its supplier".to_owned() };
            state.records.entry("disk:data".parse()?).or_default().abandoned.push(Request { state: rejected, ..request });
            Ok(())
        });
        leaving.await??;
        let (order, used) = (studio.failed_order().await?, studio.objects().await?);
        assert_eq!(studio.remove(&environment("production").machines(&web).disks(&data), &[&order]).await?, owned(&[&order]));
        let is_standing = used.values().all(|path| studio.stands(path));
        assert_eq!((studio.objects().await?, is_standing, studio.volumes()), (used, true, 1), "the disk in use");
        Ok(())
    })
}

// --- [UNKNOWN_OUTCOMES]

#[rstest]
#[case::of_a_disk("disk:data", &["disk:data"], |_: &Studio<'_>| environment("production"))]
#[case::of_a_server("machine:worker", &[], |_: &Studio<'_>| retiring("machine:worker"))]
fn an_unconfirmed_deletion_stays_one_request_until_its_object_is_known_to_be_gone(#[case] address: &str, #[case] data: &[&str], #[case] leaving: fn(&Studio<'_>) -> Environment) -> Outcome {
    studio(async |studio| {
        studio.store("ledger", None);
        studio.stand("worker", 102, Some("ledger"));
        studio.release(&studio.holding(identity)).await?;
        studio.enroll("worker").await?;
        let (leaving, target) = (leaving(studio), address.parse::<Address>()?);
        let path = studio.objects().await?.remove(address).ok_or("the object is not recorded")?;
        studio.internet.written();

        let first = studio.remove_unanswered(&leaving, data, || studio.incus.change(|objects| objects.hide(&path, StatusCode::FORBIDDEN))).await?;
        let open = async || Outcome::<_>::Ok(studio.checkout.state().await?.record(&target).and_then(|record| Some(record.open()?.id)));
        let request = open().await?.ok_or("the deletion left no open request")?;
        assert_eq!((first, studio.remove(&leaving, data).await?, open().await?), (owned(&[]), owned(&[]), Some(request)), "nobody knows whether {address} is gone");

        studio.incus.change(|objects| objects.show(&path));
        assert_eq!(studio.remove(&leaving, data).await?, owned(&[address]));
        let state = studio.checkout.state().await?;
        let settled = state.record(&target).and_then(Record::removed).map(|removal| removal.id);
        assert_eq!((settled, state.hosts.is_empty(), studio.internet.written()), (Some(request), data.is_empty(), 1), "the first request ends, and no other was sent");
        assert_eq!([studio.stands(&path), studio.stands(&volume_path("ledger"))], [false, true], "nobody named the disk at that server");
        Ok(())
    })
}

#[test]
fn a_removal_without_an_answer_is_done_once_another_disk_has_that_name() -> Outcome {
    studio(async |studio| {
        studio.release(&studio.holding(identity)).await?;
        let path = studio.objects().await?.remove("disk:data").ok_or("the disk is not recorded")?;
        let name = path.rsplit('/').next().unwrap_or_default();
        let gone = studio.remove_unanswered(&environment("production"), &["disk:data"], || studio.store(name, Some(OWNER))).await?;
        assert_eq!((gone, studio.objects().await?), (owned(&["disk:data"]), BTreeMap::new()), "the disk of this environment is gone, whoever made the next one");
        studio.remove(&environment("production"), &["disk:data"]).await?;
        assert!(studio.stands(&path), "nobody deletes the disk of somebody else");
        Ok(())
    })
}

#[test]
fn a_disk_of_others_under_the_name_of_ours_ends_a_removal_that_was_sent_and_no_other_one() -> Outcome {
    studio(async |studio| {
        studio.release(&studio.holding(identity)).await?;
        let (leaving, recorded) = (environment("production"), studio.objects().await?);
        let path = recorded.get("disk:data").ok_or("the disk is not recorded")?;
        let marked = |owner| studio.edit(path, &json!({ "config": { "user.owning-request": owner } }));
        let owner = studio.checkout.state().await?.object(&"disk:data".parse()?).and_then(|disk| disk.owner);
        marked(Some(OWNER));
        assert_eq!((studio.remove(&leaving, &["disk:data"]).await?, studio.objects().await?), (owned(&[]), recorded.clone()), "nobody has asked for the removal of ours yet");
        marked(owner);

        let first = studio.remove_unanswered(&leaving, &["disk:data"], || studio.incus.change(|objects| objects.hide(path, StatusCode::FORBIDDEN))).await?;
        studio.incus.change(|objects| objects.show(path));
        studio.store(path.rsplit('/').next().unwrap_or_default(), Some(OWNER));
        let next = studio.remove(&leaving, &["disk:data"]).await?;
        assert_eq!((first, next, studio.objects().await?), (owned(&[]), owned(&["disk:data"]), BTreeMap::new()), "the next run ends what the first one sent");
        assert!(studio.stands(path), "nobody deletes the disk of somebody else");
        Ok(())
    })
}
