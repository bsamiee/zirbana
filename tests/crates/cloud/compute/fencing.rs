use core::time::Duration;

use futures::FutureExt;
use jiff::Timestamp;
use reqwest::{Method, StatusCode, header::AUTHORIZATION};
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{ObjectReference, Owner, Provider, ProviderError, Refusal, Supplier, digitalocean};
use zirbana_accounts_tests::{Bytes, Cloud, Loss, Objects, Outcome, Reply, Request, Shelf, online, reply};
use zirbana_compute::fencing::{Ending, Evidence, Halted, fence};
use zirbana_compute::machines::{Change, Machine, Power, PowerState};

use crate::accounts::{OWNER, WEB, ZONE, account, found, server, stock_azure};
use crate::incus::silent;
use crate::machines::without_reason;

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_mins(10);

const UNPROVEN: Result<Evidence, Option<Refusal>> = Err(None);
const ONLY_ITS_DELETION: Result<Evidence, Option<Refusal>> = Err(Some(Refusal::Unsupported("")));

// --- [FIXTURES] ------------------------------------------------------------------------

fn powered(objects: &mut Objects, states: &[&str]) {
    objects.publish("instanceView", &json!({ "statuses": states.iter().map(|state| json!({ "code": state })).collect::<Vec<_>>() }));
    stock_azure(objects, WEB, &json!({ "vmId": "7000" }));
}

fn azure(states: &'static [&'static str]) -> Shelf { Shelf::azure(move |objects| powered(objects, states)) }

fn google(name: &'static str, stated: Value) -> Shelf {
    Shelf::google(move |objects| {
        objects.publish("instances", &json!({ "id": "7000", "status": "RUNNING", "labels": { "owning-request": OWNER } }));
        objects.stock(&format!("{ZONE}/instances/{name}"), &stated);
    })
}

fn ec2(stated: Value) -> Shelf {
    Shelf::aws(move |objects| {
        let (state, reason) = (json!({ "code": 80, "name": "stopped" }), json!({ "code": "Client.UserInitiatedShutdown" }));
        let own = json!([{ "key": "owning-request", "value": OWNER }]);
        objects.publish("Instances", &json!({ "instanceState": state, "stateReason": reason, "tagSet": { "item": own } }));
        objects.stock("Instances/7000", &stated);
    })
}

fn incus(stated: Value) -> Shelf {
    Shelf::incus(move |objects| {
        objects.publish("instances", &stated);
        objects.stock("instances/web", &json!({ "config": { "volatile.uuid": "7000", "user.owning-request": OWNER } }));
    })
}

fn locked() -> Shelf {
    Shelf::digitalocean(|objects| {
        objects.stock("droplets/7000", &json!({ "locked": true, "region": { "slug": "fra1" }, "tags": [digitalocean::owner_tag(OWNER)] }));
        objects.stock("droplets/7000/actions/1", &json!({ "status": "in-progress", "type": "snapshot" }));
    })
}

fn lists_actions(request: &Request<Bytes>) -> bool { request.method() == Method::GET && request.uri().path().ends_with("/droplets/7000/actions") }

fn unlock(request: &Request<Bytes>) -> Option<Request<Bytes>> {
    let released = Request::builder().method(Method::PATCH).uri("/v2/droplets/7000").header(AUTHORIZATION, "Bearer token").body(Bytes::from_static(br#"{ "locked": false }"#));
    released.ok().filter(|_| lists_actions(request))
}

fn backed_up() -> impl Cloud + 'static {
    const VPS: &str = "api/vps/v1/virtual-machines/7000";
    let shelf = Shelf::hostinger(|objects| {
        objects.stock(VPS, &json!({ "hostname": format!("{}.internal", Owner::name("vm", OWNER)), "actions_lock": "locked" }));
        objects.stock(&format!("{VPS}/ongoing-action"), &json!({ "name": "Create backup action", "action": "ct_backup_create", "time": 600 }));
    });
    shelf.interposed(usize::MAX, |shelf, request| {
        let answered = async move {
            let answer = shelf.answer(request.clone()).await;
            shelf.change(|objects| {
                objects.edit(VPS, &json!({ "actions_lock": "unlocked" }));
            });
            answer
        };
        request.uri().path().ends_with("/ongoing-action").then(|| answered.boxed())
    })
}

fn refuse_cut(request: &Request<Bytes>) -> Option<Reply> { request.uri().path().ends_with("/deallocate").then(|| reply(StatusCode::CONFLICT, r#"{ "error": { "code": "OperationNotAllowed" } }"#)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::shut_down_by_its_guest(Provider::Azure, azure(&["PowerState/stopped"]), server(WEB), Ok(Evidence::Off), 1)]
#[case::hibernated(Provider::Azure, azure(&["PowerState/deallocated", "HibernationState/Hibernated"]), server(WEB), Ok(Evidence::Suspended), 0)]
#[case::gone_from_the_account_it_was_recorded_in(Provider::Azure, Shelf::azure(|_| ()), ObjectReference { account: Some("prod".to_owned()), ..server(WEB) }, Ok(Evidence::Gone), 0)]
#[case::absent_from_an_account_nobody_recorded(Provider::Azure, Shelf::azure(|_| ()), server(WEB), Err(Some(Refusal::Invalid(""))), 0)]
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
#[case::renamed_and_off(Provider::Google, google("former", json!({ "status": "TERMINATED" })), server("web"), Ok(Evidence::Off), 0)]
#[case::renamed_and_started_again(Provider::Google, google("former", json!({})), server("web"), Err(Some(Refusal::Replaced)), 0)]
#[case::whose_group_starts_it_again(
    Provider::Google,
    google("web", json!({ "metadata": { "items": [{ "key": "created-by", "value": "projects/7/zones/us-central1-a/instanceGroupManagers/web" }] } })),
    server("web"),
    UNPROVEN,
    1
)]
#[case::that_only_its_deletion_ends(
    Provider::Google,
    google("web", json!({ "machineType": "zones/us-central1-a/machineTypes/ct5lp-hightpu-4t" })),
    ObjectReference { account: Some("shop".to_owned()), ..server("web") },
    Ok(Evidence::Gone),
    1,
    Ending::Deletion
)]
#[case::interrupted_by_its_owner(Provider::Aws, ec2(json!({ "instanceLifecycle": "spot" })), server("7000"), Ok(Evidence::Off), 0)]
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
#[case::on_a_cluster_member_that_does_not_answer(Provider::Incus, silent(), server("web"), UNPROVEN)]
#[case::under_another_operation_of_azure(Provider::Azure, azure(&["PowerState/running"]).answering(2, refuse_cut), server(WEB), Ok(Evidence::Off), 3)]
#[case::under_an_operation_of_azure_without_an_end(Provider::Azure, azure(&["PowerState/running"]).answering(usize::MAX, refuse_cut), server(WEB), UNPROVEN)]
#[case::locked_by_a_snapshot_whose_action_was_not_read_at_first(
    Provider::Digitalocean,
    locked().preceded(1, unlock).answering(1, |request: &Request<Bytes>| lists_actions(request).then(|| reply(StatusCode::OK, "{"))),
    server("7000"),
    Ok(Evidence::Off)
)]
#[case::locked_by_a_backup(Provider::Hostinger, backed_up(), server("7000"), Ok(Evidence::Off))]
fn a_fence_ends_a_server_that_is_ours_and_calls_it_off_by_proof_alone(
    #[case] provider: Provider,
    #[case] cloud: impl Cloud + 'static,
    #[case] server: ObjectReference,
    #[case] want: Result<Evidence, Option<Refusal>>,
    #[case(opt)] written: Option<usize>,
    #[case(default(Ending::Cut))] ending: Ending,
) -> Outcome {
    online(cloud, async |internet| {
        let account = account(provider, internet).await?;
        let evidence = match fence(&*account, &server, ending, Uuid::new_v4(), WITHIN).await {
            Ok(halted) => Ok(halted.evidence),
            Err(reason) if !reason.is_final() && matches!(reason.refusal(), Some(Refusal::State(_))) => UNPROVEN,
            Err(reason) if let Some(refusal) = reason.refusal().filter(|_| reason.is_final()) => Err(Some(without_reason(refusal))),
            Err(unexplained) => return Err(unexplained.into()),
        };
        let sent = internet.written();
        assert_eq!((evidence, sent), (want, written.unwrap_or(sent)));
        Ok(())
    })
}

#[test]
fn a_fence_outlasts_each_lost_request_and_reply_and_claims_no_more_than_azure_did() -> Outcome {
    online(azure(&["PowerState/running"]), async |internet| {
        let (account, web) = (account(Provider::Azure, internet).await?, server(WEB));
        let fencing = internet.sweep(async |line| {
            internet.reset().await?;
            let fenced = line.during(fence(&*account, &web, Ending::Cut, Uuid::new_v4(), WITHIN)).await;
            let is_halted = Halted::read(&*account, &web).await?.is_ok();
            let is_denied = line.loss == Loss::Denied && fenced.as_ref().is_err_and(ProviderError::is_final);
            assert!(is_denied || (fenced.is_ok() && is_halted), "{line} ends in {fenced:?}, halted: {is_halted}");
            Ok(())
        });
        fencing.await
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
        let web = json!({ "location": "delta", "last_used_at": "2026-12-01T00:00:00Z", "config": { "volatile.evacuate.origin": origin } });
        objects.stock("instances/web", &web);
        objects.publish("members", &json!({ "status": "Online", "message": "Fully operational" }));
        for (member, status) in [("alpha", "Online"), ("beta", "Online"), ("gamma", gamma), ("delta", "Online")] {
            objects.stock(&format!("cluster/members/{member}"), &json!({ "status": status }));
        }
        for (member, uptime) in [("alpha", 60), ("beta", CENTURY), ("delta", CENTURY)] {
            objects.stock(&format!("cluster/members/{member}/state"), &json!({ "sysinfo": { "uptime": uptime } }));
        }
        for id in operations {
            let operation = json!({ "id": id, "class": "task", "status_code": 103, "created_at": "2026-12-29T10:00:00Z", "resources": { "instances": ["/1.0/instances/web"] } });
            objects.stock(&format!("operations/{id}"), &operation);
        }
    });
    online(shelf, async |internet| {
        let machine = found::<Machine>(&*account(Provider::Incus, internet).await?, "web").await?;
        assert_eq!((machine.observed.power, Halted::of(&machine, Timestamp::UNIX_EPOCH).map(|halted| halted.evidence)), (PowerState::Stopped, want), "{machine:?}");
        Ok(())
    })
}

#[test]
fn a_suspended_server_of_google_proves_no_more_than_that_and_is_resumed_before_it_is_stopped() -> Outcome {
    online(google("web", json!({ "status": "SUSPENDED" })), async |internet| {
        let (account, web) = (account(Provider::Google, internet).await?, server("web"));
        let machines: &dyn Supplier<Machine> = &*account;
        let halted = fence(machines, &web, Ending::Cut, Uuid::new_v4(), WITHIN).await?;
        let settled = machines.settle(&web, &Change::Power(Power::Off), Uuid::new_v4(), WITHIN).await?;
        assert_eq!((halted.evidence, settled.observed.power, internet.written()), (Evidence::Suspended, PowerState::Stopped, 2), "Google stops no server that is suspended");
        Ok(())
    })
}
