use core::{assert_matches, error::Error, mem::DropGuard, num::NonZero, time::Duration};
use std::path::Path;

use bollard::models::{ContainerCreateBody, HostConfig};
use futures::future::join;
use secrecy::ExposeSecret;
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, ResourceOptions};
use zirbana::volume::{Storage, Volume};
use zirbana_accounts::{Identity, Location, NativeScope, ObjectReference, Provider};
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::containers::volumes::Declaration;
use zirbana_deployment::host::ownership::{self, NAMESPACE};
use zirbana_deployment::host::paths::EngineHome;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::volumes::NamedVolume;
use zirbana_deployment::state::work::storage;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::temporary::{self, IMAGES};
use zirbana_docker::{Docker, Host, Label, ProjectClient, projects::Observation};
use zirbana_docker_tests::{Object, engine_socket, own};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_placement::candidates::Assignment;
use zirbana_ssh_tests::Container;
use zirbana_volumes::mounts::{DiskFilesystem, Format, Mount, Source};

use crate::environments::settled;

// --- [MODULES] -------------------------------------------------------------------------

mod administrators;

// --- [FIXTURES] ------------------------------------------------------------------------

fn project(name: &str) -> Outcome<ProjectClient> {
    let project = ownership::project(&Name::try_new(format!("{name}-{:012x}", Uuid::new_v4().as_u128() >> 80))?, &literal!(Name, "production"));
    own(None, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project.name)])?;
    Ok(Docker::connect(Host::socket(engine_socket()?))?.project(&project, NonZero::<usize>::MIN))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_renamed_volume_and_its_namesake_recover_from_the_disk_alone_after_reattachment() -> Outcome {
    let shared = TempDir::new_in("/var/tmp")?;
    let root = shared.path().to_str().ok_or("Docker needs a UTF-8 bind path")?;
    let [source, target] = ["source", "target"].map(|name| format!("{root}/{name}"));
    fs_err::create_dir(&source)?;
    fs_err::create_dir(&target)?;
    let (container, client) = Container::sharing_mounts(root).await?;
    let machine = Machine::from(client);
    machine.ensure_program("mkfs.ext4", "e2fsprogs", Duration::from_mins(2)).await?;
    let release = |directory: TempDir| fs_err::remove_dir(&source).and(fs_err::remove_dir(&target)).and(fs_err::remove_dir(directory.keep()));
    let mut unmount = DropGuard::new((shared, source.as_str()), |(shared, path)| {
        drop(container.exec(&["umount", "--lazy", path]));
        drop(release(shared));
    });
    let uuid = container.mount_disk(&["mkfs.ext4", "-q", "-F"], &source)?.parse()?;
    let mount = Mount { path: source.as_str().into(), source: Source::Device(DiskFilesystem { uuid, format: Format::Ext4 }) };
    let disk = ObjectReference {
        kind: "disk".into(),
        identity: Identity { id: "disk".to_owned(), immutable: Uuid::new_v4().to_string() },
        owner: Some(uuid),
        account: None,
        scope: Some(NativeScope { provider: Provider::Incus.name(), location: Location::default() }),
    };
    let (docker, on) = (project("reattach")?, literal!(Id<Machine>, "web"));
    let observe = async || docker.observe().await.map_err(DeploymentError::from);
    let open = async |state: &Snapshot, (disk, mount): (&ObjectReference, &Mount), declared: &Volume, observed: &Observation| {
        let declaration = Declaration { docker: &docker, observed, volume: declared, request: Uuid::new_v4(), on: Some(&on), machine: &machine, home: EngineHome::System };
        declaration.open(state, Some((disk, mount))).await
    };
    let entry = async |volume: &NamedVolume| {
        let source = volume.source();
        let held = docker.volume(&source.volume).await?.ok_or("the Docker volume is absent")?;
        Ok::<_, Box<dyn Error>>(Path::new(held.options.get("device").ok_or("the Docker volume mounts no directory")?).join(source.subpath.unwrap_or_default()).join("entry"))
    };

    let files = Volume { id: literal!(Id<Volume>, "files"), storage: Some(Storage::Disk(literal!(Id<Disk>, "data"))), on: (), .. };
    let archive = Volume { id: literal!(Id<Volume>, "archive"), ..files.clone() };
    let original = Address::from(&files.id);
    let rename = Volume { options: ResourceOptions { aliases: vec![original.clone().into()], .. }, ..archive.clone() };
    let unknown = Snapshot::default();
    let first = open(&unknown, (&disk, &mount), &files, &observe().await?).await?;
    let before = Uuid::new_v4();
    machine.root().place([(entry(&first).await?, Content::file(before.as_bytes(), 0o600))]).await?;
    let renamed = open(&unknown, (&disk, &mount), &rename, &observe().await?).await?;
    assert_eq!(renamed, NamedVolume { archive: Some((&files.id).into()), ..first.clone() }, "the rename preserves storage and archive identity");
    let second = open(&unknown, (&disk, &mount), &files, &observe().await?).await?;
    assert_ne!(second.place, first.place, "the former name needs separate storage");
    let after = Uuid::new_v4();
    machine.root().place([(entry(&second).await?, Content::file(after.as_bytes(), 0o600))]).await?;

    let (remove_first, remove_second) = join(docker.remove_volume(&first.volume), docker.remove_volume(&second.volume)).await;
    remove_first.and(remove_second)?;
    container.exec(&["umount", &source])?;
    unmount.1 = &target;
    container.exec(&["mount", "-o", "loop", "/disk", &target])?;
    let destination = Mount { path: target.as_str().into(), ..mount };
    let adopted = ObjectReference { owner: Some(Uuid::new_v4()), ..disk };
    let replacement = ObjectReference { identity: Identity { immutable: Uuid::new_v4().to_string(), ..adopted.identity.clone() }, ..adopted.clone() };
    let refused = open(&unknown, (&replacement, &destination), &files, &observe().await?).await;
    assert_matches!(refused, Err(DeploymentError::Resource { address, .. }) if *address == original, "a different disk with the same filesystem UUID must not inherit ownership");
    let observed = observe().await?;
    assert_matches!((observed.volumes_complete, observed.volumes.as_slice()), (true, []), "the refused disk must leave both Docker mounts absent");

    let recover = async |volume: &Volume, inventory: &Observation| -> Outcome<_> {
        let recovered = open(&unknown, (&adopted, &destination), volume, inventory).await?;
        let source = recovered.source();
        let entry = docker.read_volume_file(&source.volume, source.subpath.as_deref(), "entry").await?.ok_or("the mounted entry is absent")?;
        Ok((recovered, Uuid::from_slice(entry.expose_secret())?))
    };
    assert_eq!(recover(&files, &observed).await?, (second.clone(), after), "the reused name must remain outside archive coverage before the original owner recovers");
    assert_eq!(recover(&archive, &observed).await?, (renamed, before), "the renamed volume must keep the original directory and archive");

    let another = Volume { id: literal!(Id<Volume>, "another"), ..files.clone() };
    let rename_again = Volume { options: rename.options, ..another.clone() };
    let expected = (NamedVolume { archive: Some((&another.id).into()), ..second }, after);
    let standing = observe().await?;
    assert_eq!(recover(&rename_again, &standing).await?, expected, "the second rename cannot claim the first volume's archives");
    assert_eq!(recover(&another, &standing).await?, expected, "the second owner must keep its directory and archive after the alias is removed");

    let unarchived = open(&unknown, (&adopted, &destination), &files, &observe().await?).await?;
    let notes = Volume { id: literal!(Id<Volume>, "notes"), ..files };
    let mut state = Snapshot::default();
    state.volumes.named.insert(notes.id.clone(), unarchived.clone());
    let kept = NamedVolume { archive: Some((&notes.id).into()), ..unarchived };
    let reopened = open(&state, (&adopted, &destination), &notes, &observe().await?).await?;
    assert_eq!(reopened, kept, "a volume without archives keeps its files when its alias goes before the disk learns its new name");

    let owned = Volume { owner: Some("1000:1001".parse()?), mode: Some("0770".parse()?), ..notes };
    open(&state, (&adopted, &destination), &owned, &observe().await?).await?;
    let page = entry(&reopened).await?;
    let root = page.parent().ok_or("the entry stands in no folder")?;
    let permissions = machine.root().exec([Path::new("stat"), Path::new("--format=%u:%g %a"), root]).await?;
    assert_eq!(permissions.trim_ascii(), b"1000:1001 770", "the root of a volume on a disk");
    container.exec(&["umount", &target])?;
    release(DropGuard::dismiss(unmount).0)?;
    Ok(())
}

#[tokio::test]
async fn the_root_of_a_volume_gets_what_it_declares_once_and_what_programs_change_stays() -> Outcome {
    let home = TempDir::new()?;
    let docker = project("owners")?;
    let open = async |state: &Snapshot, declared: &Volume| {
        let observed = docker.observe().await?;
        let declaration = Declaration { docker: &docker, observed: &observed, volume: declared, request: Uuid::new_v4(), on: None, machine: &Machine::LOCAL, home: EngineHome::User(home.path()) };
        declaration.open(state, None).await
    };
    let files = Volume { id: literal!(Id<Volume>, "files"), owner: Some("1000:1001".parse()?), mode: Some("0770".parse()?), on: (), .. };
    let mut state = Snapshot::default();
    let opened = open(&state, &files).await?;
    let image = docker.acquire(&IMAGES.curl, None).await?.id.to_string();
    let host = HostConfig { binds: Some(vec![format!("{}:/files", opened.volume)]), ..HostConfig::default() };
    let body = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
    let program = temporary::Container::start(&docker, body, None).await?;
    let run = async |script: &str| -> Outcome<String> {
        let output = program.run(["sh", "-c", script].map(str::to_owned).into(), Limits { .. }).await?;
        Ok(String::from_utf8(output.success(script)?)?)
    };
    let created = run("umask 022 && touch /files/page && stat -c '%u:%g %a' /files /files/page").await?;
    let edited = Volume { owner: Some("1002".parse()?), mode: None, ..files };
    assert_eq!(open(&state, &edited).await?, opened, "another owner needs no other volume");
    let changed = run("stat -c '%u:%g %a' /files /files/page").await?;

    let declared = storage::Volume { on: Assignment::default(), declared: edited.clone() };
    state.place(&(&edited.id).into(), settled(declared));
    state.volumes.named.insert(edited.id.clone(), opened);
    run("chown 1003:1003 /files").await?;
    open(&state, &edited).await?;
    let kept = run("stat -c '%u:%g %a' /files").await?;
    open(&state, &Volume { mode: Some("0750".parse()?), ..edited }).await?;
    let next = run("stat -c '%u:%g %a' /files").await?;
    program.close().await?;
    assert_eq!([created, changed, kept, next], ["1000:1001 770\n0:0 644\n", "1002:0 770\n0:0 644\n", "1003:1003 770\n", "1002:0 750\n"]);
    Ok(())
}
