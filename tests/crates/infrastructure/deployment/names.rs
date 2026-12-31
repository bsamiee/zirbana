use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana::provider::{DnsZone, Zone, cloudflare};
use zirbana::reference::{Address, Origin, Segment};
use zirbana::route::Visibility;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::{Objects, Outcome, Shelf};
use zirbana_declarations::{backend, container, environment, ingress, route};
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::retirement::report::{Effect, Removals, Settlement, Target};
use zirbana_deployment::state::work::Supplied;
use zirbana_deployment::state::work::routes::{Announcement, HostnameRecords, Tunnel};
use zirbana_deployment::state::work::zones::{ZoneMove, ZoneMoveStage};
use zirbana_dns::moves::{self, Copies, DelegationSigner, Move};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{DnsError, Publication, Stage, ZoneClient};
use zirbana_provisioning::record::Request;

use crate::environments::{Checkout, OWNER, naming};
use crate::{closed, supplied};

// --- [FIXTURES] ------------------------------------------------------------------------

const ZONE: &str = "zone:example.com";

const HOST: &str = "www.example.com";

fn holding(zones: &'static [&'static str]) -> Arc<Shelf> {
    let stock = move |objects: &mut Objects| zones.iter().for_each(|id| objects.stock("zones", &format!("zones/{id}"), &json!({ "id": id, "name": "example.com", "type": "internal" })));
    Arc::new(Shelf::cloudflare(stock))
}

fn empty() -> Outcome<Checkout> { Checkout::declaring(&backend("tools").environments(environment("production"))) }

fn addressed(host: &str) -> Outcome<Address> { Ok(format!("route:{host}").parse()?) }

fn leads(host: &str, addresses: &[&str]) -> Result<RecordSet, DnsError> { RecordSet::parse(host, "A", Ttl::Seconds(300), addresses.iter().copied()) }

fn existing(zone: &str) -> Outcome<DnsZone> { Ok(DnsZone::Cloudflare(Zone { id: ZONE.parse()?, at: cloudflare::Zone { .. }, origin: Origin::Existing(zone.to_owned()), .. })) }

fn recorded(publication: Publication) -> Outcome<HostnameRecords> { Ok(HostnameRecords { declared: Box::new(existing("shop")?), visibility: Visibility::Public, is_moving: false, publication }) }

fn announcement() -> Outcome<Announcement> { Ok(Announcement { zone: ZONE.parse()?, .. }) }

async fn open(zone: &str) -> Outcome<ZoneClient> { Ok(ZoneClient::open(Arc::new(Account { client: Client::connect("token")?, id: None }), "example.com", Some(zone)).await?) }

async fn publish(zone: &str, records: RecordSet) -> Outcome<Publication> {
    let zone = open(zone).await?;
    let publication = Publication::new(zone.zone().clone(), OWNER, []).revised([records]);
    Ok(zone.publish(publication, Duration::from_mins(1), async |_: &Publication| Ok::<_, DnsError>(())).await?)
}

async fn announce(checkout: &Checkout, publication: Publication, host: &str) -> Outcome {
    let (route, request) = (addressed(host)?.operation(), Request::completed(announcement()?, recorded(publication)?));
    Ok(checkout.update(|state| state.place(&route, request)).await?)
}

fn rows(shelf: &Shelf, zone: &str) -> Vec<String> { shelf.change(|objects| objects.rows(&format!("zones/{zone}/dns_records")).map(|(path, _)| path.clone()).collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::address("content", json!("198.51.100.1"), "api.example.com. A.values", json!(["192.0.2.2", "198.51.100.1"]))]
#[case::lifetime("ttl", json!(60), "api.example.com. A.ttl", json!({ "192.0.2.1": 60, "192.0.2.2": 300 }))]
fn a_review_shows_which_record_of_a_name_somebody_edited(#[case] edited: &str, #[case] value: Value, #[case] field: &str, #[case] shown: Value) -> Outcome {
    const EDITED: &str = "api.example.com";
    let shelf = holding(&["shop"]);
    supplied(Arc::clone(&shelf), async || {
        let checkout = empty()?;
        for (host, addresses) in [(HOST, &["192.0.2.1"][..]), (EDITED, &["192.0.2.1", "192.0.2.2"][..])] {
            announce(&checkout, publish("shop", leads(host, addresses)?).await?, host).await?;
        }
        let editing = |objects: &mut Objects| {
            let row = objects.rows("zones/shop/dns_records").find(|(_, row)| row["name"] == EDITED && row["content"] == "192.0.2.1").map(|(path, _)| path.clone())?;
            objects.edit(&row, &json!({ (edited): value })).map(drop)
        };
        shelf.change(editing).ok_or("the zone has no record for the name")?;

        let report = checkout.drift().await?;
        let fields = report.differences.iter().flat_map(|difference| difference.fields.iter().map(|field| (&difference.address, field)));
        let drifted = fields.filter(|(_, field)| field.is_drifted()).map(|(address, Field { name, observed, .. })| (address, name.as_str(), observed));
        assert_eq!(drifted.collect::<Vec<_>>(), [(&addressed(EDITED)?, field, &Reading::Value(shown))], "{report}");
        Ok(())
    })
}

#[test]
fn a_name_whose_first_publication_was_cut_goes_with_what_it_wrote_and_leaves_the_records_of_others() -> Outcome {
    let shelf = holding(&["shop"]);
    supplied(Arc::clone(&shelf), async || {
        let (checkout, zone, records) = (empty()?, open("shop").await?, leads(HOST, &["192.0.2.1"])?);
        let (sent, _) = zone.advance(Publication::new(zone.zone().clone(), OWNER, []).revised([records.clone()])).await?;
        assert_eq!(sent.stage, Stage::Sent, "nothing to write");
        let (route, request) = (addressed(HOST)?.operation(), Request::open(announcement()?, recorded(sent.clone())?));
        checkout.update(|state| state.place(&route, request)).await?;
        drop(zone.advance(sent).await?);
        let others = [("zones/shop/dns_records/aaaa", HOST, "AAAA", "2001:db8::1"), ("zones/shop/dns_records/api", "api.example.com", "A", "198.51.100.1")];
        shelf.change(|objects| others.iter().for_each(|(path, name, kind, content)| objects.stock("dns_records", path, &json!({ "id": path, "name": name, "type": kind, "content": content }))));

        assert_eq!(checkout.removal(naming(&[])?).await?.removals.resources, BTreeMap::from([(addressed(HOST)?, Effect::Records(BTreeSet::from([records])))]));
        let removed = checkout.remove(naming(&[])?).await?.outcomes.into_iter().map(|outcome| (outcome.target, outcome.settlement));
        assert_eq!(removed.collect::<Vec<_>>(), [(Target::from(addressed(HOST)?), Settlement::Removed)]);
        assert_eq!(rows(&shelf, "shop"), others.map(|(path, ..)| path));
        assert_eq!(checkout.removal(naming(&[])?).await?.removals, Removals::default(), "a withdrawn name is gone");
        Ok(())
    })
}

#[test]
fn a_name_withdrawn_while_its_zone_moves_leaves_both_copies_and_ends_the_move() -> Outcome {
    let shelf = holding(&["next", "shop"]);
    supplied(Arc::clone(&shelf), async || {
        let (checkout, zones) = (empty()?, Copies { source: open("shop").await?, destination: open("next").await? });
        announce(&checkout, publish("shop", leads(HOST, &["192.0.2.1"])?).await?, HOST).await?;
        let current = Move {
            zones: zones.map(|zone| zone.zone().clone()),
            was_delegated: false,
            signer: DelegationSigner::Absent,
            records: publish("next", leads(HOST, &["192.0.2.1"])?).await?.records,
            attempted: Copies::default(),
            lifetime: Duration::ZERO,
            stage: moves::Stage::Staging,
        };
        let moving = ZoneMove { former: existing("shop")?, next: existing("next")? };
        let request = Request::open(moving, ZoneMoveStage { is_returning: false, current: current.into(), settled: BTreeMap::new() });
        let zone = ZONE.parse::<Address>()?.operation();
        checkout.update(|state| state.place(&zone, request)).await?;
        assert_eq!(["shop", "next"].map(|zone| rows(&shelf, zone).len()), [1, 1], "both copies answer for the name before it goes");

        let removed = checkout.remove(naming(&[])?).await?.outcomes.into_iter().map(|outcome| (outcome.target, outcome.settlement));
        assert_eq!(removed.collect::<Vec<_>>(), [(Target::from(addressed(HOST)?), Settlement::Removed)]);
        assert_eq!(["shop", "next"].map(|zone| rows(&shelf, zone).len()), [0, 0], "a copy still answers for the withdrawn name");
        assert_eq!(checkout.state().await?.operations.into_keys().collect::<Vec<_>>(), [addressed(HOST)?], "the move of a zone without names goes on");
        Ok(())
    })
}

#[test]
fn a_rule_of_others_that_leads_a_name_of_ours_elsewhere_shows_at_the_tunnel() -> Outcome {
    const OFFICE: &str = "accounts/023e105f4ecef8ad9ca31a8372d0c353/cfd_tunnel/office";
    const ELSEWHERE: &str = "http://10.0.0.9:80";
    let account = Shelf::cloudflare(|objects| {
        let rules = ["shop.example.com", "team.example.com"].map(|host| json!({ "hostname": host, "service": ELSEWHERE }));
        objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": "example.com" }));
        objects.stock("cfd_tunnel", OFFICE, &json!({ "id": "office", "name": "office" }));
        objects.stock("configurations", &format!("{OFFICE}/configurations"), &json!({ "config": { "ingress": [rules[0], rules[1], { "service": "http_status:404" }] } }));
    });
    supplied(account, async || {
        let (web, page, edge) = (closed("web"), container("page", "127.0.0.1:1/page").port(8080), zirbana_declarations::cloudflare::tunnel().adopt("office"));
        let production = environment("production")
            .machines(&web)
            .zone(zirbana_declarations::cloudflare::zone("example.com"))
            .ingress(ingress(&web))
            .containers(&page)
            .routes(["shop", "api"].map(|label| route(&page).subdomain(label).edge(&edge)));
        let checkout = Checkout::declaring(&backend("tools").environments(production))?;
        let (origin, tunnel) = (Origin::Adopt { id: "office".to_owned(), mark: None }, ZONE.parse::<Address>()?.child(Segment::Tunnel));
        let object = ObjectReference::new::<zirbana_edge::Tunnel>(Identity { id: "office".to_owned(), immutable: "office".to_owned() }, None);
        let request = Request::completed(Tunnel { origin: origin.clone() }, Supplied { object, origin, details: () });
        checkout.update(|state| state.place(&tunnel, request)).await?;

        let report = checkout.drift().await?;
        let fields = report.differences.iter().filter(|difference| difference.address == tunnel).flat_map(|difference| &difference.fields);
        let rules = fields.filter_map(|field| Some((field.name.strip_prefix("routes.")?, &field.observed))).collect::<BTreeMap<_, _>>();
        assert_eq!(rules, BTreeMap::from([("*", &Reading::Absent), ("shop.example.com", &Reading::Value(json!(ELSEWHERE)))]), "{report}");
        Ok(())
    })
}
