use core::net::Ipv4Addr;
use core::slice;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use url::Host;
use uuid::Uuid;
use zirbana::declaration::Lookup;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, EnvironmentAddress, Producer, RecordedAddress, Segment};
use zirbana_accounts_tests::{Outcome, Shelf};
use zirbana_declarations::{Environment, Machine, Process, digitalocean, granted};
use zirbana_declarations::{app, backend, environment, external_zone, grant, image, ingress, reserved_address, route};
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::releases::Applied;
use zirbana_deployment::requests::environments::{GrantList, LoginStage, Revocation};
use zirbana_deployment::retirement::report::{Reason, Settlement};
use zirbana_deployment::state::release::{Contents, Running};
use zirbana_deployment::{Absence, DeploymentError, RemovalSelection};
use zirbana_project_tests::document;
use zirbana_provisioning::record::Request;
use zirbana_state::exchange::{Permit, Receipt};
use zirbana_state::records::Fingerprint;

use crate::environments::{Checkout, contents, unserved};
use crate::plan::certified;
use crate::retirement::settlements;
use crate::{server, supplied};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Side {
    name: &'static str,
    server: u64,
    address: Ipv4Addr,
    protects: bool = false,
}

impl Side {
    fn object(self, address: &str) -> Outcome<RecordedAddress> { Ok(format!("{}/production/{address}", self.name).parse()?) }
    fn server(self) -> Machine { server("web", digitalocean::droplet("s-1vcpu-1gb").region("nyc3")).existing(self.server.to_string()) }

    fn caller(self, import: &RecordedAddress) -> Outcome<Document> {
        let web = self.server();
        let caller = app("caller", image(unserved("caller"))).processes("serve", Process::new().env("PEER", granted::machine(import.to_string()).host()));
        let production = environment("production").addresses(reserved_address("front", &web).adopt(self.address.to_string())).grants(grant(&web, import.producer.to_string())).machines(web);
        Ok(document(&backend(self.name).apps(caller).environments(production))?)
    }

    fn entrance(self) -> Environment {
        let web = self.server();
        environment("production").zone(external_zone(format!("{}.example.com", self.name))).ingress(ingress(&web)).machines(web)
    }

    fn page(self, import: &RecordedAddress) -> Outcome<Document> {
        let serving = Process::new().port(8080).env("PEER", granted::process(import.to_string()).public_url());
        let page = app("web", image(unserved("web"))).protect(self.protects).processes("web", serving);
        let production = self.entrance().routes(route(&page)).grants(grant(&page, import.producer.to_string()));
        Ok(document(&backend(self.name).environments(production).apps(page))?)
    }

    fn without_page(self) -> Outcome<Document> { Ok(document(&backend(self.name).environments(self.entrance()))?) }
}

// --- [VALUES] --------------------------------------------------------------------------

const TOOLS: Side = Side { name: "tools", server: 7, address: Ipv4Addr::new(203, 0, 113, 207), .. };
const DESK: Side = Side { name: "desk", server: 8, address: Ipv4Addr::new(203, 0, 113, 208), .. };

const PAGE: &str = "app:web/process:web";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Checkout {
    async fn run(&self, import: RecordedAddress) -> Outcome {
        let (app, named) = self.document.apps.first().zip(self.document.environments.first()).ok_or("the document declares no app")?;
        let receipt = Receipt { generation: Uuid::new_v4(), supply: Fingerprint::of(&"the page of the other side")? };
        let running = Contents { routes: named.routes.clone(), imports: BTreeMap::from([(import, receipt)]), ..contents(app, Fingerprint::of(&"first")?) };
        let request = Request { protected: app.options.protect, ..Request::completed(running, Running::default()) };
        Ok(self.update(|state| state.place(&Address::from(&app.id).child(Segment::Release), request)).await?)
    }

    async fn revision(&self) -> Outcome<RecordedAddress> {
        let plan = self.inspect().await?;
        let missing = plan.imports.values().map(|import| import.missing.as_ref()).collect::<Vec<_>>();
        match missing.as_slice() {
            [Some(Absence::Unpinned { pin })] => Ok(pin.clone()),
            missing => Err(format!("the plan of {} gives no revision to state: {missing:?}", self.document.backend).into()),
        }
    }

    async fn keeps_its_app(&self) -> Result<bool, DeploymentError> {
        let intended = Box::pin(self.operator()?.intended(&Apps::new())).await?;
        Ok(intended.document.apps.find(&literal!(Name, "web")).is_some())
    }

    async fn given_hosts(&self) -> Outcome<Vec<(Name, Host<String>)>> {
        let published = self.published().await?.unwrap_or_default();
        let consumers = published.get("contracts").and_then(Value::as_object).into_iter().flatten().filter_map(|(_, contract)| contract["consumers"].as_array()).flatten();
        let hosts = consumers.filter_map(|consumer| consumer.pointer("/1/issued/supply/host")).map(Host::deserialize);
        Ok(hosts.map_ok(|host| (self.document.backend.clone(), host)).collect::<Result<_, _>>()?)
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn both(work: impl AsyncFnOnce() -> Outcome) -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        for Side { server, address, .. } in [TOOLS, DESK] {
            let networks = json!({ "v4": [{ "ip_address": format!("198.51.100.{server}"), "type": "public" }], "v6": [] });
            objects.stock(&format!("droplets/{server}"), &json!({ "id": server, "networks": networks }));
            objects.stock(&format!("reserved_ips/{address}"), &json!({ "ip": address, "droplet": { "id": 9 } }));
        }
    });
    supplied(shelf, work)
}

async fn pinned([one, other]: [Side; 2], object: &str, declare: fn(Side, &RecordedAddress) -> Outcome<Document>) -> Outcome<[(Checkout, RecordedAddress); 2]> {
    let first = Checkout::of(declare(one, &other.object(object)?)?)?;
    let second = first.beside(declare(other, &one.object(object)?)?)?;
    first.apply().await?;
    second.apply().await?;
    let [there, here] = [first.revision().await?, second.revision().await?];
    Ok([(first.beside(declare(one, &there)?)?, there), (first.beside(declare(other, &here)?)?, here)])
}

async fn using_each_other(first: Side) -> Outcome<[Checkout; 2]> {
    let pair = pinned([first, DESK], PAGE, Side::page).await?;
    for (checkout, _) in pair.iter().chain(&pair) {
        checkout.apply().await?;
    }
    for (checkout, import) in &pair {
        checkout.run(import.clone()).await?;
        checkout.apply().await?;
    }
    Ok(pair.map(|(checkout, _)| checkout))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn two_backends_give_each_other_the_reserved_address_of_a_machine_before_it_is_attached_and_before_an_app_runs() -> Outcome {
    both(async || {
        let (pair, mut given) = (pinned([TOOLS, DESK], "machine:web", Side::caller).await?, BTreeSet::new());
        for (checkout, _) in &pair {
            checkout.apply().await?;
            given.extend(checkout.given_hosts().await?);
        }
        for (checkout, _) in &pair {
            let (Applied { plan, outcome }, backend) = (checkout.apply().await?, &checkout.document.backend);
            given.extend(checkout.given_hosts().await?);
            let missing = plan.imports.values().filter_map(|import| import.missing.as_ref()).collect::<Vec<_>>();
            let awaited = outcome.withheld().flat_map(|(_, needs)| needs.keys()).filter(|producer| matches!(producer, Producer::Recorded(_))).collect::<Vec<_>>();
            assert_eq!((missing, awaited), (Vec::new(), Vec::new()), "what {backend} still waits for");
            let (state, recorded) = (checkout.state().await?, ["address:front", "address:front/attachment", "app:caller/release"].try_map(str::parse::<Address>)?);
            let standing = recorded.map(|address| state.record(&address).is_some_and(|record| record.current.is_some()));
            assert_eq!(standing, [true, false, false], "{backend} has the address, its former server still answers there, and its app never ran: {outcome:?}");
        }
        assert_eq!(given, [TOOLS, DESK].map(|side| (literal!(Name, side.name), Host::Ipv4(side.address))).into(), "every host a consumer ever got");
        Ok(())
    })
}

#[rstest]
#[case::whoever_ends_first(TOOLS)]
#[case::and_a_protected_one_holds_what_it_uses(Side { protects: true, ..TOOLS })]
fn an_app_that_left_runs_on_where_it_stands_for_those_who_use_it_and_holds_nothing_of_theirs(#[case] first: Side) -> Outcome {
    both(async || {
        let [tools, desk] = Box::pin(using_each_other(first)).await?;
        let (tools, desk) = (tools.beside(first.without_page()?)?, desk.beside(DESK.without_page()?)?);
        assert_eq!([tools.keeps_its_app().await?, desk.keeps_its_app().await?], [true, true], "each side would keep its app for the other one, whoever drops it first");

        let (certificate, issued) = ("route:tools.example.com/certificate".parse::<Address>()?, certified("tools.example.com")?);
        tools.update(|state| state.records.insert(certificate.clone(), issued)).await?;
        let removal = tools.removal(RemovalSelection::Workloads).await?;
        let used = Reason::Granted { object: Box::new(PAGE.parse()?), users: BTreeSet::from(["desk/production".parse()?]) };
        assert_eq!(settlements(&removal.outcomes, &certificate), [&Settlement::Kept(used)], "{removal}");
        tools.update(|state| state.records.remove(&certificate)).await?;

        let emptied = tools.beside(document(&backend(TOOLS.name).environments(environment("production")))?)?;
        let intended = Box::pin(emptied.operator()?.intended(&Apps::new())).await?;
        let kept = intended.document.environments.find(&emptied.environment).ok_or("the environment is gone")?;
        let machines = kept.machines.iter().map(|machine| machine.id.to_string()).collect::<Vec<_>>();
        assert_eq!((machines, kept.zone.is_some(), kept.routes.len()), (vec!["machine:web".to_owned()], true, 1), "what `app:web` runs on and answers at, though nothing declares it");
        tools.apply().await?;
        assert_eq!([tools.keeps_its_app().await?, desk.keeps_its_app().await?], [true, first.protects], "protection is a reason of its own to run on");
        desk.update(|state| state.records.clear()).await?;
        desk.apply().await?;
        assert!(!tools.keeps_its_app().await?, "nobody uses the app any more");
        Ok(())
    })
}

#[test]
fn a_consumer_loses_its_access_until_the_revocation_is_taken_back_and_nothing_by_a_look_alone() -> Outcome {
    both(async || {
        let [tools, desk] = Box::pin(using_each_other(TOOLS)).await?;
        let (page, consumer) = (PAGE.parse::<Address>()?, "desk/production".parse::<EnvironmentAddress>()?);
        let [used, revoked] = [(Permit::Offered, vec![LoginStage::Issued], None), (Permit::Revoked, Vec::new(), Some(Absence::Revoked))];
        let steps = [
            ((false, false), Revocation::Planned, &used),
            ((false, true), Revocation::Ended, &revoked),
            ((true, false), Revocation::Withdrawing, &revoked),
            ((true, true), Revocation::Withdrawn, &used),
        ];
        for ((withdraw, apply), outcome, want) in steps {
            let (answered, _) = tools.operator()?.revoke_grant(&page, &consumer, withdraw, apply).await?;
            tools.apply().await?;
            let (GrantList { lent, .. }, GrantList { borrowed, .. }) = (tools.operator()?.list_grants().await?, desk.operator()?.list_grants().await?);
            let standing = lent.into_iter().zip(borrowed).map(|(lent, borrowed)| (lent.permit, lent.logins, borrowed.missing)).collect::<Vec<_>>();
            assert_eq!((answered.outcome, standing.as_slice()), (outcome, slice::from_ref(want)), "after the next apply of the same definition");
        }
        Ok(())
    })
}
