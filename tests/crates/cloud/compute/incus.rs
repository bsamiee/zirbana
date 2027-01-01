use core::num::NonZero;
use std::sync::Arc;

use futures::StreamExt;
use reqwest::{Method, StatusCode, header::IF_MATCH};
use rstest::rstest;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::{Lookup, Provider, Refusal, Resource, Supplier};
use zirbana_accounts_tests::{Cloud, Outcome, Request, Shelf, accounts, bought, keeps_the_contract, online, reply};
use zirbana_compute::disks::{self, Disk, Image, ImageRequest, incus::VolumeMount};
use zirbana_compute::machines::incus::Launch;
use zirbana_compute::machines::incus::snapshots::{InstanceSnapshot, SnapshotRequest};
use zirbana_compute::machines::{Change, Machine, MachineOrder, Size};

use crate::accounts::{OWNER, found, order, owned, request};
use crate::suppliers::{Sold, sold};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn listed<T: Resource>(supplier: &dyn Supplier<T>) -> Vec<Option<String>> { supplier.discover().map(|row| Some(row.ok()?.identity.id)).collect().await }

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn silent() -> impl Cloud + 'static {
    let shelf = Shelf::incus(|objects| {
        objects.stock("instances/web", &json!({ "location": "alpha", "status_code": 112, "config": null }));
        objects.stock("cluster/members/alpha", &json!({ "status": "Offline", "message": "No heartbeat for 3m0s" }));
    });
    shelf.answering(usize::MAX, |request| request.uri().path().contains("/instances/web").then(|| reply(StatusCode::INTERNAL_SERVER_ERROR, "{}")))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_listing_keeps_every_row_it_can_read_where_a_lookup_fails() -> Outcome {
    let shelf = Arc::new(Shelf::incus(|objects| {
        let data = json!({ "data": { "type": "disk", "pool": "default", "source": "data" } });
        objects.stock("instances/off", &json!({ "expanded_devices": data }));
        objects.stock("instances/web", &json!({ "status_code": 103 }));
        ["data", "logs"].into_iter().for_each(|volume| objects.stock(&format!("storage-pools/default/volumes/custom/{volume}"), &json!({})));
    }));
    online(Arc::clone(&shelf), async |internet| {
        let project = &accounts::incus(internet)?;
        let (machines, disks): (&dyn Supplier<Machine>, &dyn Supplier<Disk>) = (project, project);
        shelf.change(|objects| objects.hide("operations", StatusCode::FORBIDDEN));
        assert_eq!(listed(machines).await, [Some("web".to_owned()), None], "nobody can tell whether a stopped instance is being started");
        assert!(machines.read(Lookup::Id("off")).await.is_err(), "a lookup needs what its row lacks");
        shelf.change(|objects| objects.hide("instances", StatusCode::FORBIDDEN));
        assert_eq!(listed(disks).await, [Some("default/data".to_owned()), Some("default/logs".to_owned()), None], "nobody can tell who uses the volumes");
        assert!(disks.read(Lookup::Id("default/data")).await.is_err(), "a lookup needs what its row lacks");
        Ok(())
    })
}

#[test]
fn an_instance_that_its_cluster_moved_is_changed_beside_what_somebody_edited_meanwhile() -> Outcome {
    let shelf = Shelf::incus(|objects| objects.stock("instances/web", &json!({ "location": "alpha", "config": { "user.owning-request": OWNER } })));
    let moved = shelf.preceded(1, |request| {
        let edit = json!({ "location": "beta", "description": "theirs" }).to_string().into();
        Request::builder().method(Method::PATCH).uri(request.uri().clone()).body(edit).ok().filter(|_| request.headers().contains_key(IF_MATCH))
    });
    online(moved, async |internet| {
        let machines: &dyn Supplier<Machine> = &accounts::incus(internet)?;
        let web = machines.record(&found(machines, "web").await?, Some(OWNER)).await?;
        let size = Size::Limits { cpus: NonZero::new(2), memory_bytes: None };
        let resize = async || machines.change(&web, &Change::Resize(&size), Uuid::new_v4(), machines.limits().step).await;
        let resized = match resize().await {
            Err(_) => resize().await,
            settled => settled,
        }?;
        let told = (resized.observed.hardware.vcpus, resized.name.as_deref(), resized.location.region.as_deref());
        assert_eq!(told, (Some(2), Some("theirs"), Some("beta")), "a stale write takes the edit back, and an evacuation makes no other instance");
        Ok(())
    })
}

#[rstest]
#[case::on_the_network_of_the_profile(None)]
#[case::on_a_network_the_order_names(Some("incusbr0"))]
fn a_machine_that_forwards_takes_no_profile_that_filters_its_addresses(#[case] network: Option<&'static str>) -> Outcome {
    let shelf = Shelf::incus(|objects| {
        objects.publish("profiles", &json!({ "devices": { "eth0": { "type": "nic", "network": "incusbr0", "security.ipv4_filtering": "true" } } }));
        objects.stock("images/debian", &json!({}));
    });
    online(shelf, async |internet| {
        let machines: &dyn Supplier<Machine> = &accounts::incus(internet)?;
        let create = async |ip_forwarding: bool| {
            let launch = Launch { image: "debian".to_owned(), network: network.map(str::to_owned), ip_forwarding, .. };
            let order = MachineOrder { size: Size::Limits { cpus: None, memory_bytes: None }, ..order("", launch) };
            machines.create(request(&order), OWNER).await
        };
        let refused = create(true).await.err().and_then(|error| error.refusal());
        assert!(matches!(refused, Some(Refusal::State(_))) && internet.written() == 0, "{refused:?}");
        create(false).await?;
        Ok(())
    })
}

#[test]
fn a_snapshot_of_a_whole_instance_and_the_image_of_it_keep_the_contract() -> Outcome {
    let Sold { shelf, order, .. } = sold(Provider::Incus);
    online(shelf, async |internet| {
        let project = &accounts::incus(internet)?;
        let machine = async || bought::<Machine>(project, request(&order), Uuid::new_v4()).await;
        keeps_the_contract::<InstanceSnapshot, _>(internet, project, &machine, |machine| SnapshotRequest { machine, stateful: false, expires_at: None }).await?;
        let snapshot = async || {
            let machine = machine().await?;
            let request = SnapshotRequest { machine: &machine, stateful: false, expires_at: None };
            let snapshot = bought::<InstanceSnapshot>(project, request, Uuid::new_v4()).await?;
            Outcome::Ok((machine, snapshot))
        };
        keeps_the_contract::<Image, _>(internet, project, snapshot, |(machine, snapshot)| ImageRequest { machine, snapshot: snapshot.name.as_deref() }).await
    })
}

#[rstest]
#[case::short_label("data", &["incus_data"])]
#[case::label_past_both_limits("archive", &["incus_7x_Rafu3Hxs-T9", "incus_7x_Rafu3Hxs-T9Xe9q8kNW4Xqua9Ky"])]
fn a_guest_finds_a_volume_by_the_serials_qemu_gets_for_its_device(#[case] volume: &str, #[case] serials: &[&str]) -> Outcome {
    let shelf = Shelf::incus(|objects| {
        let devices = [("data", "data"), ("volume-3f2504e04f8911d39a0c0305e82c3301", "archive")];
        let expanded = devices.map(|(label, volume)| (label.to_owned(), json!({ "type": "disk", "pool": "default", "source": volume })));
        objects.stock("instances/web", &json!({ "expanded_devices": Map::from_iter(expanded) }));
        devices.into_iter().for_each(|(_, volume)| objects.stock(&format!("storage-pools/default/volumes/custom/{volume}"), &json!({})));
    });
    online(shelf, async |internet| {
        let disk = found::<Disk>(&accounts::incus(internet)?, &format!("default/{volume}")).await?;
        let attached = disk.observed.attached.into_iter().map(|attachment| (attachment.machine, attachment.device.map(|device| device.serials))).collect::<Vec<_>>();
        assert_eq!(attached, [("web".to_owned(), Some(serials.iter().map(|serial| (*serial).to_owned()).collect()))]);
        Ok(())
    })
}

#[test]
fn a_volume_keeps_its_snapshots_and_the_size_a_running_instance_uses() -> Outcome {
    let shelf = Shelf::incus(|objects| {
        objects.stock("storage-pools/default/volumes/custom/data", &json!({ "config": { "size": "1GiB", "user.owning-request": OWNER } }));
        objects.stock("storage-pools/default/volumes/custom/data/snapshots/snap0", &json!({}));
    });
    let used = shelf.answering(usize::MAX, |request| {
        let in_use = || reply(StatusCode::INTERNAL_SERVER_ERROR, r#"{ "type": "error", "error": "In use", "error_code": 500 }"#);
        (request.method() == Method::PUT).then(in_use)
    });
    online(used, async |internet| {
        let disks: &dyn Supplier<Disk> = &accounts::incus(internet)?;
        let data = owned(&found(disks, "default/data").await?);
        let within = disks.limits().step;
        let grown = disks.change(&data, &disks::Change::Grow(const { NonZero::new(2 << 30).unwrap() }), Uuid::new_v4(), within).await;
        let sent = internet.written();
        let removed = disks.remove(&data, Uuid::new_v4(), within).await;
        let refusals = [grown.map(drop), removed.map(drop)].map(|answer| answer.err().and_then(|error| error.refusal()));
        assert!(matches!(refusals, [Some(Refusal::State(_)), Some(Refusal::State(_))]), "{refusals:?}");
        assert_eq!((sent, internet.written()), (1, 0), "Incus alone knows that the volume is in use, and its removal would take the snapshots along");
        Ok(())
    })
}

#[rstest]
#[case::filesystem_at_a_path("shared", "/srv/data", true)]
#[case::filesystem_over_the_root("shared", "/", false)]
#[case::filesystem_at_a_relative_path("shared", "srv/data", false)]
#[case::block_device("raw", "/srv/data", false)]
fn a_guest_mounts_a_filesystem_volume_below_its_root(#[case] volume: &str, #[case] path: &str, #[case] is_mounted: bool) -> Outcome {
    let shelf = Shelf::incus(|objects| {
        objects.stock("instances/web", &json!({}));
        for (volume, content) in [("shared", "filesystem"), ("raw", "block")] {
            objects.stock(&format!("storage-pools/default/volumes/custom/{volume}"), &json!({ "content_type": content }));
        }
    });
    online(shelf, async |internet| {
        let project = &accounts::incus(internet)?;
        let (machine, disk) = (found::<Machine>(project, "web").await?, found::<Disk>(project, &format!("default/{volume}")).await?);
        let mounted = disks::incus::mount(project, &disk, &machine, VolumeMount { device: "data", path, read_only: true }).await;
        let device = project.client.find::<Value>(["instances", "web"]).await?.and_then(|instance| instance.pointer("/devices/data").cloned());
        let want = is_mounted.then(|| json!({ "type": "disk", "pool": "default", "source": volume, "path": path, "readonly": "true" }));
        assert_eq!((mounted.is_ok(), device), (is_mounted, want), "{mounted:?}");
        Ok(())
    })
}
