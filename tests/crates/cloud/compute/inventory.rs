#![feature(default_field_values)]

use core::error::Error;
use core::future::ready;
use core::num::NonZero;

use axum::Router;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use reqwest::Url;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{Declaration, Holder, Provider, Recorded, Records, Refusal, Resource, Standing, Survey, http};
use zirbana_compute::disks::Attachment;
use zirbana_compute::inventory::{Compute, Declared, Inventory, Placed};
use zirbana_compute::machines::{Change, Size};

// --- [VALUES] --------------------------------------------------------------------------

const GIBIBYTE: u64 = 1 << 30;

// --- [FIXTURES] ------------------------------------------------------------------------

fn droplet(id: u32, region: &str, tags: &[String]) -> Value {
    json!({
        "id": id, "name": format!("web-{id}"), "status": "active", "region": { "slug": region }, "size_slug": "s-1vcpu-1gb", "size": {}, "vcpus": 1, "memory": 1024,
        "networks": { "v4": [{ "type": "public", "ip_address": "203.0.113.7" }] }, "volume_ids": [], "tags": tags,
    })
}

fn volume(id: &str, droplets: &[u32], tags: &[String]) -> Value { json!({ "id": id, "name": id, "size_gigabytes": 10, "region": { "slug": "fra1" }, "droplet_ids": droplets, "tags": tags }) }

fn mark(owner: impl core::fmt::Display) -> Vec<String> { vec![format!("owning-request:{owner}")] }

async fn team(answer: impl Fn(&str, bool) -> Option<Value> + Clone + Send + Sync + 'static) -> Result<Team, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = Url::parse(&format!("http://{}/v2/", listener.local_addr()?))?;
    let respond = move |uri: Uri| {
        let found = answer(uri.path().trim_start_matches("/v2/"), uri.query().is_some_and(|query| query.contains("type=gpus")));
        ready(found.map_or_else(|| Response::into_response(StatusCode::NOT_FOUND.into_response()), |body| body.to_string().into_response()))
    };
    drop(tokio::spawn(axum::serve(listener, Router::new().fallback(respond)).into_future()));
    Ok(Team::new(Client::from(http::Client::new(Provider::Digitalocean, reqwest::Client::new(), address)?), Some("fra1".to_owned())))
}

fn holder<'survey, T>(survey: &'survey Survey<T>, id: &str) -> Option<&'survey Holder> { survey.resources.iter().find(|held| held.found.identity.id == id).map(|held| &held.holder) }

fn declared<T>(survey: &Survey<T>, id: &str) -> Vec<(&'static str, Standing)> { survey.resources.iter().find(|held| held.found.identity.id == id).map_or_default(|held| held.declared.clone()) }

fn assert_manages<T: Resource + serde::Serialize>(survey: &Survey<T>) -> Result<(), Box<dyn Error>> {
    let observed = serde_json::to_value(&survey.resources.first().ok_or("nothing was surveyed")?.found.observed)?;
    assert!(!T::MANAGED.is_empty() && T::MANAGED.iter().all(|field| observed.get(field).is_some()), "{:?} of {observed}", T::MANAGED);
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_inventory_names_who_holds_each_resource_and_what_a_declaration_meets() -> Result<(), Box<dyn Error>> {
    let (own, sent, stranger) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let account = team(move |path, is_gpu| {
        let droplets = [droplet(1, "fra1", &mark(own)), droplet(2, "fra1", &mark(stranger)), droplet(3, "fra1", &[]), droplet(4, "nyc3", &[])];
        let volumes = [volume("data", &[2], &[]), volume("logs", &[], &mark("payments")), volume("new", &[], &mark(sent))];
        let address = json!({ "ip": "198.51.100.4", "region_slug": "fra1", "project_id": "p", "droplet": null });
        match path {
            "droplets" if is_gpu => Some(json!({ "droplets": [], "links": {}, "meta": { "total": 0 } })),
            "droplets" => Some(json!({ "droplets": droplets, "links": {}, "meta": { "total": 4 } })),
            "droplets/3" => Some(json!({ "droplet": droplets.get(2) })),
            "volumes" => Some(json!({ "volumes": volumes, "links": {}, "meta": { "total": 3 } })),
            "volumes/data" => Some(json!({ "volume": volumes.first() })),
            "volumes/logs" => Some(json!({ "volume": volumes.get(1) })),
            "snapshots" => Some(json!({ "snapshots": [], "links": {}, "meta": { "total": 0 } })),
            "reserved_ips" => Some(json!({ "reserved_ips": [address], "links": {}, "meta": { "total": 1 } })),
            "reserved_ipv6" => Some(json!({ "reserved_ipv6s": [], "links": {}, "meta": { "total": 0 } })),
            _ => None,
        }
    });
    let account = account.await?;
    let compute: &dyn Compute = &account;
    let (size, web) = (Size::Named("s-2vcpu-2gb".to_owned()), Attachment { machine: "3".to_owned(), interface: None });
    let wanted = Declared {
        machines: vec![Declaration { id: "3", changes: vec![Change::Resize(&size)] }],
        disks: vec![(Placed { id: "data", attachment: Some(&web) }, NonZero::new(GIBIBYTE)), (Placed { id: "logs", .. }, NonZero::new(20 * GIBIBYTE)), (Placed { id: "gone", .. }, None)],
        ..Declared::default()
    };
    let records = Records { objects: vec![Recorded { identity: zirbana_accounts::Identity { id: "1".to_owned(), immutable: "1".to_owned() }, owner: Some(own) }], requests: [sent].into() };
    let inventory = compute.survey(&records, &wanted).await;
    let report = inventory.to_string();
    let Inventory { machines, disks, addresses, .. } = &inventory;
    let (disks, addresses) = (disks.as_ref().ok_or("no disks")?, addresses.as_ref().ok_or("no addresses")?);

    let holders = ["1", "2", "3", "4"].map(|id| holder(machines, id));
    assert_eq!(holders, [Some(&Holder::Project), Some(&Holder::Another(stranger)), Some(&Holder::Nobody), None], "a machine of another region is outside the location");
    assert_eq!(["data", "logs", "new"].map(|id| holder(disks, id)), [Some(&Holder::Nobody), Some(&Holder::Other("payments".to_owned())), Some(&Holder::Project)]);
    assert_eq!(holder(addresses, "198.51.100.4"), Some(&Holder::Unrecorded));

    assert_eq!(declared(machines, "3"), [("owner", Standing::Differs), ("size", Standing::Refused(Refusal::State("it changes size while stopped")))]);
    let shrink = Standing::Refused(Refusal::Unsupported("a disk cannot shrink"));
    let elsewhere = Standing::Refused(Refusal::State("it is attached to another machine or interface"));
    assert_eq!(declared(disks, "data"), [("owner", Standing::Differs), ("bytes", shrink), ("attached", elsewhere)]);
    assert_eq!(declared(disks, "logs"), [("owner", Standing::Refused(Refusal::Foreign)), ("bytes", Standing::Differs)]);
    assert_eq!((disks.absent.as_slice(), disks.failures.len(), machines.failures.len()), (&["gone".to_owned()][..], 0, 0));
    let lines =
        ["machine fields an owner manages: disks, power, size", "machine 3 (web-3) in fra1 belongs to nobody, owner changes, size conflicts: it changes size while stopped", "disk gone is absent"];
    assert!(lines.iter().all(|line| report.lines().any(|held| held == *line)), "{report}");
    assert_manages(machines)?;
    assert_manages(disks)?;
    assert_manages(addresses)
}

#[tokio::test]
async fn an_unread_kind_leaves_its_resources_unknown_and_the_others_listed() -> Result<(), Box<dyn Error>> {
    let account = team(|path, _| match path {
        "droplets" => Some(json!({ "droplets": [{ "id": 1 }], "links": {} })),
        "volumes" => Some(json!({ "volumes": [volume("data", &[], &[])], "links": {} })),
        _ => None,
    });
    let account = account.await?;
    let compute: &dyn Compute = &account;
    let web = Attachment { machine: "1".to_owned(), interface: None };
    let wanted = Declared { disks: vec![(Placed { id: "data", attachment: Some(&web) }, None)], ..Declared::default() };
    let found = compute.survey(&Records::default(), &wanted).await;
    let disks = found.disks.as_ref().ok_or("no disks")?;
    assert!(found.machines.resources.is_empty() && !found.machines.failures.is_empty() && found.machines.absent.is_empty(), "{found:?}");
    assert_eq!((holder(disks, "data"), disks.absent.len(), disks.failures.len()), (Some(&Holder::Nobody), 0, 1), "a listed volume is not absent as well, and its machine was not read");
    Ok(())
}
