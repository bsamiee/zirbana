use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use http::Method;
use jiff::Timestamp;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Adoption, Origin, Segment};
use zirbana::route::Visibility;
use zirbana::{Document, Project, project::Version};
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, connected};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::drift;
use zirbana_deployment::retirement::report::{Effect, Settlement, Target};
use zirbana_deployment::retirement::{Selection, plan};
use zirbana_deployment::state::work::routes::{Announcement, HostnameRecords, Tunnel};
use zirbana_deployment::state::work::zones::{ZoneMove, ZoneMoveStage};
use zirbana_deployment::state::work::{self, Infrastructure, Supplied, Work};
use zirbana_dns::moves::{self, Copies, DelegationSigner, Move};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{DnsError, Progress, Publication, Stage, ZoneClient};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{self, Record};

use crate::environments::Checkout;

// --- [VALUES] --------------------------------------------------------------------------

const DOMAIN: &str = "example.com";

const ZONE: &str = "zone:example.com";

const OWNER: Uuid = Uuid::from_u128(7);

const RECORDS: [&str; 3] = ["zones", "shop", "dns_records"];

const COPIES: Copies<&str> = Copies { source: "shop", destination: "next" };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Counted {
    account: Shelf,
    listings: Arc<AtomicUsize>,
}

#[async_trait]
impl Cloud for Counted {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_listing = *request.method() == Method::GET && request.uri().path().ends_with("/dns_records");
        self.listings.fetch_add(usize::from(is_listing), Ordering::Relaxed);
        self.account.answer(request).await
    }

    async fn reset(&self) -> Outcome { self.account.reset().await }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn private_zone() -> Shelf { Shelf::cloudflare(|objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": DOMAIN, "type": "internal" }))) }

fn production(declared: &Value) -> Outcome<Document> {
    let environment = [json!({ "id": "environment:production" }), declared.clone()].into_iter().filter_map(|part| part.as_object().cloned()).flatten().collect::<Value>();
    Ok(Project::from_json(json!({ "schema": Version::VERSION, "backend": "tools", "environments": [environment] }).to_string().as_bytes())?.into_document())
}

fn route(host: &str) -> Outcome<Address> { Ok(format!("route:{host}").parse()?) }

fn leads(host: &str) -> Result<RecordSet, DnsError> { RecordSet::parse(host, "A", Ttl::Seconds(300), ["192.0.2.1"]) }

fn recorded(work: Work, outputs: work::Outputs) -> Record<Infrastructure> {
    let at = Timestamp::now();
    let outcome = Some(record::Outcome { at, result: Ok(Outputs::new(outputs)) });
    Record { current: Some(record::Request { id: Uuid::new_v4(), at, action: Action::Run, work, basis: None, outcome, .. }), .. }
}

fn declared_zone(id: &str) -> Outcome<DnsZone> { Ok(DnsZone::deserialize(json!({ "cloudflare.zone": { "id": ZONE, "existing": id } }))?) }

fn announced(publication: Publication) -> Outcome<Record<Infrastructure>> {
    let declared = declared_zone(COPIES.source)?;
    let (is_served, work) = (publication.stage == Stage::Served, Work::from(Announcement { zone: ZONE.parse()?, destination: None }));
    let records = HostnameRecords { declared: Box::new(declared), account: None, visibility: Visibility::Public, is_moving: false, publication, mirror: None };
    Ok(if is_served {
        recorded(work, work::Outputs::Route(records))
    } else {
        let open = record::Request { id: Uuid::new_v4(), at: Timestamp::now(), action: Action::Run, work, basis: None, receipt: Some(records.into()), .. };
        Record { latest: Some(open), .. }
    })
}

async fn opened(client: &Client) -> Result<ZoneClient, DnsError> { copy(client, COPIES.source).await }

async fn copy(client: &Client, id: &str) -> Result<ZoneClient, DnsError> { ZoneClient::open(Arc::new(Account { client: client.clone(), id: None }), DOMAIN, Some(id)).await }

async fn rows(client: &Client) -> Outcome<Vec<Value>> { Ok(client.list(|| client.request(Method::GET, RECORDS)).await?) }

async fn write(client: &Client, batch: &Value) -> Outcome {
    client.write::<Value>(client.request(Method::POST, RECORDS.into_iter().chain(["batch"]))?.json(batch)).await?;
    Ok(())
}

async fn held(client: &Client) -> Outcome<Copies<Vec<Value>>> {
    let rows = async |id| client.list(|| client.request(Method::GET, ["zones", id, "dns_records"])).await;
    let names = |rows: Vec<Value>| rows.into_iter().filter_map(|row| row.get("name").cloned()).collect::<Vec<_>>();
    Ok(Copies { source: rows(COPIES.source).await?, destination: rows(COPIES.destination).await? }.map(names))
}

async fn begin_move(client: &Client, trial: &Checkout, host: &str) -> Outcome {
    let zones = Copies { source: copy(client, COPIES.source).await?, destination: copy(client, COPIES.destination).await? };
    let publish = async |zone: &ZoneClient| {
        let publication = Publication::new(zone.zone().clone(), OWNER, []).revised([leads(host)?]);
        zone.publish(publication, Duration::from_mins(1), async |_: &Publication| Ok::<_, DnsError>(())).await
    };
    let (served, copied) = (publish(&zones.source).await?, publish(&zones.destination).await?);
    let current = Move {
        zones: zones.map(|zone| zone.zone().clone()),
        accounts: Copies { source: None, destination: None },
        was_delegated: false,
        signer: DelegationSigner::Absent,
        records: copied.records,
        changes: Copies::default(),
        stage: moves::Stage::Staging,
    };
    let work = Work::from(ZoneMove { former: declared_zone(COPIES.source)?, next: declared_zone(COPIES.destination)? });
    let stage = ZoneMoveStage { is_returning: false, current, settled: BTreeMap::new() };
    let moving = record::Request { id: Uuid::new_v4(), at: Timestamp::now(), action: Action::Run, work, basis: None, receipt: Some(stage.into()), .. };
    let operations = [(route(host)?, announced(served)?), (ZONE.parse()?, Record { latest: Some(moving), .. })];
    Ok(trial.update(|state| state.operations.extend(operations)).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::address("content", json!("198.51.100.1"), "api.example.com. A.values", json!(["192.0.2.2", "198.51.100.1"]))]
#[case::lifetime("ttl", json!(60), "api.example.com. A.ttl", json!({ "192.0.2.1": 60, "192.0.2.2": 300 }))]
fn all_names_of_a_zone_are_read_at_once_and_show_which_record_somebody_edited(#[case] edited: &str, #[case] value: Value, #[case] field: &str, #[case] shown: Value) -> Outcome {
    const EDITED: &str = "api.example.com";
    let listings = Arc::<AtomicUsize>::default();
    connected(Counted { account: private_zone(), listings: Arc::clone(&listings) }, |_, runtime| {
        let trial = Checkout::of(production(&json!({}))?)?;
        let publishing = async {
            let client = Client::connect("token")?;
            let zone = opened(&client).await?;
            for (host, addresses) in [("www.example.com", &["192.0.2.1"][..]), (EDITED, &["192.0.2.1", "192.0.2.2"][..])] {
                let records = RecordSet::parse(host, "A", Ttl::Seconds(300), addresses.iter().copied())?;
                let publication = Publication::new(zone.zone().clone(), OWNER, []).revised([records]);
                let served = zone.publish(publication, Duration::from_mins(1), async |_: &Publication| Ok::<_, DnsError>(())).await?;
                let (route, record) = (route(host)?, announced(served)?);
                trial.update(|state| state.operations.insert(route, record)).await?;
            }
            let rows = rows(&client).await?;
            let first = json!([EDITED, "192.0.2.1"]);
            let row = rows.iter().find(|row| json!([row.get("name"), row.get("content")]) == first).ok_or("the zone has no record for the name")?;
            write(&client, &json!({ "patches": [{ "id": row.get("id"), (edited): value }] })).await
        };
        runtime.block_on(publishing)?;
        listings.store(0, Ordering::Relaxed);

        let run = Run::new("drift", trial.host.started);
        let observing = || runtime.block_on(Box::pin(drift::observe(&run, &trial.document, &trial.environment, &trial.host)));
        let report = temp_env::with_var("CLOUDFLARE_API_TOKEN", Some("token"), observing)?;
        let drifted = report
            .differences
            .iter()
            .flat_map(|difference| difference.fields.iter().filter(|field| field.is_drifted()).map(|Field { name, observed, .. }| (&difference.address, name.as_str(), observed)));
        assert_eq!(drifted.collect::<Vec<_>>(), [(&route(EDITED)?, field, &Reading::Value(shown))], "{report}");
        assert_eq!(listings.load(Ordering::Relaxed), 1, "how often one review reads the records of the zone");
        Ok(())
    })
}

#[test]
fn a_name_whose_first_publication_was_cut_goes_with_what_it_wrote_and_leaves_the_records_of_others() -> Outcome {
    const HOST: &str = "www.example.com";
    connected(private_zone(), |internet, runtime| {
        let (client, trial) = (Client::connect("token")?, Checkout::of(production(&json!({}))?)?);
        let interrupting = async {
            let zone = opened(&client).await?;
            let unsent = Publication::new(zone.zone().clone(), OWNER, []).revised([leads(HOST)?]);
            let Progress::Stage(sent) = zone.advance(&unsent).await? else { return Err("the publication has nothing to write".into()) };
            let (route, record) = (route(HOST)?, announced(sent.clone())?);
            trial.update(|state| state.operations.insert(route, record)).await?;
            drop(zone.advance(&sent).await?);
            let others = [("www.example.com", "AAAA", "2001:db8::1"), ("api.example.com", "A", "198.51.100.1")];
            write(&client, &json!({ "posts": others.map(|(name, kind, content)| json!({ "name": name, "type": kind, "content": content, "ttl": 300 })) })).await
        };
        runtime.block_on(interrupting)?;

        let run = Run::new("destroy", trial.host.started);
        let removing = async || {
            let planned = Box::pin(plan(&run, &trial.document, &trial.environment, &trial.host, Selection::Obsolete { data: BTreeSet::new() })).await?;
            let applied = Box::pin(planned.apply(&run, &trial.document, &trial.host)).await?;
            Ok::<_, DeploymentError>((planned.actions, applied.outcomes.into_iter().map(|outcome| (outcome.target, outcome.settlement)).collect::<Vec<_>>()))
        };
        let remove = || temp_env::with_var("CLOUDFLARE_API_TOKEN", Some("token"), || runtime.block_on(removing()));
        let target = Target::from(route(HOST)?);
        assert_eq!(remove()?, (vec![(target.clone(), Effect::Records(BTreeSet::from([leads(HOST)?])))], vec![(target, Settlement::Removed)]));
        let left = runtime.block_on(rows(&client))?;
        let left = left.iter().map(|row| ["name", "type"].map(|field| row.get(field).and_then(Value::as_str).unwrap_or_default())).collect::<BTreeSet<_>>();
        assert_eq!(left, BTreeSet::from([["api.example.com", "A"], ["www.example.com", "AAAA"]]));

        internet.written();
        assert_eq!((remove()?, internet.written()), ((Vec::new(), Vec::new()), 0), "a withdrawn name is withdrawn again");
        Ok(())
    })
}

#[test]
fn a_name_withdrawn_while_its_zone_moves_leaves_both_copies_and_ends_the_move() -> Outcome {
    const HOST: &str = "www.example.com";
    let account = Shelf::cloudflare(|objects| {
        for id in [COPIES.source, COPIES.destination] {
            objects.stock("zones", &format!("zones/{id}"), &json!({ "id": id, "name": DOMAIN, "type": "internal" }));
        }
    });
    connected(account, |_, runtime| {
        let (client, trial) = (Client::connect("token")?, Checkout::of(production(&json!({}))?)?);
        runtime.block_on(begin_move(&client, &trial, HOST))?;
        let standing = Copies { source: vec![json!(HOST)], destination: vec![json!(HOST)] };
        assert_eq!(runtime.block_on(held(&client))?, standing, "both copies answer for the name before it goes");

        let run = Run::new("destroy", trial.host.started);
        let removing = async {
            let planned = Box::pin(plan(&run, &trial.document, &trial.environment, &trial.host, Selection::Obsolete { data: BTreeSet::new() })).await?;
            let applied = Box::pin(planned.apply(&run, &trial.document, &trial.host)).await?;
            Ok::<_, DeploymentError>(applied.outcomes.into_iter().map(|outcome| (outcome.target, outcome.settlement)).collect::<Vec<_>>())
        };
        let removed = temp_env::with_var("CLOUDFLARE_API_TOKEN", Some("token"), || runtime.block_on(removing))?;
        assert_eq!(removed, [(Target::from(route(HOST)?), Settlement::Removed)]);
        assert_eq!(runtime.block_on(held(&client))?, Copies::default(), "a copy still answers for the withdrawn name");
        assert_eq!(runtime.block_on(trial.state())?.operations.into_keys().collect::<Vec<_>>(), [route(HOST)?], "the move of a zone without names goes on");
        Ok(())
    })
}

#[test]
fn a_rule_of_others_that_leads_a_name_of_ours_elsewhere_shows_at_the_tunnel() -> Outcome {
    const OFFICE: &str = "accounts/023e105f4ecef8ad9ca31a8372d0c353/cfd_tunnel/office";
    const ELSEWHERE: &str = "http://10.0.0.9:80";
    let account = Shelf::cloudflare(|objects| {
        let rules = ["shop.example.com", "team.example.com"].map(|host| json!({ "hostname": host, "service": ELSEWHERE }));
        let ingress = rules.into_iter().chain([json!({ "service": "http_status:404" })]).collect::<Value>();
        objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": DOMAIN }));
        objects.stock("cfd_tunnel", OFFICE, &json!({ "id": "office", "name": "office" }));
        objects.stock("configurations", &format!("{OFFICE}/configurations"), &json!({ "config": { "ingress": ingress } }));
    });
    connected(account, |_, runtime| {
        let edge = json!({ "cloudflare.tunnel": { "adopt": "office" } });
        let routes = ["shop", "api"].map(|label| json!({ "target": "container:page", "subdomain": label, "edge": edge }));
        let trial = Checkout::of(production(&json!({
            "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } } }],
            "zone": { "cloudflare.zone": { "id": ZONE } },
            "ingress": { "entrances": "machine:web" },
            "containers": [{ "id": "container:page", "image": "127.0.0.1:1/page", "port": 8080 }],
            "routes": routes
        }))?)?;
        let tunnel = ZONE.parse::<Address>()?.child(Segment::Tunnel);
        let recording = async {
            let origin = Origin::Adopt(Adoption { id: "office".to_owned(), .. });
            let object = ObjectReference::new::<zirbana_edge::Tunnel>(Identity { id: "office".to_owned(), immutable: "office".to_owned() }, None);
            let record = recorded(Tunnel { origin: origin.clone() }.into(), work::Outputs::Tunnel(Supplied { object, origin, details: () }));
            trial.update(|state| state.records.insert(tunnel.clone(), record)).await
        };
        runtime.block_on(recording)?;

        let run = Run::new("drift", trial.host.started);
        let observing = || runtime.block_on(Box::pin(drift::observe(&run, &trial.document, &trial.environment, &trial.host)));
        let report = temp_env::with_var("CLOUDFLARE_API_TOKEN", Some("token"), observing)?;
        let fields = report.differences.iter().filter(|difference| difference.address == tunnel).flat_map(|difference| &difference.fields);
        let rules = fields.filter_map(|field| Some((field.name.strip_prefix("routes.")?, &field.observed))).collect::<BTreeMap<_, _>>();
        assert_eq!(rules, BTreeMap::from([("*", &Reading::Absent), ("shop.example.com", &Reading::Value(json!(ELSEWHERE)))]), "{report}");
        Ok(())
    })
}
