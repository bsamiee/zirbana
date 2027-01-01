use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana::provider::{DnsZone, Zone, cloudflare};
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana::route::Visibility;
use zirbana_accounts::cloudflare::Account;
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::{Objects, Outcome, Shelf};
use zirbana_declarations::{backend, container, environment, ingress, route};
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::retirement::report::{Effect, Settlement, Target};
use zirbana_deployment::state::work::routes::{Announcement, HostnameRecords, Tunnel};
use zirbana_deployment::state::work::zones::{ZoneMove, ZoneMoveStage};
use zirbana_deployment::state::work::{Infrastructure, Supplied};
use zirbana_dns::moves::Move;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{DnsError, Publication, Stage, ZoneClient};
use zirbana_provisioning::record::Request;

use crate::environments::{Checkout, OWNER, naming};
use crate::{closed, supplied};

// --- [VALUES] --------------------------------------------------------------------------

const ZONE: &str = "zone:example.com";
const HOST: &str = "www.example.com";
const EDITED: &str = "api.example.com";

// --- [FIXTURES] ------------------------------------------------------------------------

fn moved(zones: &'static [&'static str], run: impl AsyncFnOnce(&Shelf, Checkout) -> Outcome) -> Outcome {
    let zone = |id: &str| json!({ "name": "example.com", "type": "internal", "name_servers": [format!("{id}.ns.cloudflare.com")] });
    let shelf = Arc::new(Shelf::cloudflare(move |objects| zones.iter().for_each(|id| objects.stock(&format!("zones/{id}"), &zone(id)))));
    supplied(Arc::clone(&shelf), async || run(&shelf, Checkout::declaring(&backend("tools").environments(environment("production")))?).await)
}

fn leads(host: &str, addresses: &[&str]) -> Result<RecordSet, DnsError> { RecordSet::parse(host, "A", Ttl::Seconds(300), addresses.iter().copied()) }
fn existing(zone: &str) -> Outcome<DnsZone> { Ok(DnsZone::Cloudflare(Zone { id: ZONE.parse()?, at: cloudflare::Zone { .. }, origin: Origin::Existing(zone.to_owned()), .. })) }
async fn open(zone: &str) -> Outcome<ZoneClient> { Ok(ZoneClient::open(Arc::new(Account::connect("token")?), "example.com", Some(zone)).await?) }

async fn publish(zone: &ZoneClient, host: &str, addresses: &[&str]) -> Result<Publication, DnsError> {
    let publication = Publication::new(zone, OWNER, []).revised([leads(host, addresses)?]);
    zone.publish(publication, Duration::from_mins(1), async |_: &Publication| Ok(())).await
}

async fn announce(checkout: &Checkout, host: &str, request: fn(Announcement, HostnameRecords) -> Request<Infrastructure>, publication: Publication) -> Outcome {
    let work = Announcement { zone: ZONE.parse()?, visibility: Visibility::Public, .. };
    let records = HostnameRecords { declared: Box::new(existing("shop")?), visibility: Visibility::Public, publication, .. };
    checkout.place(&format!("operation/route:{host}"), request(work, records)).await
}

async fn interrupted(shelf: &Shelf, checkout: &Checkout) -> Outcome {
    let zone = open("shop").await?;
    let (sent, _) = zone.advance(Publication::new(&zone, OWNER, []).revised([leads(HOST, &["192.0.2.1"])?])).await?;
    assert_eq!(sent.stage, Stage::Sent, "nothing to write");
    announce(checkout, HOST, Request::open, sent.clone()).await?;
    drop(zone.advance(sent).await?);
    shelf.change(|objects| {
        objects.stock("zones/shop/dns_records/aaaa", &json!({ "name": HOST, "type": "AAAA", "content": "2001:db8::1" }));
        objects.stock("zones/shop/dns_records/api", &json!({ "name": EDITED, "type": "A", "content": "198.51.100.1" }));
    });
    Ok(())
}

async fn moving(_: &Shelf, checkout: &Checkout) -> Outcome {
    let (former, next) = (open("shop").await?, open("next").await?);
    announce(checkout, HOST, Request::completed, publish(&former, HOST, &["192.0.2.1"]).await?).await?;
    let Publication { records, .. } = publish(&next, HOST, &["192.0.2.1"]).await?;
    let stage = ZoneMoveStage { current: Box::new(Move { records, ..Move::new(&former, &next)? }) };
    checkout.place(&format!("operation/{ZONE}"), Request::open(ZoneMove { former: existing("shop")?, next: existing("next")? }, stage)).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::address("content", json!("198.51.100.1"), "api.example.com. A.values", json!(["192.0.2.2", "198.51.100.1"]))]
#[case::lifetime("ttl", json!(60), "api.example.com. A.ttl", json!({ "192.0.2.1": 60, "192.0.2.2": 300 }))]
fn a_review_shows_which_record_of_a_name_somebody_edited(#[case] edited: &str, #[case] value: Value, #[case] field: &str, #[case] shown: Value) -> Outcome {
    moved(&["shop"], async |shelf, checkout| {
        let zone = open("shop").await?;
        for (host, addresses) in [(HOST, &["192.0.2.1"][..]), (EDITED, &["192.0.2.1", "192.0.2.2"][..])] {
            announce(&checkout, host, Request::completed, publish(&zone, host, addresses).await?).await?;
        }
        let editing = |objects: &mut Objects| {
            let row = objects.rows("zones/shop/dns_records").find(|(_, row)| row["name"] == EDITED && row["content"] == "192.0.2.1").map(|(path, _)| path.clone())?;
            objects.edit(&row, &json!({ (edited): value })).map(drop)
        };
        shelf.change(editing).ok_or("the zone has no record for the name")?;

        let report = checkout.drift().await?;
        let fields = report.differences.iter().flat_map(|(address, fields)| fields.iter().map(move |field| (address, field)));
        let drifted = fields.filter(|(_, field)| field.is_drifted()).map(|(address, Field { name, observed, .. })| (address, name.as_str(), observed));
        assert_eq!(drifted.collect::<Vec<_>>(), [(&format!("route:{EDITED}").parse::<Address>()?, field, &Reading::Value(shown))], "{report}");
        Ok(())
    })
}

#[rstest]
#[case::whose_first_publication_was_cut(&["shop"], interrupted, &["zones/shop/dns_records/aaaa", "zones/shop/dns_records/api"])]
#[case::while_its_zone_moves(&["next", "shop"], moving, &[])]
fn a_withdrawn_name_goes_from_each_copy_of_its_zone_and_leaves_the_records_of_others_and_no_move(
    #[case] zones: &'static [&'static str],
    #[case] record: impl AsyncFn(&Shelf, &Checkout) -> Outcome,
    #[case] others: &[&str],
) -> Outcome {
    moved(zones, async |shelf, checkout| {
        let rows_of = |zone: &&str| shelf.change(|objects| objects.rows(&format!("zones/{zone}/dns_records")).map(|(path, _)| path.clone()).collect::<Vec<_>>());
        let rows = || zones.iter().flat_map(rows_of).collect::<Vec<_>>();
        record(shelf, &checkout).await?;
        assert_eq!(rows().len(), zones.len() + others.len(), "each copy answers for the name before it goes");

        let route = Target::from(format!("route:{HOST}").parse::<Address>()?);
        let planned = checkout.removal(naming(&[])?).await?.removals.into_iter().map(|removal| (removal.target, removal.effect));
        assert_eq!(planned.collect::<Vec<_>>(), [(route.clone(), Effect::Records(BTreeSet::from([leads(HOST, &["192.0.2.1"])?])))]);
        let withdrawn = checkout.remove(naming(&[])?).await?.outcomes.into_iter().map(|outcome| (outcome.target, outcome.settlement));
        assert_eq!(withdrawn.collect::<Vec<_>>(), [(route, Settlement::Removed)]);
        assert_eq!(rows(), others);
        let is_moving = checkout.state().await?.operations.keys().any(|subject| subject.kind() == Kind::Zone);
        assert_eq!((checkout.removal(naming(&[])?).await?.removals.len(), is_moving), (0, false), "the name is gone, and with it the move of a zone that has no other");
        Ok(())
    })
}

#[test]
fn a_rule_of_others_that_leads_a_name_of_ours_elsewhere_shows_at_the_tunnel() -> Outcome {
    const OFFICE: &str = "accounts/023e105f4ecef8ad9ca31a8372d0c353/cfd_tunnel/office";
    const ELSEWHERE: &str = "http://10.0.0.9:80";
    let account = Shelf::cloudflare(|objects| {
        let rules = ["shop.example.com", "team.example.com"].map(|host| json!({ "hostname": host, "service": ELSEWHERE }));
        objects.stock("zones/shop", &json!({ "name": "example.com" }));
        objects.stock(OFFICE, &json!({ "name": "office" }));
        objects.stock(&format!("{OFFICE}/configurations"), &json!({ "config": { "ingress": [rules[0], rules[1], { "service": "http_status:404" }] } }));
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
        let fields = report.differences.get(&tunnel).into_iter().flatten();
        let rules = fields.filter_map(|field| Some((field.name.strip_prefix("routes.")?, &field.observed))).collect::<BTreeMap<_, _>>();
        assert_eq!(rules, BTreeMap::from([("*", &Reading::Absent), ("shop.example.com", &Reading::Value(json!(ELSEWHERE)))]), "{report}");
        Ok(())
    })
}
