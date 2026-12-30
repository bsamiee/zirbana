use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, time::Duration};

use async_trait::async_trait;
use reqwest::StatusCode;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::google::{Client, Credential, Project};
use zirbana_accounts::{Identity, Location, Lookup, ObjectReference, Refusal, Supplier, aws, aws_sdk::AccessKey};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Internet, Loss, Objects, Outcome, Reply, Request, Shelf, google_key, online, reply, swept};
use zirbana_compute::fencing::{Ending, Evidence, FenceError, Halted, fence};
use zirbana_compute::machines::{Change, Machine, Power, PowerState};

use crate::azure::{OWNER, powered, subscription, web};

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_mins(10);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Busy {
    shelf: Shelf,
    refusals: usize,
    cuts: AtomicUsize = AtomicUsize::new(0),
}

#[async_trait]
impl Cloud for Busy {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_refused = request.uri().path().ends_with("/deallocate") && self.cuts.fetch_add(1, Ordering::Relaxed) < self.refusals;
        if is_refused { reply(StatusCode::CONFLICT, r#"{ "error": { "code": "OperationNotAllowed" } }"#) } else { self.shelf.answer(request).await }
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn recorded(immutable: &str, owner: Option<Uuid>) -> ObjectReference { ObjectReference::new::<Machine>(Identity { id: "web".to_owned(), immutable: immutable.to_owned() }, owner) }

fn instance(objects: &mut Objects, name: &str, status: &str, size: &str) {
    let kind = format!("zones/us-central1-a/machineTypes/{size}");
    let instance = json!({ "name": name, "id": "7000", "status": status, "machineType": kind, "labels": { "owning-request": OWNER } });
    objects.stock("instances", &format!("compute/v1/projects/shop/zones/us-central1-a/instances/{name}"), &instance);
}

fn on_google(shelf: Shelf, run: impl AsyncFnOnce(&Internet, &dyn Supplier<Machine>) -> Outcome) -> Outcome {
    let key = google_key("shop")?;
    online(shelf, async |internet| {
        let location = Location { region: None, zone: Some("us-central1-a".to_owned()) };
        let project = Project { client: Client::connect(Credential::ServiceAccount(&key))?, id: "shop".to_owned(), location };
        run(internet, &project).await
    })
}

async fn assert_fence(internet: &Internet, machines: &dyn Supplier<Machine>, server: ObjectReference, (evidence, written): (Option<Evidence>, usize)) {
    let reference = ObjectReference { account: machines.account().await.ok().flatten(), ..server };
    let fenced = fence(machines, &reference, Ending::Cut, Uuid::new_v4(), WITHIN).await;
    let is_final = matches!(fenced, Err(FenceError::Failed(_)));
    assert_eq!((fenced.as_ref().ok().map(Halted::evidence), is_final, internet.written()), (evidence, evidence.is_none(), written), "{fenced:?}");
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::running(Shelf::azure(|objects| powered(objects, &["PowerState/running"])), Some(Evidence::Off), 1)]
#[case::shut_down_by_its_guest(Shelf::azure(|objects| powered(objects, &["PowerState/stopped"])), Some(Evidence::Off), 1)]
#[case::off_already(Shelf::azure(|objects| powered(objects, &["PowerState/deallocated"])), Some(Evidence::Off), 0)]
#[case::hibernated(Shelf::azure(|objects| powered(objects, &["PowerState/deallocated", "HibernationState/Hibernated"])), Some(Evidence::Suspended), 0)]
#[case::gone(Shelf::azure(|_| ()), Some(Evidence::Absent), 0)]
#[case::whose_boot_disk_goes_with_the_power(
    Shelf::azure(|objects| {
        objects.publish("virtualMachines", &json!({ "properties": { "storageProfile": { "osDisk": { "diffDiskSettings": { "option": "Local" } } } } }));
        powered(objects, &["PowerState/running"]);
    }),
    None,
    0
)]
fn an_azure_server_is_cut_with_one_request_unless_it_executes_nothing_already(#[case] shelf: Shelf, #[case] evidence: Option<Evidence>, #[case] written: usize) -> Outcome {
    subscription(shelf, async |internet, subscription| {
        let _: () = assert_fence(internet, subscription, web("7000", Some(OWNER)), (evidence, written)).await;
        Ok(())
    })
}

#[rstest]
#[case::running(Shelf::google(|objects| instance(objects, "web", "RUNNING", "e2-small")), Some(Evidence::Off), 1)]
#[case::suspended(Shelf::google(|objects| instance(objects, "web", "SUSPENDED", "e2-small")), Some(Evidence::Suspended), 0)]
#[case::renamed_and_off(Shelf::google(|objects| instance(objects, "former", "TERMINATED", "e2-small")), Some(Evidence::Off), 0)]
#[case::renamed_and_started_again(Shelf::google(|objects| instance(objects, "former", "RUNNING", "e2-small")), None, 0)]
#[case::that_only_its_deletion_ends(Shelf::google(|objects| instance(objects, "web", "RUNNING", "ct5lp-hightpu-4t")), None, 0)]
fn a_google_server_is_neither_resumed_nor_taken_for_gone_by_its_fence(#[case] shelf: Shelf, #[case] evidence: Option<Evidence>, #[case] written: usize) -> Outcome {
    on_google(shelf, async |internet, machines| {
        machines.read(Lookup::Id("web")).await?;
        internet.written();
        let _: () = assert_fence(internet, machines, recorded("7000", Some(OWNER)), (evidence, written)).await;
        Ok(())
    })
}

#[test]
fn a_server_that_only_its_deletion_ends_is_gone_after_it() -> Outcome {
    on_google(Shelf::google(|objects| instance(objects, "web", "RUNNING", "ct5lp-hightpu-4t")), async |_, machines| {
        let reference = ObjectReference { account: machines.account().await?, ..recorded("7000", Some(OWNER)) };
        let fenced = fence(machines, &reference, Ending::Deletion, Uuid::new_v4(), WITHIN).await;
        assert!(matches!(fenced.as_ref().map(Halted::evidence), Ok(Evidence::Deleted | Evidence::Absent)), "{fenced:?}");
        Ok(())
    })
}

#[rstest]
#[case::of_another_owner(web("7000", Some(Uuid::from_u128(8))), |refusal| matches!(refusal, Refusal::Foreign))]
#[case::another_under_its_name(web("6000", Some(OWNER)), |refusal| matches!(refusal, Refusal::Replaced))]
#[case::without_a_recorded_owner(web("7000", None), |refusal| matches!(refusal, Refusal::Invalid(_)))]
fn a_server_that_is_not_the_recorded_one_is_never_cut(#[case] reference: ObjectReference, #[case] is_expected: fn(Refusal) -> bool) -> Outcome {
    subscription(Shelf::azure(|objects| powered(objects, &["PowerState/running"])), async |internet, subscription| {
        let fenced = fence(subscription, &reference, Ending::Cut, Uuid::new_v4(), WITHIN).await;
        let refusal = if let Err(FenceError::Failed(error)) = &fenced { error.refusal() } else { None };
        assert!(refusal.is_some_and(is_expected), "{fenced:?}");
        assert_eq!(internet.written(), 0, "{fenced:?}");
        Ok(())
    })
}

#[rstest]
#[case::until_that_operation_ends(2, true)]
#[case::for_longer_than_the_fence_waits(usize::MAX, false)]
fn a_cut_is_sent_again_while_azure_works_on_the_server_itself(#[case] refusals: usize, #[case] is_halted: bool) -> Outcome {
    let shelf = Shelf::azure(|objects| powered(objects, &["PowerState/running"]));
    subscription(Busy { shelf, refusals, .. }, async |_, subscription| {
        let fenced = fence(subscription, &web("7000", Some(OWNER)), Ending::Cut, Uuid::new_v4(), WITHIN).await;
        let is_explained = matches!(&fenced, Err(FenceError::Unproven(reason)) if matches!(reason.refusal(), Some(Refusal::State(_))));
        assert_eq!((fenced.is_ok(), is_explained), (is_halted, !is_halted), "{fenced:?}");
        Ok(())
    })
}

#[test]
fn a_fence_outlasts_each_lost_request_and_reply_and_claims_no_more_than_azure_did() -> Outcome {
    subscription(Shelf::azure(|objects| powered(objects, &["PowerState/running"])), async |internet, subscription| {
        let reference = web("7000", Some(OWNER));
        for &(fault, loss) in internet.losses() {
            swept(fault, async |point| {
                internet.reset().await?;
                let fenced = internet.losing(point, loss, fence(subscription, &reference, Ending::Cut, Uuid::new_v4(), WITHIN)).await;
                let is_halted = Halted::read(subscription, &reference).await?.is_some();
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
#[case::stopped_by_its_owner("i-1", Some(Evidence::Off))]
#[case::interrupted_until_there_is_capacity("i-2", None)]
#[case::of_an_auto_scaling_group("i-3", None)]
fn an_ec2_server_that_something_else_starts_again_is_not_proven_off(#[case] id: &str, #[case] evidence: Option<Evidence>) -> Outcome {
    const STOPPED: Answers = Answers(|request| {
        let (id, code, more) = match str::from_utf8(request.body()).ok()? {
            body if body.contains("i-2") => ("i-2", "Server.SpotInstanceShutdown", "<instanceLifecycle>spot</instanceLifecycle>"),
            body if body.contains("i-3") => ("i-3", "Client.UserInitiatedShutdown", "<tagSet><item><key>aws:autoscaling:groupName</key><value>web</value></item></tagSet>"),
            _ => ("i-1", "Client.UserInitiatedShutdown", ""),
        };
        let state = format!("<instanceState><code>80</code><name>stopped</name></instanceState><stateReason><code>{code}</code></stateReason>");
        let instance = format!("<item><instanceId>{id}</instanceId><instanceType>t3.micro</instanceType>{state}{more}</item>");
        Some(Value::String(format!("<DescribeInstancesResponse><reservationSet><item><instancesSet>{instance}</instancesSet></item></reservationSet></DescribeInstancesResponse>")))
    });
    online(STOPPED, async |internet| {
        let config = aws::connect(aws::Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("eu-central-1")).await;
        let location = Location { region: Some("eu-central-1".to_owned()), zone: None };
        let account = aws::Account::new(&config.into_builder().endpoint_url(&internet.address).build(), location);
        let reference = ObjectReference::new::<Machine>(Identity { id: id.to_owned(), immutable: id.to_owned() }, None);
        assert_eq!(Halted::read(&account, &reference).await?.map(|halted| halted.evidence()), evidence, "{id}");
        Ok(())
    })
}

#[test]
fn a_google_server_waits_for_its_group_and_is_not_proven_off_meanwhile() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let group = "projects/7/zones/us-central1-a/instanceGroupManagers/web";
        objects.publish("instances", &json!({ "metadata": { "items": [{ "key": "created-by", "value": group }] } }));
        instance(objects, "web", "RUNNING", "e2-small");
    });
    on_google(shelf, async |_, machines| {
        let fenced = fence(machines, &recorded("7000", Some(OWNER)), Ending::Cut, Uuid::new_v4(), WITHIN).await;
        assert_matches!(&fenced, Err(FenceError::Unproven(reason)) if matches!(reason.refusal(), Some(Refusal::State(_))), "the group can start it again");
        Ok(())
    })
}

#[test]
fn a_server_is_not_proven_gone_by_an_account_that_was_never_recorded() -> Outcome {
    subscription(Shelf::azure(|_| ()), async |_, subscription| {
        let read = Halted::read(subscription, &web("7000", Some(OWNER))).await;
        assert_matches!(read.as_ref().err().and_then(zirbana_accounts::ProviderError::refusal), Some(Refusal::Invalid(_)), "another subscription can still hold it: {read:?}");
        Ok(())
    })
}

#[test]
fn a_suspended_google_server_runs_again_before_its_guest_shuts_down() -> Outcome {
    on_google(Shelf::google(|objects| instance(objects, "web", "SUSPENDED", "e2-small")), async |internet, machines| {
        let reference = recorded("7000", Some(OWNER));
        let stopped = machines.settle(&reference, &Change::Power(Power::Off), Uuid::new_v4(), WITHIN).await?;
        assert_eq!((stopped.observed.power, internet.written()), (PowerState::Stopped, 2), "one request resumes it, and one stops it");
        Ok(())
    })
}
