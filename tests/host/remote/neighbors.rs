use core::{assert_matches, error::Error, mem::DropGuard, num::NonZero};

use futures::future::join;
use secrecy::ExposeSecret;
use serde_json::json;
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, ResourceOptions};
use zirbana::volume::Volume;
use zirbana_accounts::{Identity, Location, NativeScope, Provider, Recorded};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::ownership::project;
use zirbana_deployment::record::{Backing, MountedDisk};
use zirbana_deployment::state::Snapshot;
use zirbana_docker::projects::Observation;
use zirbana_machine::commands::Privilege;
use zirbana_machine::mounts::{Format, Mount};
use zirbana_ssh_tests::Container;

use crate::support::endpoint::local_docker;
use crate::support::machine::{Machine, WITHIN, answering, app, unrouted, with};
use crate::support::{own_project, unique};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_app_whose_schema_is_refused_holds_back_nothing_of_its_neighbor_on_the_same_server() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("neighbor").await?;
    let blog = app("blog", &json!({ "db": { "postgres": { "structure": "./sql" } } }), &json!({ "serve": unrouted("blog") }));
    let web = app("web", &json!({ "db": { "postgres": {} } }), &json!({ "serve": answering("web") }));
    let shared = json!([{ "service": "postgres", "id": "instance:shared", "serves": ["app:web", "app:blog"] }]);
    machine.define(&json!([blog, web]), &with(machine.routed("app:web/process:serve"), &json!({ "instances": shared })))?;
    let schema = machine.author.path().join("sql");
    fs_err::create_dir(&schema)?;
    let neighbor = async || -> Result<_, Box<dyn Error>> { Ok(machine.running().await?.into_iter().filter(|(name, _)| name.starts_with("app.web.")).collect::<Vec<_>>()) };

    fs_err::write(schema.join("posts.sql"), "create table posts (id missing_type);")?;
    let refused = machine.apply().await?;
    assert!(refused.failures.iter().any(|failure| failure.contains("app:blog/database:db")), "{refused:?}");
    assert_eq!((refused.released, machine.served("example.org").await?.as_str()), (["web".to_owned()].into(), "web"));
    let released = neighbor().await?;

    fs_err::write(schema.join("posts.sql"), "create table posts (id int);")?;
    machine.converge().await?;
    assert_eq!(neighbor().await?, released, "the repair of one app replaces nothing of the other");
    Ok(())
}

#[tokio::test]
async fn a_renamed_volume_and_its_namesake_recover_from_the_disk_alone_after_reattachment() -> Result<(), Box<dyn Error>> {
    let shared = TempDir::new_in("/var/tmp")?;
    let root = shared.path().to_str().ok_or("Docker needs a UTF-8 bind path")?;
    let [source, target] = ["source", "target"].map(|name| format!("{root}/{name}"));
    fs_err::create_dir(&source)?;
    fs_err::create_dir(&target)?;
    let (container, client) = Container::sharing_mounts(root).await?;
    let machine = zirbana_machine::Machine::from(client);
    Format::Ext4.install(&machine, WITHIN).await?;
    let release = |directory: TempDir| fs_err::remove_dir(&source).and(fs_err::remove_dir(&target)).and(fs_err::remove_dir(directory.keep()));
    let mut unmount = DropGuard::new((shared, source.as_str()), |(shared, path)| {
        drop(container.exec(&["umount", "--lazy", path]));
        drop(release(shared));
    });
    let uuid = container.mount_ext4("/disk", &source)?.parse()?;
    let mount = Mount { path: source.as_str().into(), uuid, format: Format::Ext4 };
    let disk = Recorded {
        identity: Identity { id: unique("disk"), immutable: Uuid::new_v4().to_string() },
        owner: Some(uuid),
        account: None,
        scope: Some(NativeScope { provider: Provider::Incus.to_string(), location: Location::default() }),
    };
    let attached = MountedDisk { machine: &machine, disk: &disk, mount: &mount };
    let docker = local_docker().await?;
    let project = project(&Name::try_new(unique("reattach"))?, &literal!(Name, "production"));
    own_project(&docker, &project.name)?;
    let observe = async || docker.observe_project(&project, NonZero::<usize>::MIN).await.map_err(DeploymentError::from);
    let open = async |host: MountedDisk<'_>, volume: &Volume, observed: &Observation| host.open_volume(&Snapshot::default(), &project, &docker, observed, volume, Uuid::new_v4()).await;

    let files = Volume { id: "volume:files".parse()?, disk: Some("disk:data".parse()?), on: (), .. };
    let archive = Volume { id: "volume:archive".parse()?, ..files.clone() };
    let original = Address::from(&files.id);
    let rename = Volume { options: ResourceOptions { aliases: vec![original.clone()], .. }, ..archive.clone() };
    let first = open(attached, &files, &observe().await?).await?;
    let directory = first.backing.ok_or("the original volume has no disk directory")?.directory;
    let before = Uuid::new_v4();
    machine.write(&mount.path.join(directory.as_ref()).join("entry"), before.as_bytes(), 0o600, Privilege::Root).await?;
    let renamed = open(attached, &rename, &observe().await?).await?;
    let held = renamed.backing.ok_or("the renamed volume has no disk directory")?;
    assert_eq!((&renamed.volume, &held.directory, &held.owner, held.archive.as_ref()), (&first.volume, &directory, &archive.id, Some(&files.id)), "the rename preserves storage and archive identity");
    let second = open(attached, &files, &observe().await?).await?;
    let neighbor = second.backing.ok_or("the new volume has no disk directory")?;
    assert_ne!(neighbor.directory, held.directory, "the former name needs separate storage");
    let after = Uuid::new_v4();
    machine.write(&mount.path.join(neighbor.directory.as_ref()).join("entry"), after.as_bytes(), 0o600, Privilege::Root).await?;

    let (remove_first, remove_second) = join(docker.remove_volume(&first.volume), docker.remove_volume(&second.volume)).await;
    remove_first.and(remove_second)?;
    container.exec(&["umount", &source])?;
    unmount.1 = &target;
    container.exec(&["mount", "-o", "loop", "/disk", &target])?;
    let destination = Mount { path: target.as_str().into(), ..mount };
    let adopted = Recorded { owner: Some(Uuid::new_v4()), ..disk };
    let moved = MountedDisk { machine: &machine, disk: &adopted, mount: &destination };
    let replacement = Recorded { identity: Identity { immutable: Uuid::new_v4().to_string(), ..adopted.identity.clone() }, ..adopted.clone() };
    let refused = open(MountedDisk { disk: &replacement, ..moved }, &files, &observe().await?).await;
    assert_matches!(refused, Err(DeploymentError::Resource { address, .. }) if *address == original, "a different disk with the same filesystem UUID must not inherit ownership");
    let observed = observe().await?;
    assert_matches!((observed.volumes_complete, observed.volumes.as_slice()), (true, []), "the refused disk must leave both Docker mounts absent");

    let recover = async |volume: &Volume, inventory: &Observation| -> Result<_, Box<dyn Error>> {
        let recovered = open(moved, volume, inventory).await?;
        let backing = recovered.backing.ok_or("the recovered volume has no disk directory")?;
        let entry = docker.read_volume_file(&project, &recovered.volume, "entry").await?.ok_or("the mounted entry is absent")?;
        Ok((recovered.volume, backing, Uuid::from_slice(entry.expose_secret())?))
    };
    let namesake = (second.volume, Backing { owner: files.id.clone(), archive: None, ..neighbor }, after);
    assert_eq!(recover(&files, &observed).await?, namesake, "the reused name must remain outside archive coverage before the original owner recovers");
    let archived = (first.volume, held, before);
    assert_eq!(recover(&archive, &observed).await?, archived, "the renamed volume must keep the original directory and archive");

    let another = Volume { id: "volume:another".parse()?, ..files };
    let rename_again = Volume { options: rename.options, ..another.clone() };
    let (native, backing, payload) = namesake;
    let expected = (native, Backing { owner: another.id.clone(), archive: Some(another.id.clone()), ..backing }, payload);
    let standing = observe().await?;
    assert_eq!(recover(&rename_again, &standing).await?, expected, "the second rename cannot claim the first volume's archives");
    assert_eq!(recover(&another, &standing).await?, expected, "the second owner must keep its directory and archive after the alias is removed");
    container.exec(&["umount", &target])?;
    release(DropGuard::dismiss(unmount).0)?;
    Ok(())
}
