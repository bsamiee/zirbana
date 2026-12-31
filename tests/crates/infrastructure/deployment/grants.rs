use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use url::Host;
use uuid::Uuid;
use zirbana::declaration::Lookup;
use zirbana::literal;
use zirbana::project::Document;
use zirbana::reference::{Address, Producer, RecordedAddress, Segment};
use zirbana_accounts_tests::{Outcome, Shelf};
use zirbana_declarations::{Machine, Process, digitalocean, granted};
use zirbana_declarations::{app, backend, environment, external_zone, grant, image, ingress, reserved_address, route};
use zirbana_deployment::releases::Applied;
use zirbana_deployment::requests::Unary;
use zirbana_deployment::requests::grants::{self, LoginStage, Revocation};
use zirbana_deployment::state::release::{Contents, Running};
use zirbana_deployment::{Absence, DeploymentError};
use zirbana_project_tests::document;
use zirbana_provisioning::record::Request;
use zirbana_state::exchange::{Permit, Receipt};
use zirbana_state::records::Fingerprint;

use crate::environments::{Checkout, contents, unserved};
use crate::{server, supplied};

// --- [VALUES] --------------------------------------------------------------------------

const TOOLS: Side = Side { name: "tools", server: 7, address: Ipv4Addr::new(203, 0, 113, 207) };

const DESK: Side = Side { name: "desk", server: 8, address: Ipv4Addr::new(203, 0, 113, 208) };

const PAGE: &str = "app:web/process:web";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Side {
    name: &'static str,
    server: u64,
    address: Ipv4Addr,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn both(work: impl AsyncFnOnce() -> Outcome) -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        for Side { server, address, .. } in [TOOLS, DESK] {
            let networks = json!({ "v4": [{ "ip_address": format!("198.51.100.{server}"), "type": "public" }], "v6": [] });
            objects.stock("droplets", &format!("droplets/{server}"), &json!({ "id": server, "networks": networks }));
            objects.stock("reserved_ips", &format!("reserved_ips/{address}"), &json!({ "ip": address, "droplet": { "id": 9 } }));
        }
    });
    supplied(shelf, work)
}

impl Side {
    fn object(self, address: &str) -> Outcome<RecordedAddress> { Ok(format!("{}/production/{address}", self.name).parse()?) }

    fn server(self) -> Machine { server("web", digitalocean::droplet("s-1vcpu-1gb").region("nyc3")).existing(self.server.to_string()) }

    fn importing(self, import: &RecordedAddress) -> Outcome<Document> {
        let web = self.server();
        let caller = app("caller", image(unserved("caller"))).processes("serve", Process::new().env("PEER", granted::machine(import.to_string()).host()));
        let production = environment("production").addresses(reserved_address("front", &web).adopt(self.address.to_string())).grants(grant(&web, import.producer.to_string())).machines(web);
        Ok(document(&backend(self.name).apps(caller).environments(production))?)
    }

    fn site(self, lent: Option<(&RecordedAddress, bool)>) -> Outcome<Document> {
        let web = self.server();
        let production = environment("production").zone(external_zone(format!("{}.example", self.name))).ingress(ingress(&web)).machines(web);
        let declared = match lent {
            None => backend(self.name).environments(production),
            Some((import, protect)) => {
                let page = app("web", image(unserved("web"))).protect(protect).processes("web", Process::new().port(8080).env("PEER", granted::process(import.to_string()).public_url()));
                backend(self.name).environments(production.routes(route(&page)).grants(grant(&page, import.producer.to_string()))).apps(page)
            }
        };
        Ok(document(&declared)?)
    }
}

async fn importing_each_other(is_protected: bool) -> Outcome<[Checkout; 2]> {
    let tools = Checkout::of(TOOLS.site(Some((&DESK.object(PAGE)?, is_protected)))?)?;
    let desk = tools.beside(DESK.site(Some((&TOOLS.object(PAGE)?, false)))?)?;
    tools.apply().await?;
    desk.apply().await?;
    let imports = [tools.revision().await?, desk.revision().await?];
    let [there, here] = &imports;
    let pair = [tools.beside(TOOLS.site(Some((there, is_protected)))?)?, tools.beside(DESK.site(Some((here, false)))?)?];
    for checkout in pair.iter().chain(&pair) {
        checkout.apply().await?;
    }
    for (checkout, import) in pair.iter().zip(imports) {
        checkout.run(import).await?;
        checkout.apply().await?;
    }
    Ok(pair)
}

async fn using_each_other(is_protected: bool) -> Outcome<[Checkout; 2]> {
    let [tools, desk] = &importing_each_other(is_protected).await?;
    Ok([tools.beside(TOOLS.site(None)?)?, desk.beside(DESK.site(None)?)?])
}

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
        let intended = Box::pin(self.operator()?.intended()).await?;
        Ok(intended.document.apps.find(&literal!(Name, "web")).is_some())
    }

    async fn given_hosts(&self) -> Outcome<Vec<Host<String>>> {
        let published = self.published().await?.unwrap_or_default();
        let contracts = published.pointer("/contracts").and_then(Value::as_object).into_iter().flat_map(|contracts| contracts.values());
        let consumers = contracts.filter_map(|contract| contract.pointer("/consumers")?.as_array()).flatten();
        Ok(consumers.filter_map(|consumer| consumer.pointer("/1/offered/supply/host")).map(Host::deserialize).collect::<Result<_, _>>()?)
    }

    async fn grants(&self) -> Result<grants::GrantList, DeploymentError> { Ok(grants::List { environment: self.environment.clone() }.answer(&self.operator()?).await?.report) }

    async fn lent(&self) -> Result<Vec<(Permit, Vec<LoginStage>, Vec<Address>)>, DeploymentError> {
        Ok(self.grants().await?.lent.into_iter().map(|lent| (lent.permit, lent.logins, lent.programs.into_keys().collect())).collect())
    }

    async fn missing(&self) -> Result<Vec<Option<Absence>>, DeploymentError> { Ok(self.grants().await?.borrowed.into_iter().map(|borrowed| borrowed.missing).collect()) }

    async fn revoke(&self, consumer: Side, apply: bool, withdraw: bool) -> Outcome<(Revocation, Vec<Address>)> {
        let request = grants::Revoke { environment: self.environment.clone(), object: PAGE.parse()?, consumer: format!("{}/production", consumer.name).parse()?, apply, withdraw };
        let answered = request.answer(&self.operator()?).await?.report;
        Ok((answered.outcome, answered.programs.into_keys().collect()))
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn two_backends_give_each_other_the_reserved_address_of_a_machine_before_it_is_attached_and_before_an_app_runs() -> Outcome {
    both(async || {
        let home = Checkout::of(TOOLS.importing(&DESK.object("machine:web")?)?)?;
        let applied = async |side: Side, import: &RecordedAddress| {
            let checkout = home.beside(side.importing(import)?)?;
            let applied = checkout.apply().await?;
            Ok::<_, Box<dyn core::error::Error>>((checkout, applied))
        };
        let ((first, _), (second, _)) = (applied(TOOLS, &DESK.object("machine:web")?).await?, applied(DESK, &TOOLS.object("machine:web")?).await?);
        let imports = [(TOOLS, first.revision().await?), (DESK, second.revision().await?)];

        let mut given = BTreeSet::new();
        for (side, import) in &imports {
            given.extend(applied(*side, import).await?.0.given_hosts().await?.into_iter().map(|host| (side.name, host)));
        }
        for (side, import) in &imports {
            let (checkout, Applied { plan, outcome }) = applied(*side, import).await?;
            given.extend(checkout.given_hosts().await?.into_iter().map(|host| (side.name, host)));
            let missing = plan.imports.values().filter_map(|import| import.missing.as_ref()).collect::<Vec<_>>();
            let awaited = outcome.withheld().flat_map(|(_, needs)| needs.keys()).filter(|producer| matches!(producer, Producer::Recorded(_))).collect::<Vec<_>>();
            assert_eq!((missing, awaited), (Vec::new(), Vec::new()), "what {} still waits for", side.name);
            let state = checkout.state().await?;
            let standing =
                ["address:front", "address:front/attachment", "app:caller/release"].map(|address| address.parse().map(|address| state.record(&address).is_some_and(|record| record.current.is_some())));
            assert_eq!(standing, [Ok(true), Ok(false), Ok(false)], "{} has the address, its former server still answers there, and its app never ran: {outcome:?}", side.name);
        }
        assert_eq!(given, [TOOLS, DESK].map(|side| (side.name, Host::Ipv4(side.address))).into(), "every host a consumer ever got");
        Ok(())
    })
}

#[rstest]
#[case::whoever_ends_first(false)]
#[case::and_a_protected_one_holds_what_it_uses(true)]
fn an_app_that_left_runs_on_where_it_stands_for_those_who_use_it_and_holds_nothing_of_theirs(#[case] is_protected: bool) -> Outcome {
    both(async || {
        let [tools, desk] = Box::pin(using_each_other(is_protected)).await?;
        assert_eq!([tools.keeps_its_app().await?, desk.keeps_its_app().await?], [true, true], "each side would keep its app for the other one, whoever drops it first");
        let emptied = tools.beside(document(&backend(TOOLS.name).environments(environment("production")))?)?;
        let operator = emptied.operator()?;
        let intended = Box::pin(operator.intended()).await?;
        let kept = intended.document.environments.find(&emptied.environment).ok_or("the environment is gone")?;
        let machines = kept.machines.iter().map(|machine| machine.id.to_string()).collect::<Vec<_>>();
        assert_eq!((machines, kept.zone.is_some(), kept.routes.len()), (vec!["machine:web".to_owned()], true, 1), "what `app:web` runs on and answers at, though nothing declares it");
        tools.apply().await?;
        assert_eq!([tools.keeps_its_app().await?, desk.keeps_its_app().await?], [true, is_protected], "protection is a reason of its own to run on");
        desk.update(|state| state.records.clear()).await?;
        desk.apply().await?;
        assert!(!tools.keeps_its_app().await?, "nobody uses the app any more");
        Ok(())
    })
}

#[test]
fn a_revoked_consumer_gets_nothing_from_an_apply_until_its_revocation_is_taken_back() -> Outcome {
    both(async || {
        let ([tools, desk], web) = (Box::pin(importing_each_other(false)).await?, vec!["app:web".parse::<Address>()?]);
        let (used, revoked) = ([(Permit::Offered, vec![LoginStage::Issued], web.clone())], [(Permit::Revoked, Vec::new(), Vec::new())]);
        assert_eq!((tools.lent().await?, desk.missing().await?), (used.to_vec(), vec![None]), "before anybody revokes it");
        assert_eq!(tools.revoke(DESK, false, false).await?, (Revocation::Planned, web.clone()), "who would lose it");
        assert_eq!(tools.lent().await?, used, "after a look alone");

        assert_eq!(tools.revoke(DESK, true, false).await?, (Revocation::Ended, web), "who lost it");
        for round in ["the revocation", "an apply of the same definition"] {
            assert_eq!((tools.lent().await?, desk.missing().await?), (revoked.to_vec(), vec![Some(Absence::Revoked)]), "after {round}");
            tools.apply().await?;
        }
        assert_eq!(tools.lent().await?, revoked, "after two of them");

        assert_eq!(tools.revoke(DESK, true, true).await?.0, Revocation::Withdrawn);
        tools.apply().await?;
        assert_eq!((tools.lent().await?, desk.missing().await?), (used.to_vec(), vec![None]), "after an apply that follows its return");
        Ok(())
    })
}
