use core::{mem::discriminant, num::NonZero};

use futures::FutureExt;
use reqwest::{Method, StatusCode};
use rstest::rstest;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Condition, Lookup, Observation, Owner, Progress, ProviderError, Refusal, Resource, Supplier, SyncStatus, hostinger, http::parse};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Request, Shelf, bought, census, keeps_the_contract, online, reply};
use zirbana_compute::Compute;
use zirbana_compute::fencing::Halted;
use zirbana_compute::machines::hostinger::{Account, Launch, RestorePoint};
use zirbana_compute::machines::{Lifecycle, Machine, MachineOrder, PowerState};

use crate::accounts::{OWNER, found, order, owned, request};
use crate::machines::powered;

// --- [VALUES] --------------------------------------------------------------------------

const TEMPLATE: NonZero<u64> = NonZero::new(6523).unwrap();
const SCRIPT: Option<NonZero<u64>> = NonZero::new(1);
const OTHER: Uuid = Uuid::from_u128(9);

// --- [FIXTURES] ------------------------------------------------------------------------

fn account() -> Result<Account, ProviderError> { Ok(Account::new(hostinger::Client::connect("token")?, NonZero::new(521))) }

fn vps(post_install_script: Option<NonZero<u64>>) -> MachineOrder {
    order("hostingercom-vps-kvm2", Launch { price: "hostingercom-vps-kvm2-usd-1m".to_owned(), template: TEMPLATE, payment_method: None, post_install_script })
}

fn is_at_servers(request: &Request<Bytes>, method: &Method) -> bool { request.method() == method && request.uri().path().ends_with("/virtual-machines") }

fn paying() -> impl Cloud + 'static {
    let shelf = Shelf::hostinger(|objects| objects.publish("virtual-machines", &json!({ "state": "initial" })));
    let unpaid = shelf.interposed(usize::MAX, |shelf, request| {
        let ordered = async move {
            let bought = parse::<Value>(shelf.answer(request.clone()).await.body()).unwrap_or_default();
            let [server, subscription] = ["/virtual_machine/id", "/order/subscription_id"].map(|field| bought.pointer(field));
            let place = format!("api/vps/v1/virtual-machines/{}", server.and_then(Value::as_u64).unwrap_or_default());
            shelf.change(|objects| {
                objects.edit(&place, &json!({ "hostname": "srv1.hstgr.cloud" }));
            });
            reply(StatusCode::ACCEPTED, json!({ "id": 2_957_086, "subscription_id": subscription, "status": "payment_initiated" }).to_string())
        };
        is_at_servers(request, &Method::POST).then(|| ordered.boxed())
    });
    unpaid.answering(2, |request| is_at_servers(request, &Method::GET).then(|| reply(StatusCode::OK, "[]")))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn hostinger_keeps_the_contract_and_sells_no_port_that_nothing_opens() -> Outcome {
    let shelf = Shelf::hostinger(|objects| {
        objects.publish("virtual-machines", &json!({ "state": "stopped" }));
        objects.stock("api/vps/v1/virtual-machines/7000", &json!({}));
        objects.stock("api/billing/v1/subscriptions/Azz353Uhl1xC54pR0", &json!({}));
    });
    online(shelf, async |internet| {
        let (machines, order, unset): (&dyn Supplier<Machine>, _, _) = (&account()?, &vps(SCRIPT), vps(None));
        assert!(machines.create(request(&unset), OWNER).await.is_err_and(|refused| refused.is_rejected()), "no script sets the port");
        keeps_the_contract(internet, machines, async || Ok(order), |order| request(order)).await
    })
}

#[rstest]
#[case::whose_setup_failed("error")]
#[case::that_the_abuse_team_suspended("suspended")]
fn a_paid_vps_that_only_a_person_can_bring_up_is_neither_a_new_order_nor_off(#[case] state: &'static str) -> Outcome {
    online(Shelf::hostinger(move |objects| objects.publish("virtual-machines", &json!({ "state": state }))), async |_| {
        let machines: &dyn Supplier<Machine> = &account()?;
        let operation = machines.create(request(&vps(SCRIPT)), OWNER).await?.operation;
        let progress = machines.status(&operation).await?;
        assert!(matches!(progress, Progress::Awaiting(_)), "{progress:?}");
        let bought = machines.read(Lookup::Owner(OWNER)).await?.ok_or("the purchase left nothing")?;
        assert_eq!((bought.failure().is_some(), Machine::removal(&bought), Halted::of(&bought)), (true, SyncStatus::OutOfSync, None));
        Ok(())
    })
}

#[test]
fn a_vps_that_arrives_after_its_payment_belongs_to_the_order_that_sets_it_up_first() -> Outcome {
    online(paying(), async |internet| {
        let (account, order) = (&account()?, vps(SCRIPT));
        let machines: &dyn Supplier<Machine> = account;
        let ordered = machines.create(request(&order), OWNER).await?;
        assert_eq!((ordered.id, machines.find_order(&request(&order), OWNER).await?), (None, None), "nothing has the mark of the order while it is paid");
        let unpaid = machines.status(&ordered.operation).await?;
        assert!(matches!(unpaid, Progress::Awaiting(_)), "{unpaid:?}");
        let progress = [machines.status(&ordered.operation).await?, machines.status(&ordered.operation).await?];
        assert_eq!(progress, [Progress::Pending { after: None }, Progress::Finished]);
        let delivered = machines.find_order(&request(&order), OWNER).await?.ok_or("the VPS has no mark of its order")?;
        assert_eq!((delivered.observed.power, internet.written()), (PowerState::Running, 2), "one purchase and one setup");

        let late = machines.create(request(&order), Uuid::new_v4()).await?.operation;
        let taken = census(machines).await?.into_iter().find(|vps| vps.owner.is_none()).ok_or("the second purchase left nothing")?;
        account.set_up(&taken.identity.id, &request(&order), OTHER).await?;
        internet.written();
        let refused = machines.status(&late).await.err().and_then(|error| error.refusal());
        assert_eq!((refused, internet.written()), (Some(Refusal::Foreign), 0), "the order that paid for it must not rename it back");
        Ok(())
    })
}

#[test]
fn a_rebuilt_vps_gets_the_mark_of_its_order_back() -> Outcome {
    online(Shelf::hostinger(|_| ()), async |_| {
        let account = &account()?;
        let machines: &dyn Supplier<Machine> = account;
        let bought = bought(machines, request(&vps(SCRIPT)), OWNER).await?;
        let rebuild = account.rebuild(&bought, TEMPLATE, None, "ssh-ed25519 AAAA web").await?;
        assert_eq!(machines.read(Lookup::Owner(OWNER)).await?, None, "Hostinger gives a rebuilt VPS its own host name");
        assert_eq!([machines.status(&rebuild).await?, machines.status(&rebuild).await?], [Progress::Pending { after: None }, Progress::Finished]);
        assert_eq!(machines.read(Lookup::Owner(OWNER)).await?.map(|marked| marked.identity), Some(bought.identity));
        Ok(())
    })
}

#[rstest]
#[case::created("created", Progress::Pending { after: None })]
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
            objects.stock(&format!("api/billing/v1/subscriptions/{id}"), &json!({ "name": plan, "created_at": bought_at }));
            if let Some((number, hostname, state)) = server {
                objects.stock(&format!("api/vps/v1/virtual-machines/{number}"), &json!({ "subscription_id": id, "hostname": hostname, "state": state, "data_center_id": null }));
            }
        }
    });
    online(shelf, async |internet| {
        let (account, order) = (&account()?, vps(SCRIPT));
        let (machines, request): (&dyn Supplier<Machine>, _) = (account, request(&order));
        assert_eq!(machines.find_order(&request, OWNER).await?, None, "no VPS has the mark of the order");
        let orphans = account.orphans(&request).await?;
        let purchases = orphans.iter().map(|orphan| (orphan.subscription.id.as_str(), orphan.machine.as_deref())).collect::<Vec<_>>();
        assert_eq!(purchases, [("lost", Some("7002")), ("undelivered", None)], "purchases of its plan that nobody set up, whatever the clocks say, the last one first");
        let [lost, undelivered] = orphans.as_array::<2>().ok_or("two purchases have no order")?;
        let setup = account.set_up(lost.machine.as_deref().ok_or("the lost purchase has a VPS")?, &request, OWNER).await?;
        assert_eq!(machines.status(&setup).await?, Progress::Finished);
        let recovered = machines.find_order(&request, OWNER).await?.ok_or("the VPS has no mark of its order")?;
        assert_eq!((recovered.identity.id.as_str(), recovered.observed.power), ("7002", PowerState::Running));
        internet.written();
        account.set_up(&recovered.identity.id, &request, OWNER).await?;
        let refused = account.set_up(&recovered.identity.id, &request, OTHER).await.err().and_then(|error| error.refusal());
        assert_eq!((refused, internet.written()), (Some(Refusal::Foreign), 0), "a repeated setup sends nothing, and the VPS belongs to its order");
        account.client.set_renewal(&undelivered.subscription.id, false).await?;
        assert_eq!(account.orphans(&request).await?, Vec::new(), "one purchase has its order and the other no renewal");
        Ok(())
    })
}

#[test]
fn an_upgrade_is_bought_once_at_the_price_that_was_told_before() -> Outcome {
    online(Shelf::hostinger(|objects| objects.stock("api/vps/v1/virtual-machines/7000", &json!({}))), async |internet| {
        let account = &account()?;
        let machines: &dyn Supplier<Machine> = account;
        let web = found(machines, "7000").await?;
        let larger = account.subscription(&web).await?.upgrade_prices.unwrap_or_default();
        let price = larger.iter().find_map(|plan| plan.item_price_id.as_deref()).ok_or("the subscription has no larger plan")?;
        let upgrade = account.estimate_upgrade(&web, price).await?;
        assert_eq!(upgrade.estimate.amount(upgrade.estimate.amount_due), Some(Decimal::new(5_829, 2)));
        internet.written();
        let ordered = account.upgrade(&upgrade, None).await?;
        assert_eq!((machines.status(&ordered).await?, internet.written()), (Progress::Finished, 1));
        let repeated = account.upgrade(&upgrade, None).await.err().and_then(|error| error.refusal());
        assert!(matches!(repeated, Some(Refusal::State(_))) && internet.written() == 0, "the price was told for the former plan: {repeated:?}");
        Ok(())
    })
}

#[test]
fn a_vps_is_listed_and_removed_while_the_catalog_of_its_supplier_does_not_answer() -> Outcome {
    let shelf = Shelf::hostinger(|objects| {
        objects.stock("api/vps/v1/virtual-machines/7000", &json!({}));
        objects.stock("api/billing/v1/subscriptions/Azz353Uhl1xC54pR0", &json!({ "expires_at": "2126-03-27T11:54:22Z" }));
    });
    let refused = shelf.answering(usize::MAX, |request| request.uri().path().ends_with("/catalog").then(|| reply(StatusCode::FORBIDDEN, "{}")));
    online(refused, async |_| {
        let machines: &dyn Supplier<Machine> = &account()?;
        let web = found(machines, "7000").await?;
        let listed = census(machines).await?.into_iter().map(|machine| (machine.identity, machine.observed.hardware.warning.is_some())).collect::<Vec<_>>();
        assert_eq!(listed, [(web.identity.clone(), true)], "the VPS is listed and says that its plan was not read");
        let removed = machines.remove(&owned(&web), Uuid::new_v4(), machines.limits().step).await?.map(|ending| ending.observed.lifecycle);
        assert_eq!(
            (web.observed.lifecycle, removed),
            (Lifecycle::Prepaid { renews: Some(true) }, Some(Lifecycle::Prepaid { renews: Some(false) })),
            "a VPS runs to the end of its term and is not paid again"
        );
        Ok(())
    })
}
