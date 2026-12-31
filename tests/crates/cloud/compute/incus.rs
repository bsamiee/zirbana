use core::num::NonZero;
use core::time::Duration;

use reqwest::{Method, StatusCode, header::IF_MATCH};
use rstest::rstest;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::{Refusal, Supplier};
use zirbana_accounts_tests::{Cloud, Outcome, Request, Shelf, accounts, online, reply};
use zirbana_compute::disks::{self, Disk, incus::VolumeMount};
use zirbana_compute::machines::{Change, Machine, Size};

use crate::accounts::{OWNER, found, owned};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn silent() -> impl Cloud + 'static {
    let shelf = Shelf::incus(|objects| {
        objects.stock("instances", "instances/web", &json!({ "name": "web", "location": "alpha", "status_code": 112, "config": null }));
        objects.stock("members", "cluster/members/alpha", &json!({ "server_name": "alpha", "status": "Offline", "message": "No heartbeat for 3m0s" }));
    });
    shelf.answering(usize::MAX, |request| request.uri().path().contains("/instances/web").then(|| reply(StatusCode::INTERNAL_SERVER_ERROR, "{}")))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_instance_that_its_cluster_moved_is_still_the_recorded_one() -> Outcome {
    let shelf = Shelf::incus(|objects| objects.stock("instances", "instances/web", &json!({ "name": "web", "location": "alpha", "config": { "user.owning-request": OWNER } })));
    online(shelf, async |internet| {
        let project = &accounts::incus(internet)?;
        let machines: &dyn Supplier<Machine> = project;
        let web = found(machines, "web").await?;
        let recorded = machines.record(&web, Some(OWNER)).await?;
        project.client.submit(Method::PATCH, ["instances", "web"], Some(&json!({ "location": "beta" }))).await?;
        let moved = machines.require(&recorded).await?;
        assert_eq!((moved.identity, moved.location.region.as_deref()), (web.identity, Some("beta")), "an evacuation moves an instance and makes no other of it");
        Ok(())
    })
}

#[test]
fn a_change_of_an_instance_keeps_what_somebody_edited_meanwhile() -> Outcome {
    let shelf = Shelf::incus(|objects| objects.stock("instances", "instances/web", &json!({ "name": "web", "config": { "user.owning-request": OWNER } })));
    let edited = shelf.preceded(1, |request| {
        let edit = Request::builder().method(Method::PATCH).uri(request.uri().clone()).body(json!({ "description": "theirs" }).to_string().into());
        edit.ok().filter(|_| request.headers().contains_key(IF_MATCH))
    });
    online(edited, async |internet| {
        let machines: &dyn Supplier<Machine> = &accounts::incus(internet)?;
        let (web, size) = (owned(&found(machines, "web").await?), Size::Limits { cpus: NonZero::new(2), memory_bytes: None });
        let resize = async || machines.settle(&web, &Change::Resize(&size), Uuid::new_v4(), Duration::from_mins(5)).await;
        let resized = match resize().await {
            Err(_) => resize().await,
            settled => settled,
        }?;
        assert_eq!((resized.observed.hardware.vcpus, resized.name.as_deref()), (Some(2), Some("theirs")), "a stale write takes the edit back");
        Ok(())
    })
}

#[rstest]
#[case::short_label("data", &["incus_data"])]
#[case::label_past_both_limits("archive", &["incus_7x_Rafu3Hxs-T9", "incus_7x_Rafu3Hxs-T9Xe9q8kNW4Xqua9Ky"])]
fn a_guest_finds_a_volume_by_the_serials_qemu_gets_for_its_device(#[case] volume: &str, #[case] serials: &[&str]) -> Outcome {
    let shelf = Shelf::incus(|objects| {
        let devices = [("data", "data"), ("volume-3f2504e04f8911d39a0c0305e82c3301", "archive")];
        let expanded = devices.map(|(label, volume)| (label.to_owned(), json!({ "type": "disk", "pool": "default", "source": volume })));
        objects.stock("instances", "instances/web", &json!({ "name": "web", "expanded_devices": Map::from_iter(expanded) }));
        devices.into_iter().for_each(|(_, volume)| objects.stock("custom", &format!("storage-pools/default/volumes/custom/{volume}"), &json!({ "name": volume, "used_by": ["/1.0/instances/web"] })));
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
        objects.stock("custom", "storage-pools/default/volumes/custom/data", &json!({ "name": "data", "config": { "size": "1GiB", "user.owning-request": OWNER } }));
        objects.stock("snapshots", "storage-pools/default/volumes/custom/data/snapshots/snap0", &json!({ "name": "snap0" }));
    });
    let used = shelf.answering(usize::MAX, |request| {
        let in_use = || reply(StatusCode::INTERNAL_SERVER_ERROR, r#"{ "type": "error", "error": "In use", "error_code": 500 }"#);
        (request.method() == Method::PUT).then(in_use)
    });
    online(used, async |internet| {
        let disks: &dyn Supplier<Disk> = &accounts::incus(internet)?;
        let data = owned(&found(disks, "default/data").await?);
        let grown = disks.change(&data, &disks::Change::Grow(const { NonZero::new(2 << 30).unwrap() }), Uuid::new_v4()).await;
        let sent = internet.written();
        let removed = disks.remove(&data, Uuid::new_v4()).await;
        let refusals = [grown, removed].map(|answer| answer.err().and_then(|error| error.refusal()));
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
        objects.stock("instances", "instances/web", &json!({ "name": "web" }));
        for (volume, content) in [("shared", "filesystem"), ("raw", "block")] {
            objects.stock("custom", &format!("storage-pools/default/volumes/custom/{volume}"), &json!({ "name": volume, "content_type": content }));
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
