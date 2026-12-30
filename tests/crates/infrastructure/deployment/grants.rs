use core::error::Error;
use core::net::Ipv4Addr;
use std::collections::BTreeMap;

use itertools::Itertools;
use rstest::rstest;
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::{Value, json};
use serde_with::{Map, serde_as};
use url::Host;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::project::{Document, Version};
use zirbana::reference::{Address, Producer, RecordedAddress, Segment};
use zirbana::{Project, literal};
use zirbana_accounts_tests::{Shelf, connected};
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::{DefinitionSource, Host as Computer, Run};
use zirbana_deployment::plan::{Intended, inspect};
use zirbana_deployment::releases::{Applied, apply};
use zirbana_deployment::requests::grants;
use zirbana_deployment::requests::{Invocation, Operation, invoke};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::release::{Contents, Running};
use zirbana_deployment::state::work;
use zirbana_deployment::{Absence, DeploymentError, MissingImport};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_state::exchange::Receipt;
use zirbana_state::records::Fingerprint;
use zirbana_terminal::capture::Capture;

use crate::environments::{Checkout, contents, stage};

// --- [VALUES] --------------------------------------------------------------------------

const TOOLS: Backend = Backend { name: "tools", server: 7, address: Ipv4Addr::new(203, 0, 113, 207) };

const DESK: Backend = Backend { name: "desk", server: 8, address: Ipv4Addr::new(203, 0, 113, 208) };

const FORMER_SERVER: u64 = 9;

const PAGE: &str = "app:web/process:serve";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Backend {
    name: &'static str,
    server: u64,
    address: Ipv4Addr,
}

#[derive(Debug, Deserialize)]
struct Publication {
    contracts: BTreeMap<Uuid, Contract>,
}

#[derive(Debug, Deserialize)]
struct Contract {
    consumers: Vec<(String, Admission)>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Admission {
    Offered(Option<Issued>),
}

#[derive(Debug, Deserialize)]
struct Issued {
    supply: Supply,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Supply {
    Host(Host<String>),
}

#[derive(Debug, Deserialize)]
struct Listed {
    lent: Vec<Lent>,
    borrowed: Vec<Borrowed>,
}

#[serde_as]
#[derive(Debug, PartialEq, Deserialize)]
struct Lent {
    object: String,
    consumer: String,
    permit: String,
    logins: Vec<String>,
    #[serde_as(as = "Map<_, _>")]
    programs: Vec<(String, IgnoredAny)>,
}

#[derive(Debug, Deserialize)]
struct Borrowed {
    missing: Option<MissingImport>,
}

#[serde_as]
#[derive(Debug, Deserialize)]
struct Answer {
    outcome: String,
    #[serde_as(as = "Map<_, _>")]
    programs: Vec<(String, IgnoredAny)>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn supplied(work: impl AsyncFnOnce() -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let shelf = Shelf::digitalocean(|objects| {
        for Backend { server, address, .. } in [TOOLS, DESK] {
            let networks = json!({ "v4": [{ "ip_address": format!("198.51.100.{server}"), "type": "public" }], "v6": [] });
            objects.stock("droplets", &format!("droplets/{server}"), &json!({ "id": server, "networks": networks }));
            objects.stock("reserved_ips", &format!("reserved_ips/{address}"), &json!({ "ip": address, "droplet": { "id": FORMER_SERVER } }));
        }
    });
    let login = [("DIGITALOCEAN_TOKEN", Some("token")), ("SSH_AUTH_SOCK", None)];
    connected(shelf, |_, runtime| temp_env::with_vars(login, || runtime.block_on(work())))
}

impl Backend {
    fn machine(self) -> Result<RecordedAddress, Box<dyn Error>> { Ok(format!("{}/production/machine:web", self.name).parse()?) }

    fn silent_server(self) -> Value {
        let droplet = json!({ "digitalocean.droplet": { "region": "nyc3", "size": "s-1vcpu-1gb" } });
        json!({ "id": "machine:web", "existing": self.server.to_string(), "capacity": droplet, "connection": { "identity": { "sshAgent": {} } } })
    }

    fn importing(self, import: &RecordedAddress) -> Result<Document, Box<dyn Error>> {
        let source = json!({ "image": { "reference": format!("127.0.0.1:1/caller@sha256:{}", "0".repeat(64)) } });
        let serve = json!({ "env": { "PEER": { "output": { "from": import, "field": "host" } } } });
        let document = json!({
            "schema": Version::VERSION,
            "backend": self.name,
            "apps": [{ "id": "app:caller", "source": source, "processes": { "serve": serve } }],
            "environments": [{
                "id": "environment:production",
                "machines": [self.silent_server()],
                "addresses": [{ "id": "address:front", "on": "machine:web", "adopt": self.address }],
                "grants": [{ "from": "machine:web", "to": [import.producer] }],
            }],
        });
        Ok(Project::from_json(document.to_string().as_bytes())?.into_document())
    }
}

fn site(backend: Backend, lent: Option<(&RecordedAddress, bool)>) -> Result<Document, Box<dyn Error>> {
    let web = lent.map(|(import, protect)| {
        let serve = json!({ "port": 8080, "env": { "PEER": { "output": { "from": import, "field": "publicUrl" } } } });
        let source = json!({ "image": { "reference": format!("127.0.0.1:1/web@sha256:{}", "0".repeat(64)) } });
        json!({ "id": "app:web", "source": source, "protect": protect, "processes": { "serve": serve } })
    });
    let (route, grant) = (lent.map(|_| json!({ "target": PAGE })), lent.map(|(import, _)| json!({ "from": PAGE, "to": [import.producer] })));
    let document = json!({
        "schema": Version::VERSION,
        "backend": backend.name,
        "apps": web.as_slice(),
        "environments": [{
            "id": "environment:production",
            "machines": [backend.silent_server()],
            "zone": { "externalZone": { "id": format!("zone:{}.example", backend.name) } },
            "ingress": { "entrances": "machine:web" },
            "routes": route.as_slice(),
            "grants": grant.as_slice(),
        }],
    });
    Ok(Project::from_json(document.to_string().as_bytes())?.into_document())
}

fn runs(state: &mut Snapshot, document: &Document, import: &RecordedAddress) -> Result<(), Box<dyn Error>> {
    let (app, named) = document.apps.first().zip(document.environments.first()).ok_or("the document declares no app")?;
    let receipt = Receipt { generation: Uuid::new_v4(), supply: Fingerprint::of(&"the page of the other side")? };
    let running = Contents { routes: named.routes.clone(), imports: BTreeMap::from([(import.clone(), receipt)]), ..contents(app, Fingerprint::of(&"first")?) };
    let address = Address::from(&app.id).child(Segment::Release);
    let record = state.records.entry(address.clone()).or_default();
    record.reject("superseded by the fixture".to_owned());
    record.intend(&address, Action::Update, running.into(), Some(stage().into()), None)?;
    record.complete(Outputs::new(work::Outputs::Release(Running::default())));
    record.protect(app.options.protect);
    Ok(())
}

async fn importing_each_other(is_protected: bool) -> Result<[Checkout; 2], Box<dyn Error>> {
    let page = |backend: &str| format!("{backend}/production/{PAGE}").parse::<RecordedAddress>();
    let tools = Checkout::of(site(TOOLS, Some((&page("desk")?, is_protected)))?)?;
    let desk = tools.beside(site(DESK, Some((&page("tools")?, false)))?)?;
    tools.applied().await?;
    desk.applied().await?;
    let imports = [tools.revision().await?, desk.revision().await?];
    let [there, here] = &imports;
    let pair = [tools.beside(site(TOOLS, Some((there, is_protected)))?)?, tools.beside(site(DESK, Some((here, false)))?)?];
    for checkout in pair.iter().chain(&pair) {
        checkout.applied().await?;
    }
    for (checkout, import) in pair.iter().zip(&imports) {
        checkout.update(|state| runs(state, &checkout.document, import)).await??;
        checkout.applied().await?;
    }
    Ok(pair)
}

async fn using_each_other(is_protected: bool) -> Result<[Checkout; 2], Box<dyn Error>> {
    let [tools, desk] = &importing_each_other(is_protected).await?;
    Ok([tools.beside(site(TOOLS, None)?)?, desk.beside(site(DESK, None)?)?])
}

impl Checkout {
    async fn applied(&self) -> Result<Applied, DeploymentError> {
        let Self { document, environment, host, .. } = self;
        Box::pin(apply(&Run::new("apply", host.started), document, (environment, &Apps::new()), host)).await
    }

    async fn revision(&self) -> Result<RecordedAddress, Box<dyn Error>> {
        let Self { document, environment, host, .. } = self;
        let plan = Box::pin(inspect(&Run::new("plan", host.started), document, environment, &Apps::new(), host, false)).await?;
        let missing = plan.imports.values().map(|import| import.missing.as_ref()).collect::<Vec<_>>();
        match missing.as_slice() {
            [Some(MissingImport { reason: Absence::Unpinned { pin }, .. })] => Ok(pin.clone()),
            missing => Err(format!("the plan of {} gives no revision to state: {missing:?}", document.backend).into()),
        }
    }

    async fn asked<Report: DeserializeOwned>(&self, request: impl Operation) -> Result<Report, Box<dyn Error>> {
        let host = Computer { definition: DefinitionSource::Document(serde_json::to_vec(&self.document)?.into()), ..self.host.clone() };
        let answered = Box::pin(invoke(request, &Run::new("grant", host.started), &host, Capture::default)).await;
        let Invocation { result, .. } = answered.map_err(|(failure, report)| format!("{failure}, after {report:?}"))?;
        Ok(serde_path_to_error::deserialize(result)?)
    }

    async fn keeps_its_app(&self) -> Result<bool, DeploymentError> {
        let Self { document, environment, host, .. } = self;
        let intended = Box::pin(Intended::read(&Run::new("plan", host.started), document, environment, host)).await?;
        Ok(intended.document.app(&literal!(Name, "web")).is_some())
    }

    async fn given_hosts(&self) -> Result<Vec<Host<String>>, Box<dyn Error>> {
        let published = self.published().await?.map(Publication::deserialize).transpose()?;
        let consumers = published.into_iter().flat_map(|publication| publication.contracts.into_values()).flat_map(|contract| contract.consumers);
        Ok(consumers.filter_map(|(_, Admission::Offered(issued))| issued).map(|Issued { supply: Supply::Host(host) }| host).collect())
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_login("app:api/database:db", "issue its login of `app:api/database:db`")]
#[case::a_public_url("app:api/process:web", "publish the address of `app:api/process:web`")]
#[case::an_ordered_server("machine:web", "publish the address of `machine:web` once it is ordered")]
fn an_import_without_a_value_names_what_its_producer_still_has_to_do(#[case] object: &str, #[case] step: &str) -> Result<(), Box<dyn Error>> {
    let missing = MissingImport { contract: format!("studio/production/{object}@0198c0de-6f1a-5c3e-9b2d-5a4f3e2d1c0b").parse()?, reason: Absence::Unissued };
    let expected =
        format!("waits for `studio/production` to {step}. An `apply` here asks for it and goes on without this program. Then the controller there does it, or `zirbana apply production` at `studio`");
    assert_eq!(missing.to_string(), expected);
    Ok(())
}

#[test]
fn two_backends_give_each_other_the_reserved_address_of_a_machine_before_it_is_attached_and_before_an_app_runs() -> Result<(), Box<dyn Error>> {
    supplied(async || {
        let [tools, desk] = [TOOLS.machine()?, DESK.machine()?];
        let home = Checkout::of(TOOLS.importing(&desk)?)?;
        let applied = async |backend: Backend, import: &RecordedAddress| {
            let checkout = home.beside(backend.importing(import)?)?;
            let applied = checkout.applied().await?;
            Ok::<_, Box<dyn Error>>((checkout, applied))
        };
        let ((first, _), (second, _)) = (applied(TOOLS, &desk).await?, applied(DESK, &tools).await?);
        let imports = [(TOOLS, first.revision().await?), (DESK, second.revision().await?)];

        let mut given = BTreeMap::<_, Vec<_>>::new();
        for (backend, import) in &imports {
            let (checkout, _) = applied(*backend, import).await?;
            given.entry(backend.name).or_default().extend(checkout.given_hosts().await?);
        }
        for (backend, import) in &imports {
            let (checkout, Applied { plan, outcome }) = applied(*backend, import).await?;
            given.entry(backend.name).or_default().extend(checkout.given_hosts().await?);
            let missing = plan.imports.values().filter_map(|import| import.missing.as_ref()).collect::<Vec<_>>();
            let awaited = outcome.withheld().flat_map(|(_, needs)| needs.keys()).filter(|producer| matches!(producer, Producer::Recorded(_))).collect::<Vec<_>>();
            assert_eq!((missing, awaited), (Vec::new(), Vec::new()), "what {} still waits for", backend.name);
            let state = checkout.state().await?;
            let stands = |address: &str| Ok::<_, Box<dyn Error>>(state.record(&address.parse::<Address>()?).is_some_and(|record| record.current.is_some()));
            let standing = [stands("address:front")?, stands("address:front/attachment")?, stands("app:caller/release")?];
            assert_eq!(standing, [true, false, false], "{} has the address, its former server still answers there, and its app never ran: {outcome:?}", backend.name);
        }
        let given = given.into_iter().map(|(name, hosts)| (name, hosts.into_iter().dedup().collect::<Vec<_>>())).collect::<BTreeMap<_, _>>();
        assert_eq!(given, BTreeMap::from([TOOLS, DESK].map(|backend| (backend.name, vec![Host::Ipv4(backend.address)]))), "every host a consumer ever got");
        Ok(())
    })
}

#[test]
fn two_apps_that_use_each_other_end_one_apply_after_the_other() -> Result<(), Box<dyn Error>> {
    supplied(async || {
        let [tools, desk] = Box::pin(using_each_other(false)).await?;
        assert_eq!([tools.keeps_its_app().await?, desk.keeps_its_app().await?], [true, true], "each side would keep its app for the other one, whoever drops it first");
        tools.applied().await?;
        assert_eq!([tools.keeps_its_app().await?, desk.keeps_its_app().await?], [true, false], "an app that runs on only for others holds no app of theirs");
        desk.update(|state| state.records.clear()).await?;
        desk.applied().await?;
        assert!(!tools.keeps_its_app().await?, "nobody uses the app any more");
        Ok(())
    })
}

#[test]
fn a_protected_app_that_left_the_definition_still_holds_what_it_uses() -> Result<(), Box<dyn Error>> {
    supplied(async || {
        let [tools, desk] = Box::pin(using_each_other(true)).await?;
        tools.applied().await?;
        assert_eq!([tools.keeps_its_app().await?, desk.keeps_its_app().await?], [true, true], "protection is a reason of its own to run on");
        Ok(())
    })
}

#[test]
fn a_revoked_consumer_gets_nothing_from_an_apply_until_its_revocation_is_taken_back() -> Result<(), Box<dyn Error>> {
    supplied(async || {
        let [tools, desk] = Box::pin(importing_each_other(false)).await?;
        let lent = async || Ok::<_, Box<dyn Error>>(tools.asked::<Listed>(grants::List { environment: tools.environment.clone() }).await?.lent);
        let missing = async || {
            let Listed { borrowed, .. } = desk.asked(grants::List { environment: desk.environment.clone() }).await?;
            Ok::<_, Box<dyn Error>>(borrowed.into_iter().map(|Borrowed { missing }| missing.map(|missing| missing.reason)).collect::<Vec<_>>())
        };
        let revoke = async |apply: bool, withdraw: bool| {
            let request = grants::Revoke { environment: tools.environment.clone(), object: PAGE.parse()?, consumer: "desk/production".parse()?, apply, withdraw };
            let Answer { outcome, programs } = tools.asked(request).await?;
            Ok::<_, Box<dyn Error>>((outcome, programs.into_iter().map(|(program, _)| program).collect::<Vec<_>>()))
        };
        let row = |permit: &str, logins: &[&str], programs: &[&str]| Lent {
            object: PAGE.to_owned(),
            consumer: "desk/production".to_owned(),
            permit: permit.to_owned(),
            logins: logins.iter().map(ToString::to_string).collect(),
            programs: programs.iter().map(|program| (program.to_string(), IgnoredAny)).collect(),
        };
        let (used, revoked, web) = (|| vec![row("offered", &["issued"], &["app:web"])], || vec![row("revoked", &[], &[])], vec!["app:web".to_owned()]);
        assert_eq!((lent().await?, missing().await?), (used(), vec![None]), "before anybody revokes it");

        assert_eq!(revoke(false, false).await?, ("planned".to_owned(), web.clone()), "who would lose it");
        assert_eq!(lent().await?, used(), "after a look alone");
        assert_eq!(revoke(true, false).await?, ("ended".to_owned(), web), "who lost it");
        for round in ["the revocation", "an apply of the same definition"] {
            assert_eq!((lent().await?, missing().await?), (revoked(), vec![Some(Absence::Revoked)]), "after {round}");
            tools.applied().await?;
        }
        assert_eq!(lent().await?, revoked(), "after two of them");

        assert_eq!(revoke(true, true).await?.0, "withdrawn");
        tools.applied().await?;
        assert_eq!((lent().await?, missing().await?), (used(), vec![None]), "after an apply that follows its return");
        Ok(())
    })
}

#[test]
fn an_app_in_use_keeps_the_machine_and_the_zone_that_left_the_definition_with_it() -> Result<(), Box<dyn Error>> {
    supplied(async || {
        let [tools, _] = Box::pin(using_each_other(false)).await?;
        let emptied = tools.document.environments.iter().map(|named| Environment { id: named.id.clone(), .. }).collect();
        let checkout = tools.beside(Document { environments: emptied, ..tools.document.clone() })?;
        let Checkout { document, environment, host, .. } = &checkout;
        let intended = Box::pin(Intended::read(&Run::new("plan", host.started), document, environment, host)).await?;
        let kept = intended.document.environment(environment).ok_or("the environment is gone")?;
        let machines = kept.machines.iter().map(|machine| machine.id.to_string()).collect::<Vec<_>>();
        assert_eq!((machines, kept.zone.is_some(), kept.routes.len()), (vec!["machine:web".to_owned()], true, 1), "what `app:web` runs on and answers at");
        Ok(())
    })
}
