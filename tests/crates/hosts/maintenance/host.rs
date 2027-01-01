use core::error::Error;
use core::time::Duration;
use std::path::Path;

use futures::future::join3;
use jiff::Timestamp;
use rstest::rstest;
use tokio::time::sleep;
use zirbana_machine::Machine;
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_maintenance::{Answer, Boot, Failure, Maintenance, Next, Stop, System, Updates};
use zirbana_ssh_tests::Container;
use zirbana_terminal::process::ExitStatus;

// --- [VALUES] --------------------------------------------------------------------------

const LIMIT: Duration = Duration::from_mins(10);

// --- [TYPES] ---------------------------------------------------------------------------

struct Host {
    container: Container,
    machine: Machine,
}

impl Host {
    async fn start(system: &str) -> Result<Self, Box<dyn Error>> {
        const OWN_BOOT_ID: &str = "[Unit]\nBefore=ssh.service sshd.service\n\n[Service]\nType=oneshot\nRemainAfterExit=yes\n\
            ExecStart=/bin/sh -c 'cat /proc/sys/kernel/random/uuid >/run/boot_id && mount --bind /run/boot_id /proc/sys/kernel/random/boot_id'\n\n[Install]\nWantedBy=multi-user.target\n";
        let (container, client) = Container::on(system).await?;
        let machine = Machine::from(client);
        machine.root().place([("/etc/systemd/system/boot-id.service", Content::file(OWN_BOOT_ID, 0o644))]).await?;
        machine.root().exec(shell("systemctl enable --now boot-id.service")).await?;
        Ok(Self { container, machine })
    }

    async fn maintenance(&self, updates: Updates, within: Duration) -> Result<Maintenance, Box<dyn Error>> { Ok(Maintenance::new(Boot::observe(&self.machine).await?, updates, within)) }

    async fn follow(&self, mut maintenance: Maintenance) -> Result<Next, Box<dyn Error>> {
        loop {
            let answer = maintenance.perform(&self.machine).await?;
            maintenance = match maintenance.next(answer, Timestamp::now()) {
                Next::Wait(next) => next,
                next => break Ok(next),
            };
            sleep(Duration::from_millis(200)).await;
        }
    }

    async fn maintain(&mut self, updates: Updates) -> Result<Next, Box<dyn Error>> {
        match self.follow(self.maintenance(updates, LIMIT).await?).await? {
            Next::Restart { maintenance, .. } => {
                let requested = maintenance.perform(&self.machine).await?;
                self.machine = self.container.restart().await?.into();
                match maintenance.next(requested, Timestamp::now()) {
                    Next::Wait(restarting) => self.follow(restarting).await,
                    next => Ok(next),
                }
            }
            next => Ok(next),
        }
    }

    async fn program(&self, path: &str, script: &str) -> Result<(), Box<dyn Error>> { Ok(self.machine.root().place([(Path::new(path), Content::file(script, 0o755))]).await.map(drop)?) }
    async fn text(&self, path: &str) -> Result<String, Box<dyn Error>> { Ok(String::from_utf8(self.machine.root().read(path).await?.unwrap_or_default())?) }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [UPDATES]

#[rstest]
#[tokio::test]
async fn no_security_update_is_left_after_the_restart_the_host_asked_for(#[values("ubuntu_22_04", "debian_12", "almalinux_9", "fedora")] system: &str) -> Result<(), Box<dyn Error>> {
    const WAITING: &str = r#"
        if command -v dnf >/dev/null; then
            waiting=$(dnf -q check-upgrade --security) || { test "$?" -eq 100 && printf '%s\n' "$waiting"; }
        else
            apt-get --simulate --with-new-pkgs upgrade | grep -i '^Inst.*security' || :
        fi"#;
    let mut host = Host::start(system).await?;
    host.machine.root().exec(shell("touch /run/reboot-required")).await?;
    let outcome = host.maintain(Updates::default()).await?;
    let waiting = host.machine.root().exec(shell(WAITING)).await?;
    assert_eq!((outcome, String::from_utf8(waiting)?), (Next::Complete { restarted: true }, String::new()));
    Ok(())
}

#[tokio::test]
async fn a_killed_upgrade_brings_docker_back_and_the_next_one_leaves_held_packages_alone() -> Result<(), Box<dyn Error>> {
    const APT: &str = r#"#!/bin/sh
        arguments=$*
        case " $* " in
            *' update '*) printf . >>/srv/refreshes;;
            *' upgrade '*) printf . >>/srv/upgrades; test -e /srv/repaired || { systemctl stop docker.service; kill -KILL "$$"; };;
            *' --only-upgrade install '*) printf '%s\n' "${arguments##* -- }" >>/srv/packages;;
        esac"#;
    const INSTALLED: &str = "Package: docker-ce\nStatus: install ok half-configured\nVersion: 5:29\nArchitecture: amd64\nMaintainer: Docker\nDescription: engine\n\n\
        Package: containerd.io\nStatus: hold ok installed\nVersion: 2.2\nArchitecture: amd64\nMaintainer: Docker\nDescription: runtime\n";
    let docker = || Updates { packages: ["docker-ce", "containerd.io", "runc"].map(str::to_owned).into(), services: ["docker", "containerd"].map(str::to_owned).into(), ..Updates::default() };
    let mut host = Host::start("debian").await?;
    let service = "[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/bin/true\n";
    host.machine.root().place([("/etc/systemd/system/docker.service", Content::file(service, 0o644))]).await?;
    host.machine.root().exec(["systemctl", "start", "docker.service"]).await?;
    host.program("/usr/bin/apt-get", APT).await?;
    host.program("/usr/bin/apt-mark", "#!/bin/sh\necho containerd.io\n").await?;
    host.machine.root().exec(["mv", "/usr/bin/dpkg-query", "/srv/dpkg-query"]).await?;
    host.machine.root().place([("/srv/dpkg/status", Content::file(INSTALLED, 0o644))]).await?;
    host.program("/usr/bin/dpkg-query", "#!/bin/sh\nexec /srv/dpkg-query --admindir=/srv/dpkg \"$@\"\n").await?;
    let Next::Stopped(Stop::Failed(Failure::Command { command, exit })) = host.maintain(docker()).await? else { return Err("the killed upgrade passed".into()) };
    assert_eq!((command.last().map(String::as_str), exit), (Some("upgrade"), ExitStatus::Signalled(9)));
    host.machine.exec(["systemctl", "is-active", "--quiet", "docker.service"]).await?;
    host.program("/srv/repaired", "").await?;
    assert_eq!(host.maintain(docker()).await?, Next::Complete { restarted: false });
    let calls = (host.text("/srv/refreshes").await?, host.text("/srv/upgrades").await?, host.text("/srv/packages").await?);
    assert_eq!(calls, ("..".to_owned(), "..".to_owned(), "docker-ce\n".to_owned()), "a package that dpkg never configured is upgraded too, and none that is held or absent");
    host.machine.exec(["systemctl", "is-active", "--quiet", "docker.service"]).await?;
    Ok(())
}

#[tokio::test]
async fn one_run_of_the_updates_belongs_to_all_who_start_it_and_ends_with_the_power() -> Result<(), Box<dyn Error>> {
    const APT: &str = "#!/bin/sh\ncase \" $* \" in *' upgrade '*) printf . >>/srv/upgrades; test -e /srv/repaired || exec sleep infinity;; esac\n";
    let mut host = Host::start("debian").await?;
    host.program("/usr/bin/apt-get", APT).await?;
    let (maintenance, later) = (host.maintenance(Updates::default(), LIMIT).await?, host.maintenance(Updates::default(), LIMIT).await?);
    let other = Machine::from(host.container.connect().await?);
    let (first, second, third) = join3(maintenance.perform(&host.machine), maintenance.perform(&other), later.perform(&other)).await;
    assert_eq!([first?, second?, third?], [Answer::Working, Answer::Working, Answer::Working]);
    host.machine.root().exec(shell("until test -e /srv/upgrades; do sleep 0.1; done")).await?;
    let Next::Wait(running) = maintenance.next(Answer::Working, Timestamp::now()) else { return Err("the updates do not run".into()) };
    drop(host.machine.root().exec(["systemctl", "reboot", "--force", "--force"]).await);
    assert_eq!(running.perform(&host.machine).await?, Answer::Unreachable);
    host.machine = host.container.restart().await?.into();
    let Next::Stopped(Stop::Interrupted { .. }) = host.follow(running).await? else { return Err("the lost updates passed".into()) };
    assert_eq!(host.text("/srv/upgrades").await?, ".", "nobody starts them again by himself");
    host.program("/srv/repaired", "").await?;
    assert_eq!((host.maintain(Updates::default()).await?, host.text("/srv/upgrades").await?), (Next::Complete { restarted: false }, "..".to_owned()));
    Ok(())
}

#[tokio::test]
async fn updates_that_hang_end_with_their_time() -> Result<(), Box<dyn Error>> {
    let host = Host::start("debian").await?;
    host.program("/usr/bin/apt-get", "#!/bin/sh\ncase \" $* \" in *' upgrade '*) exec sleep infinity;; esac\n").await?;
    let maintenance = host.maintenance(Updates::default(), Duration::from_secs(3)).await?;
    let Next::Stopped(Stop::Failed(Failure::Timeout { command })) = host.follow(maintenance).await? else { return Err("the hanging upgrade passed".into()) };
    assert_eq!(command.last().map(String::as_str), Some("upgrade"));
    Ok(())
}

// --- [RESTARTS]

#[tokio::test]
async fn a_service_on_replaced_code_restarts_by_name_or_with_its_host() -> Result<(), Box<dyn Error>> {
    const APT: &str = "#!/bin/sh\ncase \" $* \" in *' upgrade '*) cp /usr/bin/sleep /opt/next && mv /opt/next /opt/sleeper;; esac\n";
    let mut host = Host::start("debian").await?;
    host.machine.root().exec(["cp", "/usr/bin/sleep", "/opt/sleeper"]).await?;
    let units = [
        ("/etc/systemd/system/sleeper.service", "[Service]\nExecStart=/opt/sleeper infinity\n"),
        ("/etc/systemd/system/parent.service", "[Service]\nExecStart=/bin/sh -c '/opt/sleeper infinity & wait'\n"),
        ("/etc/systemd/system/keeper.service", "[Service]\nKillMode=process\nExecStart=/bin/sh -c '/opt/sleeper infinity & wait'\n"),
    ];
    host.machine.root().place(units.map(|(path, unit)| (path, Content::file(unit, 0o644)))).await?;
    host.machine.root().exec(["systemctl", "start", "sleeper.service", "parent.service", "keeper.service"]).await?;
    host.program("/usr/bin/apt-get", APT).await?;
    let Next::Restart { pending, .. } = host.follow(host.maintenance(Updates::default(), LIMIT).await?).await? else { return Err("the service runs its former program unseen".into()) };
    assert_eq!(pending, ["parent.service", "sleeper.service"].map(str::to_owned).into(), "the program itself and a child, except one that its service leaves running");
    let named = Updates { services: ["parent", "sleeper"].map(str::to_owned).into(), ..Updates::default() };
    assert_eq!(host.maintain(named).await?, Next::Complete { restarted: false });
    Ok(())
}

#[rstest]
#[case::first_entry("0", "/boot/vmlinuz-9.9", &["vmlinuz-9.9"], None)]
#[case::entry_without_a_new_image("0", "/boot/vmlinuz-8.8", &[], Some("8.8"))]
#[case::choice_it_does_not_state("${saved_entry}", "/boot/vmlinuz-9.9", &["vmlinuz-7.7", "vmlinuz-9.9"], None)]
#[tokio::test]
async fn a_new_kernel_waits_when_the_boot_loader_selects_it(#[case] default: &str, #[case] image: &str, #[case] pending: &[&str], #[case] missed: Option<&str>) -> Result<(), Box<dyn Error>> {
    let host = Host::start("debian").await?;
    let menu = format!("if [ \"${{next_entry}}\" ] ; then\n   set default=\"${{next_entry}}\"\nelse\n   set default=\"{default}\"\nfi\nmenuentry 'Debian' {{\n\tlinux\t{image} ro\n}}\n");
    let files = [("/boot/grub/grub.cfg", menu.as_str()), ("/boot/vmlinuz-7.7", "older"), ("/boot/vmlinuz-9.9", "newer")];
    host.machine.root().place(files.map(|(path, text)| (path, Content::file(text, 0o600)))).await?;
    let system = System::observe(&host.machine).await?;
    assert_eq!((system.pending, system.missed_kernel), (pending.iter().copied().map(str::to_owned).collect(), missed.map(str::to_owned)));
    Ok(())
}
