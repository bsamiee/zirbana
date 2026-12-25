use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use futures::StreamExt;
use oci_spec::image::Os;
use rstest::rstest;
use tokio::time::timeout;
use zirbana_machine::cloud_init::{self, CloudInit};
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::docker::{Installation, Membership};
use zirbana_machine::facts::Host;
use zirbana_machine::facts::network::{Interface, Route};
use zirbana_machine::facts::storage::{BlockDevice, Filesystem};
use zirbana_machine::files::{Content, Entry, Placement};
use zirbana_machine::{Machine, sysctl};
use zirbana_ssh::{Client, ClientConfig};
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn files_of_root_are_written_listed_and_removed_through_a_login_that_cannot_read_them() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let folder = Path::new("/etc/example files");
    let (first, second) = (folder.join("app.key"), folder.join("app.conf"));
    let placed = [
        Placement { path: first.clone(), content: Content::File { bytes: b"\0\xffkey\n".to_vec(), mode: 0o600 } },
        Placement { path: folder.join("app.link"), content: Content::Link(PathBuf::from("app.conf")) },
        Placement { path: folder.join("app.old"), content: Content::Absent },
    ];
    machine.write(&folder.join("app.old"), b"stale", 0o644, Privilege::Root).await?;
    machine.place(placed.into(), Privilege::Root).await?;
    machine.exec(["chmod", "700", "/etc/example files"], b"", Privilege::Root).await?;
    machine.write(&second, b"port=1\n", 0o644, Privilege::Root).await?;
    let listed = machine.read_folders([folder], "app.", Privilege::Root).await?;
    let want = [(first.clone(), Entry::File(b"\0\xffkey\n".to_vec())), (second.clone(), Entry::File(b"port=1\n".to_vec())), (folder.join("app.link"), Entry::Link(PathBuf::from("app.conf")))];
    assert_eq!(listed, BTreeMap::from(want));
    assert_eq!(machine.read(&second, Privilege::Root).await?.as_deref(), Some(b"port=1\n".as_slice()));
    assert_eq!(machine.digests([second.as_path()], false, Privilege::Root).await?, BTreeMap::from([(second.clone(), hmac_sha256::Hash::hash(b"port=1\n"))]));
    assert!(machine.read(&first, Privilege::User).await.is_err(), "the login cannot read a file of root");
    machine.remove(folder, Privilege::Root).await?;
    assert_eq!((machine.read(&first, Privilege::Root).await?, machine.digests([second.as_path()], false, Privilege::Root).await?), (None, BTreeMap::new()));
    Ok(())
}

#[tokio::test]
async fn an_upload_replaces_a_file_whole_and_its_hard_link_keeps_the_earlier_bytes() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let (path, link) = (Path::new("/srv/new 'folder'/unit $draft"), Path::new("/srv/first"));
    let source = tempfile::NamedTempFile::new()?;
    fs_err::write(&source, b"second generation\nbinary \0\x02")?;
    machine.write(path, b"first \0\xff\n", 0o640, Privilege::Root).await?;
    machine.exec(["ln".as_ref(), "--".as_ref(), path.as_os_str(), link.as_os_str()], b"", Privilege::Root).await?;
    machine.upload(source.path(), path, 0o604, Privilege::Root).await?;
    let modes = machine.exec(["stat".as_ref(), "-c".as_ref(), "%a %u".as_ref(), path.as_os_str(), link.as_os_str()], b"", Privilege::Root).await?;
    let entries = machine.read_folders([Path::new("/srv/new 'folder'")], "", Privilege::Root).await?;
    assert_eq!(modes, b"604 0\n640 0\n");
    assert_eq!(entries, BTreeMap::from([(path.to_owned(), Entry::File(fs_err::read(&source)?))]), "no staged file stays behind");
    assert_eq!(machine.read(link, Privilege::Root).await?.as_deref(), Some(b"first \0\xff\n".as_slice()));
    Ok(())
}

#[rstest]
#[case::of_the_login(Privilege::User)]
#[case::of_root(Privilege::Root)]
#[tokio::test]
async fn a_dropped_command_ends_there_with_every_process_it_started(#[case] privilege: Privilege) -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    machine.exec(["mkfifo", "held"], &[], Privilege::User).await?;
    let mut held = machine.lines(["cat", "held"], Privilege::User).await?;
    let command = shell("exec 9>held; sleep 60 & echo started >&9; wait", [""; 0]);
    tokio::select! {
        ended = machine.run(&command, &[], privilege) => return Err(format!("the command ended by itself: {ended:?}").into()),
        started = held.next() => assert_eq!(started.transpose()?.as_deref(), Some(b"started".as_slice())),
    }
    assert_matches!(timeout(Duration::from_secs(10), held.next()).await?, None, "a process still holds what it opened");
    Ok(())
}

#[tokio::test]
async fn a_host_that_allows_two_sessions_reports_its_facts() -> Result<(), Box<dyn Error>> {
    let (container, _) = Container::start().await?;
    container.configure("MaxSessions 2", "")?;
    let client = Client::open(ClientConfig { max_sessions: None, ..container.options.clone() }).await?;
    let host = Host::observe(&Machine::from(client)).await?;
    assert!(host.memory.0?.available.is_some());
    Ok(())
}

#[tokio::test]
async fn a_bare_host_reports_its_facts_and_takes_a_package_and_a_kernel_setting() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let mut machine = Machine::from(client);
    let host = Host::observe(&machine).await?;
    assert_eq!((host.operating_system, host.distribution.0?.id.as_deref()), (Os::Linux, Some("debian")));
    assert!(host.memory.0?.available.is_some());
    assert_eq!(Filesystem::observe(&machine, Path::new("/tmp")).await?.mount.0?.target, Path::new("/tmp"));
    assert_eq!(cloud_init::wait(&mut machine, Duration::from_secs(10)).await?, CloudInit::Absent);
    assert_matches!(Installation::observe(&machine, "docker").await?, Installation { release: None, reachable: false, cli: false, service_active: false, membership: Membership::Absent });

    let patience = Duration::from_mins(2);
    machine.ensure_program("tree", "tree", patience).await?;
    assert_eq!(machine.find_programs("/usr/local/bin:/usr/bin".as_ref(), ["tree"], Privilege::User).await?, BTreeMap::from([("tree".to_owned(), PathBuf::from("/usr/bin/tree"))]));

    machine.ensure_program("ip", "iproute2", patience).await?;
    let interfaces = Interface::observe(&machine).await?;
    let route = Route::to(&machine, "192.0.2.1".parse()?).await?;
    let outward = interfaces.iter().find(|interface| interface.name == route.interface).ok_or("the default route leaves through a listed interface")?;
    assert!(outward.routable_addresses().any(|address| Some(address) == route.source), "{interfaces:?} {route:?}");
    assert!(!BlockDevice::observe(&machine).await?.is_empty(), "a privileged container lists the disks of its host");

    let settings = BTreeMap::from([("net.ipv4.ip_forward", "1".to_owned()), ("net.ipv4.ping_group_range", "0 100".to_owned())]);
    assert!(sysctl::reconcile(&machine, "example", &settings).await?);
    assert!(!sysctl::reconcile(&machine, "example", &settings).await?, "a second run changes nothing");
    assert!(sysctl::reconcile(&machine, "example", &BTreeMap::new()).await?);
    assert_eq!(machine.read(Path::new("/etc/sysctl.d/example.conf"), Privilege::Root).await?, None);
    Ok(())
}
