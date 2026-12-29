use core::{assert_matches, error::Error, mem::DropGuard, num::NonZero, time::Duration};
use std::io;

use futures::future::join;
use secrecy::ExposeSecret;
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, ResourceOptions};
use zirbana::volume::Volume;
use zirbana_accounts::{Identity, Location, NativeScope, ObjectReference, Provider};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::containers::volumes::{self, Declaration};
use zirbana_deployment::host::ownership::{NAMESPACE, project};
use zirbana_deployment::host::paths::EngineHome;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::record::{Retained, VolumeIdentity, VolumeStorage};
use zirbana_docker::{Docker, Host, Label, projects::Observation};
use zirbana_docker_tests::{Object, engine_socket, own};
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::Content;
use zirbana_machine::mounts::{Format, Mount};
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_renamed_volume_and_its_namesake_recover_from_the_disk_alone_after_reattachment() -> Result<(), Box<dyn Error>> {
    let shared = TempDir::new_in("/var/tmp")?;
    let root = shared.path().to_str().ok_or("Docker needs a UTF-8 bind path")?;
    let [source, target] = ["source", "target"].map(|name| format!("{root}/{name}"));
    fs_err::create_dir(&source)?;
    fs_err::create_dir(&target)?;
    let (container, client) = Container::sharing_mounts(root).await?;
    let machine = Machine::from(client);
    Format::Ext4.install(&machine, Duration::from_mins(2)).await?;
    let release = |directory: TempDir| fs_err::remove_dir(&source).and(fs_err::remove_dir(&target)).and(fs_err::remove_dir(directory.keep()));
    let mut unmount = DropGuard::new((shared, source.as_str()), |(shared, path)| {
        drop(container.exec(&["umount", "--lazy", path]));
        drop(release(shared));
    });
    let uuid = container.mount_ext4("/disk", &source)?.parse()?;
    let mount = Mount { path: source.as_str().into(), uuid, format: Format::Ext4 };
    let disk = ObjectReference {
        identity: Identity { id: "disk".to_owned(), immutable: Uuid::new_v4().to_string() },
        owner: Some(uuid),
        account: None,
        scope: Some(NativeScope { provider: Provider::Incus.to_string(), location: Location::default() }),
    };
    let docker = Docker::connect(Host::socket(engine_socket()?))?;
    let project = project(&Name::try_new(format!("reattach-{:012x}", Uuid::new_v4().as_u128() >> 80))?, &literal!(Name, "production"));
    own(None, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project.name)])?;
    let observe = async || docker.observe_project(&project, NonZero::<usize>::MIN).await.map_err(DeploymentError::from);
    let open = async |mounted: (&ObjectReference, &Mount), declared: &Volume, observed: &Observation| {
        let declaration = Declaration { state: &Snapshot::default(), project: &project, docker: &docker, observed, volume: declared, request: Uuid::new_v4() };
        let host = volumes::Host { name: None, machine: &machine, home: EngineHome::System };
        let Retained { volume, storage, .. } = declaration.open(host, Some(mounted)).await?;
        match storage {
            VolumeStorage::Disk { identity, directory, .. } => Ok((volume, identity, directory)),
            other => Err(DeploymentError::from(io::Error::other(format!("volume {volume} is not on the disk: {other:?}")))),
        }
    };

    let files = Volume { id: "volume:files".parse()?, disk: Some("disk:data".parse()?), on: (), .. };
    let archive = Volume { id: "volume:archive".parse()?, ..files.clone() };
    let original = Address::from(&files.id);
    let rename = Volume { options: ResourceOptions { aliases: vec![original.clone()], .. }, ..archive.clone() };
    let (first, _, directory) = open((&disk, &mount), &files, &observe().await?).await?;
    let before = Uuid::new_v4();
    machine.place([(mount.path.join(directory.as_ref()).join("entry"), Content::file(before.as_bytes(), 0o600))], Privilege::Root).await?;
    let renamed = open((&disk, &mount), &rename, &observe().await?).await?;
    let owned = |owner: &Volume, archived: Option<&Volume>| VolumeIdentity { owner: owner.id.clone(), archive: archived.map(|volume| volume.id.clone()) };
    assert_eq!(renamed, (first.clone(), owned(&archive, Some(&files)), directory.clone()), "the rename preserves storage and archive identity");
    let (second, _, neighbor) = open((&disk, &mount), &files, &observe().await?).await?;
    assert_ne!(neighbor, directory, "the former name needs separate storage");
    let after = Uuid::new_v4();
    machine.place([(mount.path.join(neighbor.as_ref()).join("entry"), Content::file(after.as_bytes(), 0o600))], Privilege::Root).await?;

    let (remove_first, remove_second) = join(docker.remove_volume(&first), docker.remove_volume(&second)).await;
    remove_first.and(remove_second)?;
    container.exec(&["umount", &source])?;
    unmount.1 = &target;
    container.exec(&["mount", "-o", "loop", "/disk", &target])?;
    let destination = Mount { path: target.as_str().into(), ..mount };
    let adopted = ObjectReference { owner: Some(Uuid::new_v4()), ..disk };
    let replacement = ObjectReference { identity: Identity { immutable: Uuid::new_v4().to_string(), ..adopted.identity.clone() }, ..adopted.clone() };
    let refused = open((&replacement, &destination), &files, &observe().await?).await;
    assert_matches!(refused, Err(DeploymentError::Resource { address, .. }) if *address == original, "a different disk with the same filesystem UUID must not inherit ownership");
    let observed = observe().await?;
    assert_matches!((observed.volumes_complete, observed.volumes.as_slice()), (true, []), "the refused disk must leave both Docker mounts absent");

    let recover = async |volume: &Volume, inventory: &Observation| -> Result<_, Box<dyn Error>> {
        let recovered = open((&adopted, &destination), volume, inventory).await?;
        let entry = docker.read_volume_file(&project, &recovered.0, "entry").await?.ok_or("the mounted entry is absent")?;
        Ok((recovered, Uuid::from_slice(entry.expose_secret())?))
    };
    let namesake = ((second.clone(), owned(&files, None), neighbor.clone()), after);
    assert_eq!(recover(&files, &observed).await?, namesake, "the reused name must remain outside archive coverage before the original owner recovers");
    let archived = (renamed, before);
    assert_eq!(recover(&archive, &observed).await?, archived, "the renamed volume must keep the original directory and archive");

    let another = Volume { id: "volume:another".parse()?, ..files };
    let rename_again = Volume { options: rename.options, ..another.clone() };
    let expected = ((second, owned(&another, Some(&another)), neighbor), after);
    let standing = observe().await?;
    assert_eq!(recover(&rename_again, &standing).await?, expected, "the second rename cannot claim the first volume's archives");
    assert_eq!(recover(&another, &standing).await?, expected, "the second owner must keep its directory and archive after the alias is removed");
    container.exec(&["umount", &target])?;
    release(DropGuard::dismiss(unmount).0)?;
    Ok(())
}
