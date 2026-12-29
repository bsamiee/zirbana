use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::Timestamp;
use rstest::rstest;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::docker::{self, Daemon, GROUP, Installation, Membership, RELEASE};
use zirbana_machine::files::Content;
use zirbana_machine::firewall::{self, Change, Observation, Policy};
use zirbana_machine::maintenance::{Command, Maintenance, System, Work};
use zirbana_machine::mounts::{Directories, Format, Mount};
use zirbana_machine::{Machine, MachineError, sysctl};
use zirbana_ssh_tests::Container;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn waiting_security_updates_arrive_and_the_reboot_they_need_ends_the_cycle(#[values("ubuntu_22_04", "debian_12", "almalinux_9")] system: &str) -> Result<(), Box<dyn Error>> {
    const OWN_BOOT_ID: &str = "[Unit]\nBefore=ssh.service sshd.service\n\n[Service]\nType=oneshot\nRemainAfterExit=yes\n\
        ExecStart=/bin/sh -c 'cat /proc/sys/kernel/random/uuid >/run/boot_id && mount --bind /run/boot_id /proc/sys/kernel/random/boot_id'\n\n[Install]\nWantedBy=multi-user.target\n";
    let (mut container, client) = Container::on(system).await?;
    let mut machine = Machine::from(client);
    machine.place([("/etc/systemd/system/boot-id.service", Content::file(OWN_BOOT_ID, 0o644))], Privilege::Root).await?;
    machine.exec(shell("systemctl enable --now boot-id.service && touch /run/reboot-required", [""; 0]), &[], Privilege::Root).await?;
    let packages = async |machine: &Machine| machine.exec(shell("dpkg-query --show 2>/dev/null || rpm --query --all | sort", [""; 0]), &[], Privilege::User).await;
    let before = packages(&machine).await?;
    let mut maintenance = Maintenance::new(&System::observe(&machine).await?, Uuid::new_v4());
    let rebooted = loop {
        let (next, command) = {
            let observation = maintenance.observe(&machine).await?;
            maintenance.step(observation, Timestamp::now())
        };
        match command {
            Command::Wait => sleep(Duration::from_millis(200)).await,
            Command::Restore(None) => next.attempt.reset(&machine).await?,
            Command::Start(Work::Updates) => next.start(&machine, Work::Updates).await?,
            Command::Start(Work::Reboot) => {
                next.start(&machine, Work::Reboot).await?;
                machine = container.restart().await?.into();
            }
            Command::Finish { rebooted } => break rebooted,
            Command::Restore(Some(stop)) | Command::Stop(stop) => return Err(stop.into()),
        }
        maintenance = next;
    };
    assert!(rebooted, "the host asked for a reboot");
    assert_ne!(packages(&machine).await?, before, "the image is months old, so a finished cycle without a new package installed nothing");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_bare_host_is_prepared_and_docker_leaves_it_again(#[values("ubuntu_22_04", "debian_12", "almalinux_9")] system: &str) -> Result<(), Box<dyn Error>> {
    let within = Duration::from_mins(5);
    let (_container, client) = Container::on(system).await?;
    let (mut machine, receipt) = (Machine::from(client), Path::new("/var/lib/engine/docker"));
    machine.ensure_program("curl", "curl", within).await?;
    let settings = BTreeMap::from([("net.ipv4.ping_group_range", "0 100".to_owned())]);
    sysctl::reconcile(&machine, "example", &settings).await?;
    let live = sysctl::observe(&machine, "example", settings.keys().copied()).await?.live;
    assert_eq!(live, settings);
    machine.exec(shell("mkdir /var/lib/docker /var/lib/containerd && mount -t tmpfs tmpfs /var/lib/docker && mount -t tmpfs tmpfs /var/lib/containerd", [""; 0]), &[], Privilege::Root).await?;
    let changes = Installation::observe(&machine, GROUP).await?.changes(&RELEASE);
    docker::prepare(&mut machine, &changes, &RELEASE, GROUP, receipt, within).await?;
    assert_eq!(Installation::observe(&machine, GROUP).await?, Installation { release: Some(RELEASE), cli: true, daemon: Daemon::Answering, membership: Membership::Effective });
    docker::remove(&machine, receipt, within).await?;
    let left = machine.observe::<()>([receipt], Privilege::Root).await?;
    assert_eq!((Installation::observe(&machine, GROUP).await?.release, left), (None, BTreeMap::new()));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_host_holds_its_first_policy_over_a_boot_and_nothing_after_the_last_removal(#[values("ubuntu_22_04", "debian_12", "almalinux_9")] system: &str) -> Result<(), Box<dyn Error>> {
    let within = Duration::from_mins(2);
    let (_container, client) = Container::on(system).await?;
    let (machine, owner) = (Machine::from(client), Uuid::from_u128(1));
    let (source, target) = machine.ssh_connection().await?.ok_or("the host has no SSH connection")?;
    let policy = Policy { ssh: NonZero::try_from(target.port())?, operators: [source.ip().into()].into(), public: [443].into(), private: BTreeSet::default(), private_port: None };
    firewall::reconcile(&machine, owner, Change::Set(&policy), within).await?;
    let is_current = async || Ok::<_, MachineError>(firewall::observe(&machine, owner).await?.as_ref().map(Observation::is_current));
    let installed = is_current().await?;
    machine.exec(["systemctl", "restart", concat!(env!("CARGO_PKG_NAME"), ".service")], &[], Privilege::Root).await?;
    assert_eq!((installed, is_current().await?), (Some(true), Some(true)), "after the first policy and after a boot");
    firewall::reconcile(&machine, owner, Change::Remove, within).await?;
    let rules = machine.exec(["nft", "list", "ruleset"], &[], Privilege::Root).await?;
    let files = machine.read_folders([Path::new("/etc/nftables.d"), Path::new("/etc/systemd/system")], env!("CARGO_PKG_NAME"), Privilege::Root).await?;
    assert_eq!((String::from_utf8(rules)?, files), (String::new(), BTreeMap::new()));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_disk_takes_a_directory_hands_it_to_its_next_owner_and_gives_it_up(#[values("ubuntu_22_04", "debian_12", "almalinux_9")] system: &str) -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::on(system).await?;
    let machine = Machine::from(client);
    Format::Ext4.install(&machine, Duration::from_mins(2)).await?;
    let mount = Mount { path: "/mnt".into(), uuid: container.mount_ext4("/disk", "/mnt")?.parse()?, format: Format::Ext4 };
    let catalog = Path::new(".owners");
    let created = mount.directories(&machine, catalog, async |directories: &Directories<'_, u32>| directories.create("store", &1).await).await?;
    mount.directories(&machine, catalog, async |directories: &Directories<'_, u32>| directories.keep("store", &2).await.map(drop)).await?;
    let kept = mount.directories(&machine, catalog, async |directories: &Directories<'_, u32>| Ok::<_, MachineError>((directories.path("store")?, directories.owners().clone())));
    assert_eq!(kept.await?, (created.clone(), BTreeMap::from([("store".to_owned(), 2)])));
    mount.directories(&machine, catalog, async |directories: &Directories<'_, u32>| directories.remove("store").await).await?;
    let left = mount.directories(&machine, catalog, async |directories: &Directories<'_, u32>| Ok::<_, MachineError>(directories.owners().clone())).await?;
    assert_eq!((machine.observe::<()>([created.as_path()], Privilege::Root).await?, left), (BTreeMap::new(), BTreeMap::new()));
    Ok(())
}
