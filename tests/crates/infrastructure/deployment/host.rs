use core::{assert_matches, error::Error, mem::DropGuard, num::NonZero, time::Duration};
use std::io;
use std::path::Path;

use bollard::models::{ContainerCreateBody, HostConfig};
use futures::future::join;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, ResourceOptions};
use zirbana::volume::{Storage, Volume};
use zirbana_accounts::{Identity, Location, NativeScope, ObjectReference, Provider};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::containers::volumes::{self, Declaration};
use zirbana_deployment::host::ownership::{NAMESPACE, project};
use zirbana_deployment::host::paths::EngineHome;
use zirbana_deployment::state::volumes::{NamedStorage, NamedVolume};
use zirbana_deployment::state::{Snapshot, work};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::temporary::{self, IMAGES};
use zirbana_docker::{Docker, Host, Label, projects::Observation};
use zirbana_docker_tests::{Object, engine_socket, own};
use zirbana_machine::Machine;
use zirbana_machine::files::Content;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Outcome, Record, Request};
use zirbana_ssh_tests::Container;
use zirbana_volumes::mounts::{DiskFilesystem, Format, Mount, Source};
use zirbana_volumes::subpath;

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
        scope: Some(NativeScope { provider: Provider::Incus.to_string(), location: Location::default() }),
    };
    let docker = Docker::connect(Host::socket(engine_socket()?))?;
    let project = project(&Name::try_new(format!("reattach-{:012x}", Uuid::new_v4().as_u128() >> 80))?, &literal!(Name, "production"));
    own(None, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project.name)])?;
    let on = Id::parse_name("web")?;
    let observe = async || docker.observe_project(&project, NonZero::<usize>::MIN).await.map_err(DeploymentError::from);
    let open_with = async |state: &Snapshot, mounted: (&ObjectReference, &Mount), declared: &Volume, observed: &Observation| {
        let declaration = Declaration { state, project: &project, docker: &docker, observed, volume: declared, request: Uuid::new_v4() };
        let host = volumes::Host { name: Some(&on), machine: &machine, home: EngineHome::System };
        declaration.open(host, Some(mounted)).await
    };
    let open = async |mounted: (&ObjectReference, &Mount), declared: &Volume, observed: &Observation| {
        let NamedVolume { volume, archive, storage } = open_with(&Snapshot::default(), mounted, declared, observed).await?;
        match storage {
            NamedStorage::Disk { directory, folder, .. } => Ok((volume, archive, (directory, folder))),
            other => Err(DeploymentError::from(io::Error::other(format!("volume {volume} is not on the disk: {other:?}")))),
        }
    };

    let entry = async |volume: &str, folder: Uuid| {
        let volume = docker.volume(volume).await?.ok_or("the Docker volume is absent")?;
        Ok::<_, Box<dyn Error>>(Path::new(volume.options.get("device").ok_or("the Docker volume mounts no directory")?).join(subpath(folder)).join("entry"))
    };

    let files = Volume { id: "volume:files".parse()?, storage: Some(Storage::Disk("disk:data".parse()?)), on: (), .. };
    let archive = Volume { id: "volume:archive".parse()?, ..files.clone() };
    let original = Address::from(&files.id);
    let rename = Volume { options: ResourceOptions { aliases: vec![original.clone().into()], .. }, ..archive.clone() };
    let (first, _, directory) = open((&disk, &mount), &files, &observe().await?).await?;
    let before = Uuid::new_v4();
    machine.root().place([(entry(&first, directory.1).await?, Content::file(before.as_bytes(), 0o600))]).await?;
    let renamed = open((&disk, &mount), &rename, &observe().await?).await?;
    assert_eq!(renamed, (first.clone(), Some((&files.id).into()), directory), "the rename preserves storage and archive identity");
    let (second, _, neighbor) = open((&disk, &mount), &files, &observe().await?).await?;
    assert_ne!(neighbor, directory, "the former name needs separate storage");
    let after = Uuid::new_v4();
    machine.root().place([(entry(&second, neighbor.1).await?, Content::file(after.as_bytes(), 0o600))]).await?;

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
        let folder = subpath(recovered.2.1);
        let entry = docker.read_volume_file(&project, &recovered.0, folder.to_str(), "entry").await?.ok_or("the mounted entry is absent")?;
        Ok((recovered, Uuid::from_slice(entry.expose_secret())?))
    };
    let namesake = ((second.clone(), None, neighbor), after);
    assert_eq!(recover(&files, &observed).await?, namesake, "the reused name must remain outside archive coverage before the original owner recovers");
    let archived = (renamed, before);
    assert_eq!(recover(&archive, &observed).await?, archived, "the renamed volume must keep the original directory and archive");

    let another = Volume { id: "volume:another".parse()?, ..files.clone() };
    let rename_again = Volume { options: rename.options, ..another.clone() };
    let expected = ((second, Some((&another.id).into()), neighbor), after);
    let standing = observe().await?;
    assert_eq!(recover(&rename_again, &standing).await?, expected, "the second rename cannot claim the first volume's archives");
    assert_eq!(recover(&another, &standing).await?, expected, "the second owner must keep its directory and archive after the alias is removed");

    let unarchived = open_with(&Snapshot::default(), (&adopted, &destination), &files, &observe().await?).await?;
    let notes = Volume { id: "volume:notes".parse()?, ..files };
    let mut state = Snapshot::default();
    state.volumes.named.insert(notes.id.clone(), unarchived.clone());
    let kept = NamedVolume { archive: Some((&notes.id).into()), ..unarchived };
    let reopened = open_with(&state, (&adopted, &destination), &notes, &observe().await?).await?;
    assert_eq!(reopened, kept, "a volume without archives keeps its files when its alias goes before the disk learns its new name");

    let owned = Volume { owner: Some("1000:1001".parse()?), mode: Some("0770".parse()?), ..notes };
    open_with(&state, (&adopted, &destination), &owned, &observe().await?).await?;
    let NamedStorage::Disk { folder, .. } = reopened.storage else { return Err(format!("the volume is not on the disk: {reopened:?}").into()) };
    let page = entry(&reopened.volume, folder).await?;
    let root = page.parent().ok_or("the entry stands in no folder")?;
    let permissions = machine.root().exec([Path::new("stat"), Path::new("--format=%u:%g %a"), root]).await?;
    assert_eq!(permissions.trim_ascii(), b"1000:1001 770", "the root of a volume on a disk");
    container.exec(&["umount", &target])?;
    release(DropGuard::dismiss(unmount).0)?;
    Ok(())
}

#[tokio::test]
async fn the_root_of_a_volume_gets_what_it_declares_once_and_what_programs_change_stays() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let docker = Docker::connect(Host::socket(engine_socket()?))?;
    let project = project(&Name::try_new(format!("owners-{:012x}", Uuid::new_v4().as_u128() >> 80))?, &literal!(Name, "production"));
    own(None, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project.name)])?;
    let open = async |state: &Snapshot, declared: &Volume| {
        let observed = docker.observe_project(&project, NonZero::<usize>::MIN).await?;
        let declaration = Declaration { state, project: &project, docker: &docker, observed: &observed, volume: declared, request: Uuid::new_v4() };
        declaration.open(volumes::Host { name: None, machine: &Machine::LOCAL, home: EngineHome::User(home.path()) }, None).await
    };
    let files = Volume { id: "volume:files".parse()?, owner: Some("1000:1001".parse()?), mode: Some("0770".parse()?), on: (), .. };
    let mut state = Snapshot::default();
    let opened = open(&state, &files).await?;
    let image = docker.acquire(&IMAGES.curl, None).await?.id.to_string();
    let host = HostConfig { binds: Some(vec![format!("{}:/files", opened.volume)]), ..HostConfig::default() };
    let body = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
    let program = temporary::Container::start(&docker, &NAMESPACE, body, None).await?;
    let run = async |script: &str| -> Result<String, Box<dyn Error>> {
        let output = program.run(["sh", "-c", script].map(str::to_owned).into(), Limits { .. }).await?;
        Ok(String::from_utf8(output.success(|| script.to_owned())?)?)
    };
    let created = run("umask 022 && touch /files/page && stat -c '%u:%g %a' /files /files/page").await?;
    let edited = Volume { owner: Some("1002".parse()?), mode: None, ..files };
    assert_eq!(open(&state, &edited).await?, opened, "another owner needs no other volume");
    let changed = run("stat -c '%u:%g %a' /files /files/page").await?;

    let (at, work) = (Timestamp::now(), work::storage::Volume { on: None, storage: None, access: edited.access, size: edited.size, owner: edited.owner.clone(), mode: edited.mode });
    let done = Request { id: Uuid::new_v4(), at, action: Action::Create, work: work.into(), basis: None, outcome: Some(Outcome { at, result: Ok(Outputs::default()) }), .. };
    state.records.insert((&edited.id).into(), Record { current: Some(done), .. });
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
