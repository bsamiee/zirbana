use core::time::Duration;
use std::sync::Arc;

use jiff::Timestamp;
use reqwest::{Method, StatusCode, header::AUTHORIZATION};
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Identity, ObjectReference, Owner, Provider, Refusal, Supplier, digitalocean};
use zirbana_accounts_tests::{Bytes, Cloud, Loss, Objects, Outcome, Reply, Request, Shelf, online, reply, swept};
use zirbana_compute::fencing::{Ending, Evidence, FenceError, Halted, fence};
use zirbana_compute::machines::{Change, Machine, Power, PowerState};

use crate::accounts::{OWNER, WEB, ZONE, account, found, server, stock_azure};
use crate::incus::silent;
use crate::machines::without_reason;

// --- [FIXTURES] ------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_mins(10);

const VPS: &str = "api/vps/v1/virtual-machines/7000";

const UNPROVEN: Result<Evidence, Option<Refusal>> = Err(None);

const ONLY_ITS_DELETION: Result<Evidence, Option<Refusal>> = Err(Some(Refusal::Unsupported("")));

fn powered(objects: &mut Objects, states: &[&str]) {
    objects.publish("instanceView", &json!({ "statuses": states.iter().map(|state| json!({ "code": state })).collect::<Vec<_>>() }));
    stock_azure(objects, WEB, &json!({ "vmId": "7000" }));
}

fn azure(states: &'static [&'static str]) -> Shelf { Shelf::azure(move |objects| powered(objects, states)) }

fn google(stated: Value) -> Shelf {
    Shelf::google(move |objects| {
        objects.publish("instances", &json!({ "name": "web", "id": "7000", "status": "RUNNING", "labels": { "owning-request": OWNER } }));
        objects.stock("instances", &format!("{ZONE}/instances/{}", stated.get("name").and_then(Value::as_str).unwrap_or("web")), &stated);
    })
}

fn tpu() -> Shelf { google(json!({ "machineType": "zones/us-central1-a/machineTypes/ct5lp-hightpu-4t" })) }

fn ec2(stated: Value) -> Shelf {
    Shelf::aws(move |objects| {
        let (state, reason) = (json!({ "code": 80, "name": "stopped" }), json!({ "code": "Client.UserInitiatedShutdown" }));
        let own = json!([{ "key": "owning-request", "value": OWNER }]);
        objects.publish("Instances", &json!({ "instanceId": "7000", "instanceState": state, "stateReason": reason, "tagSet": { "item": own } }));
        objects.stock("Instances", "Instances/7000", &stated);
    })
}

fn incus(stated: Value) -> Shelf {
    Shelf::incus(move |objects| {
        objects.publish("instances", &stated);
        objects.stock("instances", "instances/web", &json!({ "name": "web", "config": { "volatile.uuid": "7000", "user.owning-request": OWNER } }));
    })
}

fn locked() -> Shelf {
    Shelf::digitalocean(|objects| {
        objects.stock("droplets", "droplets/7000", &json!({ "id": 7000, "locked": true, "region": { "slug": "fra1" }, "tags": [digitalocean::owner_tag(OWNER)] }));
        objects.stock("actions", "droplets/7000/actions/1", &json!({ "id": 1, "status": "in-progress", "type": "snapshot" }));
    })
}

fn unlock(request: &Request<Bytes>) -> Option<Request<Bytes>> {
    let is_asked = request.method() == Method::GET && request.uri().path().ends_with("/droplets/7000/actions");
    let released = Request::builder().method(Method::PATCH).uri("/v2/droplets/7000").header(AUTHORIZATION, "Bearer token").body(Bytes::from_static(br#"{ "locked": false }"#));
    released.ok().filter(|_| is_asked)
}

fn backing_up(refusal: u16) -> Arc<Shelf> {
    Arc::new(Shelf::hostinger(move |objects| {
        objects.publish("lockedStatus", &json!(refusal));
        objects.stock("virtual-machines", VPS, &json!({ "id": 7000, "hostname": format!("{}.internal", Owner::name("vm", OWNER)), "actions_lock": "locked" }));
        objects.stock("ongoing-action", &format!("{VPS}/ongoing-action"), &json!({ "name": "Create backup action", "action": "ct_backup_create", "time": 600 }));
    }))
}

fn until_somebody_asks(shelf: Arc<Shelf>) -> impl Cloud + 'static {
    let server = Arc::clone(&shelf);
    shelf.altered(move |request, answer| {
        if request.uri().path().ends_with("/ongoing-action") {
            server.change(|objects| {
                objects.edit(VPS, &json!({ "actions_lock": "unlocked" }));
            });
        }
        answer
    })
}

fn refuse_cut(request: &Request<Bytes>) -> Option<Reply> { request.uri().path().ends_with("/deallocate").then(|| reply(StatusCode::CONFLICT, r#"{ "error": { "code": "OperationNotAllowed" } }"#)) }

async fn fenced(machines: &dyn Supplier<Machine>, server: ObjectReference, ending: Ending) -> Outcome<Result<Evidence, Option<Refusal>>> {
    let reference = ObjectReference { account: machines.account().await?, ..server };
    match fence(machines, &reference, ending, Uuid::new_v4(), WITHIN).await {
        Ok(halted) => Ok(Ok(halted.evidence)),
        Err(FenceError::Unproven(reason)) if matches!(reason.refusal(), Some(Refusal::State(_))) => Ok(UNPROVEN),
        Err(FenceError::Failed(reason)) if let Some(refusal) = reason.refusal() => Ok(Err(Some(without_reason(refusal)))),
        Err(unexplained) => Err(unexplained.into()),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::running(Provider::Azure, azure(&["PowerState/running"]), server(WEB), Ok(Evidence::Off), 1)]
#[case::shut_down_by_its_guest(Provider::Azure, azure(&["PowerState/stopped"]), server(WEB), Ok(Evidence::Off), 1)]
#[case::off_already(Provider::Azure, azure(&["PowerState/deallocated"]), server(WEB), Ok(Evidence::Off), 0)]
#[case::hibernated(Provider::Azure, azure(&["PowerState/deallocated", "HibernationState/Hibernated"]), server(WEB), Ok(Evidence::Suspended), 0)]
#[case::gone(Provider::Azure, Shelf::azure(|_| ()), server(WEB), Ok(Evidence::Gone), 0)]
#[case::whose_boot_disk_goes_with_the_power(
    Provider::Azure,
    Shelf::azure(|objects| {
        objects.publish("virtualMachines", &json!({ "properties": { "storageProfile": { "osDisk": { "diffDiskSettings": { "option": "Local" } } } } }));
        powered(objects, &["PowerState/running"]);
    }),
    server(WEB),
    ONLY_ITS_DELETION,
    0
)]
#[case::of_another_owner(Provider::Azure, azure(&["PowerState/running"]), ObjectReference { owner: Some(Uuid::from_u128(8)), ..server(WEB) }, Err(Some(Refusal::Foreign)), 0)]
#[case::another_under_its_name(
    Provider::Azure,
    azure(&["PowerState/running"]),
    ObjectReference { identity: Identity { id: WEB.to_owned(), immutable: "6000".to_owned() }, ..server(WEB) },
    Err(Some(Refusal::Replaced)),
    0
)]
#[case::without_a_recorded_owner(Provider::Azure, azure(&["PowerState/running"]), ObjectReference { owner: None, ..server(WEB) }, Err(Some(Refusal::Invalid(""))), 0)]
#[case::running_at_google(Provider::Google, google(json!({})), server("web"), Ok(Evidence::Off), 1)]
#[case::suspended(Provider::Google, google(json!({ "status": "SUSPENDED" })), server("web"), Ok(Evidence::Suspended), 0)]
#[case::renamed_and_off(Provider::Google, google(json!({ "name": "former", "status": "TERMINATED" })), server("web"), Ok(Evidence::Off), 0)]
#[case::renamed_and_started_again(Provider::Google, google(json!({ "name": "former" })), server("web"), Err(Some(Refusal::Replaced)), 0)]
#[case::that_only_its_deletion_ends(Provider::Google, tpu(), server("web"), ONLY_ITS_DELETION, 0)]
#[case::whose_group_starts_it_again(
    Provider::Google,
    google(json!({ "metadata": { "items": [{ "key": "created-by", "value": "projects/7/zones/us-central1-a/instanceGroupManagers/web" }] } })),
    server("web"),
    UNPROVEN,
    1
)]
#[case::stopped_by_its_owner(Provider::Aws, ec2(json!({})), server("7000"), Ok(Evidence::Off), 0)]
#[case::interrupted_until_there_is_capacity(Provider::Aws, ec2(json!({ "instanceLifecycle": "spot", "stateReason": { "code": "Server.SpotInstanceShutdown" } })), server("7000"), UNPROVEN, 0)]
#[case::of_an_auto_scaling_group(
    Provider::Aws,
    ec2(json!({ "tagSet": { "item": [{ "key": "owning-request", "value": OWNER }, { "key": "aws:autoscaling:groupName", "value": "web" }] } })),
    server("7000"),
    UNPROVEN,
    0
)]
#[case::frozen_until_its_next_snapshot_thaws_it(Provider::Incus, incus(json!({ "status_code": 110 })), server("web"), Ok(Evidence::Off), 1)]
#[case::stopped_with_its_memory_which_its_next_start_brings_back(Provider::Incus, incus(json!({ "stateful": true })), server("web"), Ok(Evidence::Suspended), 0)]
fn a_server_is_off_by_proof_alone_and_is_cut_only_if_it_is_ours(
    #[case] provider: Provider,
    #[case] shelf: Shelf,
    #[case] server: ObjectReference,
    #[case] want: Result<Evidence, Option<Refusal>>,
    #[case] written: usize,
) -> Outcome {
    online(shelf, async |internet| {
        let account = account(provider, internet).await?;
        assert_eq!((fenced(&*account, server, Ending::Cut).await?, internet.written()), (want, written));
        Ok(())
    })
}

#[rstest]
#[case::at_azure_until_that_operation_ends(Provider::Azure, azure(&["PowerState/running"]).answering(2, refuse_cut), server(WEB), Ok(Evidence::Off))]
#[case::at_azure_for_longer_than_the_fence_waits(Provider::Azure, azure(&["PowerState/running"]).answering(usize::MAX, refuse_cut), server(WEB), UNPROVEN)]
#[case::on_a_droplet_until_its_snapshot_ends(Provider::Digitalocean, locked().preceded(1, unlock), server("7000"), Ok(Evidence::Off))]
#[case::on_a_droplet_for_longer_than_the_fence_waits(Provider::Digitalocean, locked(), server("7000"), UNPROVEN)]
#[case::on_a_vps_until_its_backup_ends(Provider::Hostinger, until_somebody_asks(backing_up(422)), server("7000"), Ok(Evidence::Off))]
#[case::on_a_vps_for_longer_than_the_fence_waits(Provider::Hostinger, backing_up(409), server("7000"), UNPROVEN)]
#[case::on_a_cluster_member_that_does_not_answer(Provider::Incus, silent(), server("web"), UNPROVEN)]
fn a_fence_waits_while_its_supplier_cannot_cut(
    #[case] provider: Provider,
    #[case] cloud: impl Cloud + 'static,
    #[case] server: ObjectReference,
    #[case] want: Result<Evidence, Option<Refusal>>,
) -> Outcome {
    online(cloud, async |internet| {
        assert_eq!(fenced(&*account(provider, internet).await?, server, Ending::Cut).await?, want);
        Ok(())
    })
}

#[test]
fn a_server_that_only_its_deletion_ends_is_gone_after_it() -> Outcome {
    online(tpu(), async |internet| {
        assert_eq!(fenced(&*account(Provider::Google, internet).await?, server("web"), Ending::Deletion).await?, Ok(Evidence::Gone));
        Ok(())
    })
}

#[test]
fn a_server_is_not_proven_gone_by_an_account_that_was_never_recorded() -> Outcome {
    online(Shelf::azure(|_| ()), async |internet| {
        let read = Halted::read(&*account(Provider::Azure, internet).await?, &server(WEB)).await;
        assert_eq!(read.err().and_then(|error| error.refusal()).map(without_reason), Some(Refusal::Invalid("")), "another subscription can still hold it");
        Ok(())
    })
}

#[test]
fn a_fence_outlasts_each_lost_request_and_reply_and_claims_no_more_than_azure_did() -> Outcome {
    online(azure(&["PowerState/running"]), async |internet| {
        let (account, web) = (account(Provider::Azure, internet).await?, server(WEB));
        for &(fault, loss) in internet.losses() {
            swept(fault, async |point| {
                internet.reset().await?;
                let fenced = internet.losing(point, loss, fence(&*account, &web, Ending::Cut, Uuid::new_v4(), WITHIN)).await;
                let is_halted = Halted::read(&*account, &web).await?.1.is_some();
                let is_denied = loss == Loss::Denied && matches!(fenced, Err(FenceError::Failed(_)));
                assert!(is_denied || (fenced.is_ok() && is_halted), "{point} {loss} ends in {fenced:?}, halted: {is_halted}");
                Ok(())
            })
            .await?;
        }
        Ok(())
    })
}

#[rstest]
#[case::whose_former_member_restarted("alpha", "Online", &[], Some(Evidence::Off))]
#[case::whose_former_member_ran_all_the_time("beta", "Online", &[], None)]
#[case::whose_former_member_is_silent("gamma", "Offline", &[], None)]
#[case::with_a_silent_member_it_can_have_been_on_since("alpha", "Offline", &[], None)]
#[case::that_restarts_and_has_only_stopped_yet("", "Online", &["restart"], None)]
fn an_instance_is_off_only_where_no_copy_of_it_can_go_on(
    #[case] origin: &'static str,
    #[case] gamma: &'static str,
    #[case] operations: &'static [&'static str],
    #[case] want: Option<Evidence>,
) -> Outcome {
    const CENTURY: i64 = 100 * 365 * 24 * 3_600;
    let shelf = Shelf::incus(move |objects| {
        let web = json!({ "name": "web", "location": "delta", "last_used_at": "2026-12-01T00:00:00Z", "config": { "volatile.evacuate.origin": origin } });
        objects.stock("instances", "instances/web", &web);
        objects.publish("members", &json!({ "status": "Online", "message": "Fully operational" }));
        for (member, status) in [("alpha", "Online"), ("beta", "Online"), ("gamma", gamma), ("delta", "Online")] {
            objects.stock("members", &format!("cluster/members/{member}"), &json!({ "server_name": member, "status": status }));
        }
        for (member, uptime) in [("alpha", 60), ("beta", CENTURY), ("delta", CENTURY)] {
            objects.stock("sysinfo", &format!("cluster/members/{member}/state"), &json!({ "sysinfo": { "uptime": uptime } }));
        }
        for id in operations {
            let operation = json!({ "id": id, "class": "task", "status_code": 103, "created_at": "2026-12-29T10:00:00Z", "resources": { "instances": ["/1.0/instances/web"] } });
            objects.stock("operations", &format!("operations/{id}"), &operation);
        }
    });
    online(shelf, async |internet| {
        let machine = found::<Machine>(&*account(Provider::Incus, internet).await?, "web").await?;
        assert_eq!((machine.observed.power, Halted::of(&machine, Timestamp::UNIX_EPOCH).map(|halted| halted.evidence)), (PowerState::Stopped, want), "{machine:?}");
        Ok(())
    })
}

#[rstest]
#[case::off(Provider::Azure, azure(&["PowerState/running"]), server(WEB), Power::Off, PowerState::Stopped, 2)]
#[case::off_after_its_guest_shut_down(Provider::Azure, azure(&["PowerState/stopped"]), server(WEB), Power::Off, PowerState::Stopped, 1)]
#[case::on_from_its_hibernation(Provider::Azure, azure(&["PowerState/deallocated", "HibernationState/Hibernated"]), server(WEB), Power::On, PowerState::Running, 1)]
#[case::off_from_its_suspension(Provider::Google, google(json!({ "status": "SUSPENDED" })), server("web"), Power::Off, PowerState::Stopped, 2)]
fn a_power_change_sends_what_the_state_of_the_server_needs(
    #[case] provider: Provider,
    #[case] shelf: Shelf,
    #[case] server: ObjectReference,
    #[case] power: Power,
    #[case] want: PowerState,
    #[case] written: usize,
) -> Outcome {
    online(shelf, async |internet| {
        let account = account(provider, internet).await?;
        let machines: &dyn Supplier<Machine> = &*account;
        let settled = machines.settle(&server, &Change::Power(power), Uuid::new_v4(), WITHIN).await?;
        assert_eq!((settled.observed.power, internet.written()), (want, written), "Azure bills a server its guest shut down until it is deallocated, and Google stops none that is suspended");
        Ok(())
    })
}
