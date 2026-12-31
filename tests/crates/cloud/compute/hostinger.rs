use core::mem::discriminant;
use core::num::NonZero;
use std::sync::Arc;

use jiff::Timestamp;
use reqwest::{Method, StatusCode};
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Condition, Lookup, Observation, Owner, Progress, ProviderError, Refusal, Resource, Supplier, SyncStatus, hostinger, http::parse};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Request, Shelf, bought, census, keeps_the_contract, online, reply};
use zirbana_compute::Compute;
use zirbana_compute::fencing::Halted;
use zirbana_compute::machines::hostinger::{Account, Launch, RestorePoint};
use zirbana_compute::machines::{Machine, PowerState};

use crate::accounts::{OWNER, OwnedRequest, found, owned};
use crate::machines::powered;

// --- [FIXTURES] ------------------------------------------------------------------------

const TEMPLATE: NonZero<u64> = NonZero::new(6523).unwrap();

const SCRIPT: Option<NonZero<u64>> = NonZero::new(1);

const OTHER: Uuid = Uuid::from_u128(9);

fn account() -> Result<Account, ProviderError> { Ok(Account::new(hostinger::Client::connect("token")?, NonZero::new(521))) }

fn order(post_install_script: Option<NonZero<u64>>) -> OwnedRequest {
    OwnedRequest::new("hostingercom-vps-kvm2", Launch { price: "hostingercom-vps-kvm2-usd-1m".to_owned(), template: TEMPLATE, payment_method: None, post_install_script })
}

fn is_at_servers(request: &Request<Bytes>, method: &Method) -> bool { request.method() == method && request.uri().path().ends_with("/virtual-machines") }

fn paying(undelivered: usize) -> impl Cloud + 'static {
    let shelf = Arc::new(Shelf::hostinger(|objects| objects.publish("virtual-machines", &json!({ "state": "initial" }))));
    let servers = Arc::clone(&shelf);
    let unpaid = shelf.altered(move |request, answer| {
        let Some(bought) = parse::<Value>(answer.body()).ok().filter(|_| is_at_servers(request, &Method::POST)) else { return answer };
        let [server, subscription] = ["/virtual_machine/id", "/order/subscription_id"].map(|field| bought.pointer(field));
        let place = format!("api/vps/v1/virtual-machines/{}", server.and_then(Value::as_u64).unwrap_or_default());
        servers.change(|objects| {
            objects.edit(&place, &json!({ "hostname": "srv1.hstgr.cloud" }));
        });
        reply(StatusCode::ACCEPTED, json!({ "id": 2_957_086, "subscription_id": subscription, "status": "payment_initiated" }).to_string())
    });
    unpaid.answering(undelivered, |request| is_at_servers(request, &Method::GET).then(|| reply(StatusCode::OK, "[]")))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn hostinger_keeps_the_contract_and_sells_no_port_that_nothing_opens() -> Outcome {
    let shelf = Shelf::hostinger(|objects| {
        objects.publish("virtual-machines", &json!({ "state": "stopped" }));
        objects.stock("virtual-machines", "api/vps/v1/virtual-machines/7000", &json!({ "id": 7000 }));
    });
    online(shelf, async |internet| {
        let (machines, order, unset): (&dyn Supplier<Machine>, _, _) = (&account()?, &order(SCRIPT), order(None));
        assert!(machines.create(unset.request(), OWNER).await.is_err_and(|refused| refused.is_rejected()), "no script sets the port");
        keeps_the_contract(internet, machines, async || Ok(order), |order| order.request()).await
    })
}

#[rstest]
#[case::whose_setup_failed("error")]
#[case::that_the_abuse_team_suspended("suspended")]
fn a_paid_vps_that_only_a_person_can_bring_up_is_neither_a_new_order_nor_off(#[case] state: &'static str) -> Outcome {
    online(Shelf::hostinger(move |objects| objects.publish("virtual-machines", &json!({ "state": state }))), async |_| {
        let machines: &dyn Supplier<Machine> = &account()?;
        let operation = machines.create(order(SCRIPT).request(), OWNER).await?.operation;
        let progress = machines.status(&operation).await?;
        assert!(matches!(progress, Progress::Awaiting(_)), "{progress:?}");
        let bought = machines.read(Lookup::Owner(OWNER)).await?.ok_or("the purchase left nothing")?;
        assert_eq!((bought.failure().is_some(), Machine::removal(&bought), Halted::of(&bought, Timestamp::UNIX_EPOCH)), (true, SyncStatus::OutOfSync, None));
        Ok(())
    })
}

#[test]
fn a_vps_that_arrives_after_its_payment_is_set_up_by_its_order() -> Outcome {
    online(paying(2), async |internet| {
        let (machines, order): (&dyn Supplier<Machine>, _) = (&account()?, order(SCRIPT));
        let ordered = machines.create(order.request(), OWNER).await?;
        assert_eq!((ordered.id, machines.recover(&order.request(), OWNER).await?), (None, None), "nothing has the mark of the order while it is paid");
        let unpaid = machines.status(&ordered.operation).await?;
        assert!(matches!(unpaid, Progress::Awaiting(_)), "{unpaid:?}");
        let progress = [machines.status(&ordered.operation).await?, machines.status(&ordered.operation).await?];
        assert_eq!(progress, [Progress::Pending { after: None }, Progress::Finished]);
        let delivered = machines.recover(&order.request(), OWNER).await?.ok_or("the VPS has no mark of its order")?;
        assert_eq!((delivered.observed.power, internet.written()), (PowerState::Running, 2), "one purchase and one setup");
        Ok(())
    })
}

#[test]
fn a_vps_that_another_order_took_keeps_the_mark_of_that_order() -> Outcome {
    online(paying(0), async |internet| {
        let (account, order) = (&account()?, order(SCRIPT));
        let machines: &dyn Supplier<Machine> = account;
        let paying = machines.create(order.request(), OWNER).await?.operation;
        let delivered = census(machines).await?.pop().ok_or("the purchase left nothing")?;
        account.set_up(&delivered, &order.request(), OTHER).await?;
        internet.written();
        let refused = machines.status(&paying).await.err().and_then(|error| error.refusal());
        assert_eq!((refused, internet.written()), (Some(Refusal::Foreign), 0), "the first order must not rename it back");
        Ok(())
    })
}

#[test]
fn a_rebuilt_vps_gets_the_mark_of_its_order_back() -> Outcome {
    online(Shelf::hostinger(|_| ()), async |_| {
        let account = &account()?;
        let machines: &dyn Supplier<Machine> = account;
        let bought = bought(machines, order(SCRIPT).request(), OWNER).await?;
        let rebuild = account.rebuild(&bought, TEMPLATE, None, "ssh-ed25519 AAAA web").await?;
        assert_eq!(machines.read(Lookup::Owner(OWNER)).await?, None, "Hostinger gives a rebuilt VPS its own host name");
        assert_eq!([machines.status(&rebuild).await?, machines.status(&rebuild).await?], [Progress::Pending { after: None }, Progress::Finished]);
        assert_eq!(machines.read(Lookup::Owner(OWNER)).await?.map(|marked| marked.identity), Some(bought.identity));
        Ok(())
    })
}

#[rstest]
#[case::created("created", Progress::Pending { after: None })]
#[case::done("success", Progress::Finished)]
#[case::ended_with_an_error("error", Progress::Failed { reason: String::new() })]
#[case::unknown("paused", Progress::Awaiting(String::new()))]
fn a_restored_vps_is_as_far_as_its_action(#[case] state: &'static str, #[case] want: Progress) -> Outcome {
    let action = move |_: &Request<Bytes>| Some(reply(StatusCode::OK, json!({ "id": 8_123_712, "name": "action_name", "state": state }).to_string()));
    online(Shelf::hostinger(|_| ()).answering(usize::MAX, action), async |_| {
        let (account, machine) = (account()?, Observation::new("7000", "7000", None, Condition::Ready, powered(PowerState::Running)));
        let restored = account.restore(&machine, RestorePoint::Snapshot).await?;
        let followed = (&account as &dyn Compute).status(&restored).await?;
        assert_eq!(discriminant(&followed), discriminant(&want), "{followed:?}");
        Ok(())
    })
}

#[test]
fn a_purchase_without_an_answer_is_set_up_or_cancelled_by_the_owner_of_the_account() -> Outcome {
    let shelf = Shelf::hostinger(|objects| {
        let purchases = [
            ("lost", "KVM 2", "2026-12-29T10:00:03Z", Some((7002, "srv7002.hstgr.cloud".to_owned(), "initial"))),
            ("other", "KVM 2", "2026-12-29T10:00:04Z", Some((7003, format!("{}.internal", Owner::name("vm", OTHER)), "running"))),
            ("installed", "KVM 2", "2026-12-29T10:00:05Z", Some((7004, "shop.example.com".to_owned(), "running"))),
            ("undelivered", "KVM 2", "2026-12-28T23:59:59Z", None),
            ("website", "Business", "2026-12-29T10:00:06Z", None),
        ];
        for (id, plan, bought_at, server) in purchases {
            objects.stock("subscriptions", &format!("api/billing/v1/subscriptions/{id}"), &json!({ "id": id, "name": plan, "created_at": bought_at }));
            if let Some((number, hostname, state)) = server {
                let machine = json!({ "id": number, "subscription_id": id, "hostname": hostname, "state": state, "data_center_id": null });
                objects.stock("virtual-machines", &format!("api/vps/v1/virtual-machines/{number}"), &machine);
            }
        }
    });
    online(shelf, async |internet| {
        let (account, order) = (&account()?, order(SCRIPT));
        let (machines, request): (&dyn Supplier<Machine>, _) = (account, order.request());
        assert_eq!(machines.recover(&request, OWNER).await?, None, "no VPS has the mark of the order");
        let orphans = account.orphans(&request).await?;
        let purchases = orphans.iter().map(|orphan| (orphan.subscription.as_str(), orphan.machine.as_ref().map(|server| server.identity.id.as_str()))).collect::<Vec<_>>();
        assert_eq!(purchases, [("lost", Some("7002")), ("undelivered", None)], "purchases of its plan that nobody set up, whatever the clocks say, the last one first");
        let [lost, undelivered] = orphans.as_array::<2>().ok_or("two purchases have no order")?;
        let setup = account.set_up(lost.machine.as_ref().ok_or("the lost purchase has a VPS")?, &request, OWNER).await?;
        assert_eq!(machines.status(&setup).await?, Progress::Finished);
        let recovered = machines.recover(&request, OWNER).await?.ok_or("the VPS has no mark of its order")?;
        assert_eq!((recovered.identity.id.as_str(), recovered.observed.power), ("7002", PowerState::Running));
        internet.written();
        account.set_up(&recovered, &request, OWNER).await?;
        let refused = account.set_up(&recovered, &request, OTHER).await.err().and_then(|error| error.refusal());
        assert_eq!((refused, internet.written()), (Some(Refusal::Foreign), 0), "a repeated setup sends nothing, and the VPS belongs to its order");
        account.cancel(undelivered).await?;
        assert_eq!(account.orphans(&request).await?, Vec::new(), "one purchase has its order and the other no renewal");
        Ok(())
    })
}

#[test]
fn a_vps_is_listed_and_removed_while_the_catalog_of_its_supplier_does_not_answer() -> Outcome {
    let shelf = Shelf::hostinger(|objects| objects.stock("virtual-machines", "api/vps/v1/virtual-machines/7000", &json!({ "id": 7000 })));
    let refused = shelf.answering(usize::MAX, |request| request.uri().path().ends_with("/catalog").then(|| reply(StatusCode::FORBIDDEN, "{}")));
    online(refused, async |_| {
        let machines: &dyn Supplier<Machine> = &account()?;
        let web = found(machines, "7000").await?;
        let listed = census(machines).await?.into_iter().map(|machine| (machine.identity, machine.observed.hardware.warning.is_some())).collect::<Vec<_>>();
        assert_eq!(listed, [(web.identity.clone(), true)], "the VPS is listed and says that its plan was not read");
        let ending = machines.remove(&owned(&web), Uuid::new_v4()).await?;
        assert_eq!(machines.status(&ending.operation).await?, Progress::Finished);
        Ok(())
    })
}
