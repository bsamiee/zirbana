use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::{Location, Lookup, Observation, Supplier, aws, aws_sdk::AccessKey};
use zirbana_accounts_tests::{Answers, Objects, Outcome, Shelf, google_key, online};
use zirbana_compute::hardware::Hardware;
use zirbana_compute::health::{Event, EventKind, Health, Monitor, Report};
use zirbana_compute::machines::{Machine, PowerState};

use crate::azure::{WEB, server, subscription};
use crate::google::project;

// --- [VALUES] --------------------------------------------------------------------------

const SINCE: Timestamp = Timestamp::constant(1_798_538_400, 0);
const STARTS: Timestamp = Timestamp::constant(1_799_042_400, 0);
const STARTS_BY: Timestamp = Timestamp::constant(1_799_128_800, 0);
const ENDS: Timestamp = Timestamp::constant(1_799_388_000, 0);
const SUMMARY: &str = "The virtual machine is unavailable";

// --- [FIXTURES] ------------------------------------------------------------------------

fn agent(objects: &mut Objects, state: &str) { server(objects, &json!({ "vmAgent": { "statuses": [{ "code": format!("ProvisioningState/{state}") }] } })); }

fn availability(objects: &mut Objects, state: &str, context: &str) {
    let current = json!({ "properties": { "availabilityState": state, "context": context, "summary": SUMMARY, "occuredTime": "2026-12-29T10:00:00Z" } });
    objects.stock("availabilityStatuses", &format!("{WEB}/providers/microsoft.resourcehealth/availabilitystatuses/current"), &current);
}

fn impaired() -> Health { Health::Impaired { since: Some(SINCE), reason: Some(SUMMARY.to_owned()) } }

fn google(objects: &mut Objects, instance: &Value) {
    objects.publish("instances", instance);
    objects.stock("instances", "compute/v1/projects/shop/zones/us-central1-a/instances/web", &json!({ "name": "web", "id": "7000" }));
}

fn maintenance(objects: &mut Objects, scheduling: &Value) {
    let window = json!({ "windowStartTime": "2027-01-04T06:00:00Z", "latestWindowStartTime": "2027-01-05T06:00:00Z", "windowEndTime": "2027-01-08T06:00:00Z", "maintenanceReasons": ["FAILURE_GPU"] });
    google(objects, &json!({ "status": "RUNNING", "scheduling": scheduling, "resourceStatus": { "upcomingMaintenance": window } }));
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn ec2_reports_host_guest_and_disks_apart_and_only_the_events_ahead() -> Outcome {
    const STATUS: &str = "<DescribeInstanceStatusResponse><instanceStatusSet><item><instanceId>i-1</instanceId>\
        <systemStatus><status>impaired</status><details><item><name>reachability</name><status>failed</status><impairedSince>2026-12-29T10:00:00.000Z</impairedSince></item></details></systemStatus>\
        <instanceStatus><status>initializing</status></instanceStatus>\
        <attachedEbsStatus><status>ok</status></attachedEbsStatus>\
        <performanceStatus><status>impaired</status><impairedSince>2026-12-29T10:00:00.000Z</impairedSince><remediation>stop-start</remediation></performanceStatus>\
        <eventsSet>\
        <item><instanceEventId>event-1</instanceEventId><code>system-reboot</code><description>[Completed] The host is rebooted</description><notBefore>2026-12-29T10:00:00.000Z</notBefore></item>\
        <item><instanceEventId>event-2</instanceEventId><code>instance-retirement</code><description>The host fails</description><notBefore>2027-01-04T06:00:00.000Z</notBefore></item>\
        </eventsSet></item></instanceStatusSet></DescribeInstanceStatusResponse>";
    online(Answers(|_| Some(Value::String(STATUS.to_owned()))), async |internet| {
        let config = aws::connect(aws::Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("eu-central-1")).await;
        let account = aws::Account::new(&config.into_builder().endpoint_url(&internet.address).build(), Location::default());
        let web = Observation::new("i-1", "i-1", None, true, Machine { state: "running".to_owned(), power: PowerState::Running, size: None, hardware: Hardware::default(), .. });
        let retirement = Event { kind: EventKind::Retirement, id: Some("event-2".to_owned()), description: Some("The host fails".to_owned()), starts: Some(STARTS), .. };
        let degradation = Event { kind: EventKind::Degradation, description: Some("AWS recommends: stop-start".to_owned()), starts: Some(SINCE), .. };
        let want = Report { host: Health::Impaired { since: Some(SINCE), reason: None }, guest: Health::Undetermined, disks: Health::Healthy, events: Some(vec![retirement, degradation]) };
        assert_eq!(account.health(&web).await?, want);
        Ok(())
    })
}

#[rstest]
#[case::failure_of_the_host(
    Shelf::azure(|objects| {
        agent(objects, "Unavailable");
        availability(objects, "Unavailable", "Platform Initiated");
    }),
    Report { host: impaired(), guest: Health::Undetermined, events: Some(Vec::new()), .. }
)]
#[case::crash_of_the_guest(
    Shelf::azure(|objects| {
        agent(objects, "Unavailable");
        availability(objects, "Unavailable", "VM Initiated");
    }),
    Report { host: Health::Undetermined, guest: impaired(), events: Some(Vec::new()), .. }
)]
#[case::hardware_that_starts_to_fail(
    Shelf::azure(|objects| {
        agent(objects, "succeeded");
        availability(objects, "Degraded", "Platform Initiated");
    }),
    Report { host: Health::Healthy, guest: Health::Healthy, events: Some(vec![Event { kind: EventKind::Degradation, description: Some(SUMMARY.to_owned()), starts: Some(SINCE), .. }]), .. }
)]
#[case::maintenance_at_a_subscription_without_resource_health(
    Shelf::azure(|objects| {
        let window = json!({ "maintenanceWindowStartTime": "2027-01-04T06:00:00Z", "maintenanceWindowEndTime": "2027-01-08T06:00:00Z" });
        server(objects, &json!({ "maintenanceRedeployStatus": window }));
    }),
    Report { events: Some(vec![Event { kind: EventKind::Reboot, starts: Some(STARTS), ends: Some(ENDS), .. }]), .. }
)]
fn azure_tells_a_failure_of_the_host_from_one_of_the_guest(#[case] shelf: Shelf, #[case] want: Report) -> Outcome {
    subscription(shelf, async |_, subscription| {
        let web = Supplier::<Machine>::find(subscription, Lookup::Id("web")).await?.ok_or("the server is gone")?;
        assert_eq!(subscription.health(&web).await?, want);
        Ok(())
    })
}

#[rstest]
#[case::moves_to_another_host(Shelf::google(|objects| maintenance(objects, &json!({ "onHostMaintenance": "MIGRATE" }))), EventKind::Migration)]
#[case::is_started_again(Shelf::google(|objects| maintenance(objects, &json!({ "onHostMaintenance": "TERMINATE", "automaticRestart": true }))), EventKind::Reboot)]
#[case::stays_off(Shelf::google(|objects| maintenance(objects, &json!({ "onHostMaintenance": "TERMINATE", "automaticRestart": false }))), EventKind::Stop)]
fn google_says_when_maintenance_comes_and_what_becomes_of_the_server(#[case] shelf: Shelf, #[case] kind: EventKind) -> Outcome {
    project(shelf, &google_key("shop")?, async |project| {
        let web = Supplier::<Machine>::find(project, Lookup::Id("web")).await?.ok_or("the server is gone")?;
        let event = Event { kind, description: Some("FAILURE_GPU".to_owned()), starts: Some(STARTS), starts_by: Some(STARTS_BY), ends: Some(ENDS), .. };
        assert_eq!(project.health(&web).await?, Report { events: Some(vec![event]), .. });
        Ok(())
    })
}

#[test]
fn google_reports_a_failed_host_while_it_repairs_the_server() -> Outcome {
    project(Shelf::google(|objects| google(objects, &json!({ "status": "REPAIRING", "statusMessage": SUMMARY }))), &google_key("shop")?, async |project| {
        let web = Supplier::<Machine>::find(project, Lookup::Id("web")).await?.ok_or("the server is gone")?;
        let host = Health::Impaired { since: None, reason: Some(SUMMARY.to_owned()) };
        assert_eq!(project.health(&web).await?, Report { host, events: Some(Vec::new()), .. });
        Ok(())
    })
}
