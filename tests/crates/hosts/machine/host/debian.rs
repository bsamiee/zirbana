use core::assert_matches;
use core::error::Error;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use oci_spec::image::Os;
use zirbana_machine::cloud_init::{self, CloudInit};
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker::{Installation, Membership};
use zirbana_machine::facts::Host;
use zirbana_machine::facts::network::{Interface, Route};
use zirbana_machine::facts::storage::{BlockDevice, Filesystem};
use zirbana_machine::files::{Entry, WriteOptions};
use zirbana_machine::{Machine, packages, sysctl};
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn files_of_root_are_written_listed_and_removed_through_a_login_that_cannot_read_them() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let folder = Path::new("/etc/example files");
    let (first, second) = (folder.join("app.key"), folder.join("app.conf"));
    let secret = WriteOptions { mode: 0o600, privilege: Privilege::Root, create_new: true };
    machine.write(&first, b"\0\xffkey\n".to_vec(), secret).await?;
    machine.exec(["chmod", "700", "/etc/example files"], b"", Privilege::Root).await?;
    assert!(machine.write(&first, b"other".to_vec(), secret).await.is_err_and(|refused| refused.is_existing_file()));
    machine.write(&second, b"port=1\n".to_vec(), WriteOptions { privilege: Privilege::Root, ..WriteOptions::default() }).await?;
    machine.exec(["ln", "-s", "app.conf", "/etc/example files/app.link"], b"", Privilege::Root).await?;
    let listed = machine.read_folder(folder, "app.", Privilege::Root).await?;
    let want = [(first.clone(), Entry::File(b"\0\xffkey\n".to_vec())), (second.clone(), Entry::File(b"port=1\n".to_vec())), (folder.join("app.link"), Entry::Link(PathBuf::from("app.conf")))];
    assert_eq!(listed, BTreeMap::from(want));
    assert_eq!(machine.read(&second, Privilege::Root).await?.as_deref(), Some(b"port=1\n".as_slice()));
    assert_eq!(machine.digest(&second, Privilege::Root).await?, Some(hmac_sha256::Hash::hash(b"port=1\n")));
    assert!(machine.read(&first, Privilege::User).await.is_err(), "the login cannot read a file of root");
    machine.remove([folder], Privilege::Root).await?;
    assert_eq!((machine.read(&first, Privilege::Root).await?, machine.digest(&second, Privilege::Root).await?), (None, None));
    Ok(())
}

#[tokio::test]
async fn an_upload_replaces_a_file_whole_and_its_hard_link_keeps_the_earlier_bytes() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let (path, link) = (Path::new("/srv/new 'folder'/unit $draft"), Path::new("/srv/first"));
    let source = tempfile::NamedTempFile::new()?;
    fs_err::write(&source, b"second generation\nbinary \0\x02")?;
    let root = WriteOptions { mode: 0o640, privilege: Privilege::Root, create_new: false };
    machine.write(path, b"first \0\xff\n".to_vec(), root).await?;
    machine.exec(["ln".as_ref(), "--".as_ref(), path.as_os_str(), link.as_os_str()], b"", Privilege::Root).await?;
    machine.upload(source.path(), path, WriteOptions { mode: 0o604, ..root }).await?;
    let modes = machine.exec(["stat".as_ref(), "-c".as_ref(), "%a %u".as_ref(), path.as_os_str(), link.as_os_str()], b"", Privilege::Root).await?;
    let entries = machine.read_folder(Path::new("/srv/new 'folder'"), "", Privilege::Root).await?;
    assert_eq!(modes, b"604 0\n640 0\n");
    assert_eq!(entries, BTreeMap::from([(path.to_owned(), Entry::File(fs_err::read(&source)?))]), "no staged file stays behind");
    assert_eq!(machine.read(link, Privilege::Root).await?.as_deref(), Some(b"first \0\xff\n".as_slice()));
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
    assert_eq!(cloud_init::wait(&mut machine, core::time::Duration::from_secs(10)).await?, CloudInit::Absent);
    assert_matches!(Installation::observe(&machine, "docker").await?, Installation { release: None, reachable: false, cli: false, service_active: false, membership: Membership::Absent });

    packages::ensure_program(&machine, "tree", "tree").await?;
    assert_eq!(machine.find_programs("/usr/local/bin:/usr/bin".as_ref(), ["tree"], Privilege::User).await?, BTreeMap::from([("tree".to_owned(), PathBuf::from("/usr/bin/tree"))]));

    packages::ensure_program(&machine, "ip", "iproute2").await?;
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
