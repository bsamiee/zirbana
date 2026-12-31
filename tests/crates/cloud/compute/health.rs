use jiff::Timestamp;
use reqwest::StatusCode;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::{Condition, Observation, Owner, Provider};
use zirbana_accounts_tests::{Cloud, Objects, Outcome, Shelf, online, reply};
use zirbana_compute::health::{Event, EventKind, Health, Report};
use zirbana_compute::machines::PowerState;

use crate::accounts::{OWNER, WEB, ZONE, account, stock_azure};
use crate::incus::silent;
use crate::machines::powered;

// --- [FIXTURES] ------------------------------------------------------------------------

const SINCE: Timestamp = Timestamp::constant(1_798_538_400, 0);
const STARTS: Timestamp = Timestamp::constant(1_799_042_400, 0);
const STARTS_BY: Timestamp = Timestamp::constant(1_799_128_800, 0);
const ENDS: Timestamp = Timestamp::constant(1_799_388_000, 0);
const SUMMARY: &str = "The virtual machine is unavailable";

fn impaired(since: Option<Timestamp>, reason: Option<&str>) -> Health { Health::Impaired { since, reason: reason.map(str::to_owned) } }

fn azure(agent: &'static str, availability: Option<[&'static str; 2]>) -> Shelf {
    Shelf::azure(move |objects| {
        objects.publish("instanceView", &json!({ "vmAgent": { "statuses": [{ "code": format!("ProvisioningState/{agent}") }] } }));
        stock_azure(objects, WEB, &json!({ "vmId": "7000" }));
        availability.into_iter().for_each(|[state, context]| {
            let properties = json!({ "availabilityState": state, "context": context, "summary": SUMMARY, "occuredTime": "2026-12-29T10:00:00Z" });
            stock_azure(objects, &format!("{WEB}/providers/microsoft.resourcehealth/availabilitystatuses/current"), &properties);
        });
    })
}

fn google(objects: &mut Objects, stated: &Value) {
    objects.publish("instances", &json!({ "name": "web", "id": "7000", "status": "RUNNING", "labels": { "owning-request": OWNER } }));
    objects.stock("instances", &format!("{ZONE}/instances/web"), stated);
}

fn maintained(scheduling: Value) -> Shelf {
    Shelf::google(move |objects| {
        let window =
            json!({ "windowStartTime": "2027-01-04T06:00:00Z", "latestWindowStartTime": "2027-01-05T06:00:00Z", "windowEndTime": "2027-01-08T06:00:00Z", "maintenanceReasons": ["FAILURE_GPU"] });
        google(objects, &json!({ "scheduling": scheduling, "resourceStatus": { "upcomingMaintenance": window } }));
    })
}

fn announced(kind: EventKind) -> Report {
    Report { events: Some(vec![Event { kind, description: Some("FAILURE_GPU".to_owned()), starts: Some(STARTS), starts_by: Some(STARTS_BY), ends: Some(ENDS), .. }]), .. }
}

fn checked() -> Shelf {
    Shelf::aws(|objects| {
        let reachability = json!({ "name": "reachability", "status": "failed", "impairedSince": "2026-12-29T10:00:00.000Z" });
        let performance = json!({ "status": "impaired", "impairedSince": "2026-12-29T10:00:00.000Z", "remediation": "stop-start" });
        let events = json!([
            { "instanceEventId": "event-1", "code": "system-reboot", "description": "[Completed] The host is rebooted", "notBefore": "2026-12-29T10:00:00.000Z" },
            { "instanceEventId": "event-2", "code": "instance-retirement", "description": "The host fails", "notBefore": "2027-01-04T06:00:00.000Z" }
        ]);
        let status = json!({
            "instanceId": "7000", "systemStatus": { "status": "impaired", "details": { "item": [reachability] } }, "instanceStatus": { "status": "initializing" },
            "attachedEbsStatus": { "status": "ok" }, "performanceStatus": performance, "eventsSet": { "item": events }
        });
        objects.stock("InstanceStatus", "InstanceStatus/7000", &status);
    })
}

fn retiring() -> Report {
    let retirement = Event { kind: EventKind::Retirement, id: Some("event-2".to_owned()), description: Some("The host fails".to_owned()), starts: Some(STARTS), .. };
    let degradation = Event { kind: EventKind::Degradation, description: Some("AWS recommends: stop-start".to_owned()), starts: Some(SINCE), .. };
    Report { host: impaired(Some(SINCE), None), guest: Health::Undetermined, disks: Health::Healthy, events: Some(vec![retirement, degradation]) }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::ec2_host_that_failed_before_its_retirement(Provider::Aws, checked(), "7000", retiring())]
#[case::azure_host_that_failed(
    Provider::Azure,
    azure("Unavailable", Some(["Unavailable", "Platform Initiated"])),
    WEB,
    Report { host: impaired(Some(SINCE), Some(SUMMARY)), guest: Health::Undetermined, events: Some(Vec::new()), .. }
)]
#[case::azure_guest_that_crashed(
    Provider::Azure,
    azure("Unavailable", Some(["Unavailable", "VM Initiated"])),
    WEB,
    Report { host: Health::Undetermined, guest: impaired(Some(SINCE), Some(SUMMARY)), events: Some(Vec::new()), .. }
)]
#[case::azure_hardware_that_starts_to_fail(
    Provider::Azure,
    azure("succeeded", Some(["Degraded", "Platform Initiated"])),
    WEB,
    Report { host: Health::Healthy, guest: Health::Healthy, events: Some(vec![Event { kind: EventKind::Degradation, description: Some(SUMMARY.to_owned()), starts: Some(SINCE), .. }]), .. }
)]
#[case::azure_maintenance_of_a_subscription_without_resource_health(
    Provider::Azure,
    Shelf::azure(|objects| {
        let window = json!({ "maintenanceWindowStartTime": "2027-01-04T06:00:00Z", "maintenanceWindowEndTime": "2027-01-08T06:00:00Z" });
        objects.publish("instanceView", &json!({ "maintenanceRedeployStatus": window }));
        stock_azure(objects, WEB, &json!({ "vmId": "7000" }));
    }),
    WEB,
    Report { events: Some(vec![Event { kind: EventKind::Reboot, starts: Some(STARTS), ends: Some(ENDS), .. }]), .. }
)]
#[case::google_server_that_moves_to_another_host(Provider::Google, maintained(json!({ "onHostMaintenance": "MIGRATE" })), "web", announced(EventKind::Migration))]
#[case::google_server_that_is_started_again(Provider::Google, maintained(json!({ "onHostMaintenance": "TERMINATE", "automaticRestart": true })), "web", announced(EventKind::Reboot))]
#[case::google_server_that_stays_off(Provider::Google, maintained(json!({ "onHostMaintenance": "TERMINATE", "automaticRestart": false })), "web", announced(EventKind::Stop))]
#[case::google_host_under_repair(
    Provider::Google,
    Shelf::google(|objects| google(objects, &json!({ "status": "REPAIRING", "statusMessage": SUMMARY }))),
    "web",
    Report { host: impaired(None, Some(SUMMARY)), events: Some(Vec::new()), .. }
)]
#[case::incus_member_that_does_not_answer(Provider::Incus, silent(), "web", Report { host: impaired(None, Some("No heartbeat for 3m0s")), guest: Health::Undetermined, .. })]
fn a_report_tells_a_failed_host_from_its_guest_and_names_what_is_ahead(#[case] provider: Provider, #[case] cloud: impl Cloud + 'static, #[case] id: &str, #[case] want: Report) -> Outcome {
    online(cloud, async |internet| {
        let web = Observation::new(id, "7000", Some(Owner::Request(OWNER)), Condition::Ready, powered(PowerState::Running));
        assert_eq!(account(provider, internet).await?.health(&web).await?, want);
        Ok(())
    })
}

#[rstest]
#[case::spot_droplet_that_is_taken_back("627465820", Some(vec![(EventKind::Retirement, "2026-12-08T04:43:57Z".parse().ok())]))]
#[case::droplet_about_which_digitalocean_says_nothing("8000", None)]
fn a_droplet_announces_its_end_alone(#[case] id: &str, #[case] want: Option<Vec<(EventKind, Option<Timestamp>)>>) -> Outcome {
    let shelf = Shelf::digitalocean(|_| ()).answering(usize::MAX, |request| {
        let reclaims = json!({ "pending_reclaim": [{ "droplet_id": 627_465_820, "estimated_reclaim_at": "2026-12-08T04:43:57Z" }], "links": {}, "meta": { "total": 1 } });
        request.uri().path().ends_with("/reports/droplet_pending_reclaim").then(|| reply(StatusCode::OK, reclaims.to_string()))
    });
    online(shelf, async |internet| {
        let droplet = Observation::new(id, id, None, Condition::Ready, powered(PowerState::Running));
        let events = account(Provider::Digitalocean, internet).await?.health(&droplet).await?.events;
        assert_eq!(events.map(|events| events.into_iter().map(|event| (event.kind, event.starts)).collect::<Vec<_>>()), want);
        Ok(())
    })
}
