use core::assert_matches;
use core::error::Error;
use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::{process, thread};

use rstest::rstest;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::process::{Child, Command};
use tokio::time::timeout;
use zirbana_filesystem::Download;
use zirbana_lima::{Allocation, Change, Containerd, Disk, Driver, Instance, Lima, LimaError, Login, Mount, PortForward, Provision, Status, Template};
use zirbana_terminal::process::CommandError;

// --- [FIXTURES] ------------------------------------------------------------------------

const LIMIT: Duration = Duration::from_secs(10);

const RUNNING: &str = r#"{"status":{"running":true}}"#;

const DEGRADED: &str = r#"{"status":{"running":true,"degraded":true,"errors":["no guest agent"]}}"#;

struct Home {
    directory: TempDir,
    lima: Lima,
}

impl Home {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let release = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lima");
        Lima::install(&release).await?;
        let directory = TempDir::new_in("/tmp")?;
        let lima = Lima::new(&release.join(Lima::PROGRAM))?.with_home(directory.path())?;
        Ok(Self { directory, lima })
    }

    async fn with_instance() -> Result<Self, Box<dyn Error>> {
        let home = Self::new().await?;
        home.apply_without_an_image(&without_an_image()).await?;
        Ok(home)
    }

    fn file(&self, name: &str) -> PathBuf { self.directory.path().join("linux").join(name) }

    async fn plan(&self, template: &Template) -> Result<Change, LimaError> { Ok(self.lima.plan("linux", LIMIT, template).await?.change) }

    async fn instance(&self) -> Result<Instance, Box<dyn Error>> { Ok(self.lima.instance("linux", LIMIT).await?.ok_or("the instance is absent")?) }

    async fn status(&self) -> Result<Option<Status>, Box<dyn Error>> {
        match self.lima.instances().await?.pop().ok_or("the instance is absent")? {
            Err(LimaError::Busy { .. }) => Ok(None),
            instance => Ok(Some(instance?.status)),
        }
    }

    async fn apply_without_an_image(&self, template: &Template) -> Result<(), Box<dyn Error>> {
        let applied = self.lima.plan("linux", LIMIT, template).await?.apply(|_| {}).await;
        assert_matches!(applied, Err(LimaError::Command(CommandError { diagnostic, .. })) if diagnostic.starts_with("failed to download `/absent.img`"), "no image to start from");
        Ok(())
    }

    async fn leave_processes(&self, agent: u32, machine: u32, event: &str) -> Result<UnixListener, Box<dyn Error>> {
        let Instance { driver, .. } = self.instance().await?;
        fs_err::write(self.file("ha.pid"), agent.to_string())?;
        fs_err::write(self.file(&format!("{driver}.pid")), machine.to_string())?;
        fs_err::write(self.file("ha.stdout.log"), format!("{}{event}", "{}\n".repeat(1 << 15)))?;
        Ok(UnixListener::bind(self.file("ha.sock"))?)
    }
}

fn without_an_image() -> Template {
    let images = ["aarch64", "x86_64"].map(|arch| json!({ "location": "/absent.img", "arch": arch }));
    Template { settings: Map::from_iter([("images".to_owned(), Value::from(images.to_vec()))]), ..Template::default() }
}

fn extensive() -> Template {
    let contents = ["null", "~", "on", "0x1F", "1e3", "- a: b", "{{.Home}}", "\n\t\"é€\"\\ $(x) \\(y)\n", "ends \n\nin a blank line\n\n", "\0\u{1b}[0m\u{7f}\u{85}\u{2028}\u{feff}\r\n", ""];
    let long = ["x".repeat(60_000), "echo 'of many lines'\n".repeat(2_000)];
    let data = iter::chain(contents.map(str::to_owned), iter::repeat_n(long, 3).flatten()).enumerate();
    let data = data.map(|(index, content)| Provision::Data { path: format!("/etc/{index}"), content, overwrite: false, owner: None, permissions: Some("0600".to_owned()) });
    let docker = Template::docker("template:_images/debian-13", "29.10.2", &Download { url: "https://example.com/install.sh", sha256: [7; 32] }, "sock/docker.sock");
    Template {
        cpus: NonZero::new(1),
        memory: NonZero::new((1 << 30) + 1),
        disk: NonZero::new(200 << 30),
        additional_disks: vec!["data".to_owned()],
        mounts: vec![Mount { location: "/tmp".to_owned(), guest_path: Some("/mnt/host".to_owned()), writable: true }],
        provision: docker.provision.iter().cloned().chain(data).collect(),
        port_forwards: iter::chain(docker.port_forwards.clone(), [PortForward::Port {
            guest_port: const { NonZero::new(80).unwrap() },
            host_ip: Ipv4Addr::LOCALHOST.into(),
            host_port: const { NonZero::new(8080).unwrap() },
        }])
        .collect(),
        settings: iter::chain(without_an_image().settings, [("env".to_owned(), json!({ "A": "yes" }))]).collect(),
        ..docker
    }
}

fn serve(listener: UnixListener) {
    const ANSWER: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 21\r\n\r\n{\"sshLocalPort\":2222}";
    let answer = |request: UnixStream| {
        BufReader::new(&request).lines().map_while(Result::ok).take_while(|line| !line.is_empty()).for_each(drop);
        (&request).write_all(ANSWER)
    };
    drop(thread::spawn(move || listener.incoming().try_for_each(|request| request.and_then(answer))));
}

fn sleeping() -> io::Result<Child> { Command::new("sleep").arg("60").kill_on_drop(true).spawn() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHANGES]

#[tokio::test]
async fn a_template_reaches_the_configuration_lima_keeps_and_then_leaves_nothing_to_change() -> Result<(), Box<dyn Error>> {
    let home = Home::with_instance().await?;
    assert_eq!(home.plan(&without_an_image()).await?, Change::Start(Map::new()), "a creation that ended before the image");

    let template = extensive();
    assert_matches!(home.plan(&Template { settings: Map::new(), ..template.clone() }).await?, Change::Start(settings) if !settings.contains_key("images"), "images count at creation alone");
    home.apply_without_an_image(&template).await?;
    let Instance { status, allocation: Allocation { cpus, memory }, disk, .. } = home.instance().await?;
    assert_eq!((status, cpus.get(), memory.get(), disk.get()), (Status::Stopped, 1, (1 << 30) + (1 << 20), 200 << 30), "what Lima made of the sizes");
    assert_eq!(home.plan(&template).await?, Change::Start(Map::new()), "the same template after a change");

    let without_sizes = Template { cpus: None, disk: None, ..template.clone() };
    let removed = Map::from_iter([("cpus".to_owned(), Value::Null)]);
    assert_eq!(home.plan(&without_sizes).await?, Change::Start(removed), "a disk without a size keeps the one it has");

    home.lima.remove(&home.instance().await?).await?;
    home.apply_without_an_image(&template).await?;
    assert_eq!(home.plan(&template).await?, Change::Start(Map::new()), "the same template after a creation");
    Ok(())
}

#[tokio::test]
async fn a_base_supplies_what_the_template_leaves_out_until_the_template_drops_it() -> Result<(), Box<dyn Error>> {
    let home = Home::new().await?;
    let base = home.directory.path().join("base.yaml");
    fs_err::write(&base, "cpus: 1\ncontainerd: { system: false, user: false }\n")?;
    let based = Template { base: vec![base.display().to_string()], ..without_an_image() };
    home.apply_without_an_image(&based).await?;
    assert_eq!((home.instance().await?.allocation.cpus.get(), home.plan(&based).await?), (1, Change::Start(Map::new())));
    let dropped = ["containerd", "cpus"].map(|name| (name.to_owned(), Value::Null));
    assert_eq!(home.plan(&without_an_image()).await?, Change::Start(Map::from_iter(dropped)));

    let absent = Template { base: vec!["template:absent".to_owned()], ..without_an_image() };
    home.lima.remove(&home.instance().await?).await?;
    assert_matches!(home.plan(&absent).await, Err(LimaError::Command(_)), "a base that Lima cannot read, before the creation");
    Ok(())
}

#[tokio::test]
async fn what_the_person_adds_to_each_instance_stays_beside_the_template() -> Result<(), Box<dyn Error>> {
    let home = Home::new().await?;
    let configuration = home.directory.path().join("_config");
    fs_err::create_dir(&configuration)?;
    fs_err::write(configuration.join("base.yaml"), "mounts:\n- location: /srv/shared\nprovision:\n- script: |\n    #!/bin/sh\n    true\n")?;
    let template = Template { provision: vec![Provision::System { script: "#!/bin/sh\n".to_owned() }], ..without_an_image() };
    home.apply_without_an_image(&template).await?;
    let settings = home.instance().await?.settings;
    assert_eq!((settings.get("provision").and_then(Value::as_array).map(Vec::len), settings.get("mounts")), (Some(2), Some(&json!([{ "location": "/srv/shared" }]))));
    assert_eq!(home.plan(&template).await?, Change::Start(Map::new()));
    Ok(())
}

#[tokio::test]
async fn an_empty_directory_of_an_interrupted_creation_is_no_instance_and_creation_replaces_it() -> Result<(), Box<dyn Error>> {
    let home = Home::new().await?;
    fs_err::create_dir(home.directory.path().join("linux"))?;
    assert_eq!(home.lima.instance("linux", LIMIT).await?, None);
    home.apply_without_an_image(&without_an_image()).await?;
    assert_eq!(home.instance().await?.status, Status::Stopped);
    Ok(())
}

#[tokio::test]
async fn an_existing_instance_refuses_what_lima_fixes_at_creation() -> Result<(), Box<dyn Error>> {
    let home = Home::with_instance().await?;
    let Instance { driver, settings, .. } = home.instance().await?;
    let requested = |vm_type: Option<Driver>, setting: Option<(&str, Value)>| {
        let settings = iter::chain(without_an_image().settings, setting.map(|(name, value)| (name.to_owned(), value))).collect();
        Template { vm_type, settings, ..Template::default() }
    };
    let same = requested(Some(driver), settings.get("arch").cloned().map(|arch| ("arch", arch)));
    assert_eq!(home.plan(&same).await?, Change::Start(Map::new()), "the driver and the processor it has");
    let refused = [requested(Some(Driver::Krunkit), None), requested(None, Some(("arch", json!("s390x")))), requested(None, Some(("os", json!("FreeBSD"))))];
    for (template, fixed) in iter::zip(refused, ["vmType", "arch", "os"]) {
        assert_matches!(home.plan(&template).await, Err(LimaError::Immutable { setting, current, .. }) if setting == fixed && Some(&current) == settings.get(fixed), "{fixed}");
    }
    Ok(())
}

#[rstest]
#[case::longest_that_fits(0, true)]
#[case::one_character_more(1, false)]
#[tokio::test]
async fn a_plan_refuses_exactly_the_homes_in_which_lima_creates_no_instance(#[case] beyond: usize, #[case] fits: bool) -> Result<(), Box<dyn Error>> {
    let home = Home::new().await?;
    let root = fs_err::canonicalize(home.directory.path())?;
    let nested = |length: usize| root.join("x".repeat(length));
    let longest = (1..128).rfind(|&length| SocketAddr::from_pathname(nested(length).join("linux/ssh.sock.1234567890123456")).is_ok()).ok_or("no home is short enough")?;
    let lima = home.lima.clone().with_home(&nested(longest + beyond))?;
    let is_planned = match lima.plan("linux", LIMIT, &without_an_image()).await {
        Ok(_) => true,
        Err(LimaError::PathTooLong { .. }) => false,
        Err(refused) => return Err(refused.into()),
    };
    let template = home.directory.path().join("template.yaml");
    fs_err::write(&template, serde_json::to_vec(&without_an_image().settings)?)?;
    let created = lima.command(&["create", "--name", "linux", "--tty=false", &template.display().to_string()]).output().await?;
    assert_eq!((is_planned, lima.instances().await?.len()), (fits, usize::from(fits)), "{}", String::from_utf8_lossy(&created.stderr));
    Ok(())
}

// --- [CONFLICTS]

#[tokio::test]
async fn a_configuration_edited_in_between_stops_a_plan_and_a_removal() -> Result<(), Box<dyn Error>> {
    let home = Home::with_instance().await?;
    let (planned, former) = (home.lima.plan("linux", LIMIT, &without_an_image()).await?, home.instance().await?);
    let edited = home.lima.command(&["edit", "--tty=false", "--set", ".cpus = 1", "linux"]).output().await?;
    assert!(edited.status.success(), "{}", String::from_utf8_lossy(&edited.stderr));
    assert_matches!(planned.apply(|_| {}).await, Err(LimaError::Changed { instance }) if instance == "linux");
    assert_matches!(home.lima.remove(&former).await, Err(LimaError::Changed { instance }) if instance == "linux");
    home.lima.remove(&home.instance().await?).await?;
    assert_eq!(home.lima.instance("linux", LIMIT).await?, None);
    Ok(())
}

#[tokio::test]
async fn neither_a_plan_nor_a_start_creates_a_default_instance_in_place_of_a_removed_one() -> Result<(), Box<dyn Error>> {
    let home = Home::with_instance().await?;
    let planned = home.lima.plan("linux", LIMIT, &without_an_image()).await?;
    home.lima.remove(&home.instance().await?).await?;
    assert_matches!(planned.apply(|_| {}).await, Err(LimaError::Changed { .. }));
    let started = home.lima.start_command("linux").output().await?;
    assert_eq!((started.status.code(), home.lima.instances().await?.len()), (Some(1), 0), "{}", String::from_utf8_lossy(&started.stderr));
    Ok(())
}

// --- [STATES]

#[rstest]
#[case::boot_scripts_have_finished(RUNNING, Some(Status::Running))]
#[case::forwarding_failed(DEGRADED, Some(Status::Degraded { errors: vec!["no guest agent".to_owned()] }))]
#[case::boot_scripts_run(r#"{"status":{"sshLocalPort":2222}}"#, None)]
#[case::agent_is_leaving(r#"{"status":{"exiting":true}}"#, None)]
#[case::event_is_being_written(r#"{"status":{"runn"#, None)]
#[tokio::test]
async fn an_instance_is_running_once_its_agent_says_so(#[case] event: &str, #[case] want: Option<Status>) -> Result<(), Box<dyn Error>> {
    let home = Home::with_instance().await?;
    serve(home.leave_processes(process::id(), process::id(), event).await?);
    assert_eq!(home.status().await?, want, "{event}");
    Ok(())
}

#[tokio::test]
async fn a_running_instance_offers_a_login_and_restarts_once_its_configuration_is_newer() -> Result<(), Box<dyn Error>> {
    let home = Home::with_instance().await?;
    assert_matches!(home.lima.login("linux").await, Err(LimaError::NotRunning { instance }) if instance == "linux");
    serve(home.leave_processes(process::id(), process::id(), RUNNING).await?);
    let Login { address, port, identity, known_hosts, .. } = home.lima.login("linux").await?;
    let directory = home.instance().await?.directory;
    assert_eq!((address.as_str(), port.get(), known_hosts), ("127.0.0.1", 2222, directory.join("ssh.known_hosts")));
    assert!(fs_err::exists(&identity)?, "{}", identity.display());

    let started = fs_err::metadata(home.file("ha.pid"))?.modified()?;
    fs_err::File::open(home.file("lima.yaml"))?.file().set_modified(started + Duration::from_secs(1))?;
    assert_eq!((home.status().await?, home.plan(&without_an_image()).await?), (Some(Status::Outdated), Change::Restart(Map::new())));
    Ok(())
}

#[rstest]
#[case::agent_accepts_and_does_not_answer(RUNNING, true)]
#[case::agent_starts_beside_an_old_socket("", false)]
#[tokio::test]
async fn an_instance_whose_agent_may_be_alive_is_busy(#[case] event: &str, #[case] is_listening: bool) -> Result<(), Box<dyn Error>> {
    let home = Home::with_instance().await?;
    let listener = home.leave_processes(process::id(), process::id(), event).await?;
    let _listening = is_listening.then_some(listener);
    assert_eq!(home.status().await?, None);
    Ok(())
}

#[rstest]
#[case::the_machine_ended_with_it(false, Status::Stopped)]
#[case::the_machine_outlived_it(true, Status::Orphaned)]
#[tokio::test]
async fn an_instance_without_its_agent_stops_and_leaves_while_the_process_with_the_pid_of_the_agent_lives(
    #[case] outlived: bool,
    #[case] status: Status,
    #[values(async |lima: &Lima, _: &Instance| lima.stop("linux").await, async |lima: &Lima, instance: &Instance| lima.remove(instance).await)] end: impl AsyncFn(
        &Lima,
        &Instance,
    ) -> Result<(), LimaError>,
) -> Result<(), Box<dyn Error>> {
    let home = Home::with_instance().await?;
    let [mut other, mut machine] = [sleeping()?, sleeping()?];
    let [agent, survivor] = [&other, &machine].map(|process| process.id().unwrap_or_default());
    drop(home.leave_processes(agent, if outlived { survivor } else { agent }, RUNNING).await?);
    let instance = home.instance().await?;
    assert_eq!(instance.status, status);
    end(&home.lima, &instance).await?;
    let left = home.lima.instance("linux", LIMIT).await?.map(|instance| instance.status);
    assert_matches!(left, None | Some(Status::Stopped));
    let has_ended = timeout(Duration::from_millis(500), machine.wait()).await.is_ok();
    assert_eq!((other.try_wait()?, has_ended), (None, outlived), "the process with the PID of the agent, and the machine");
    Ok(())
}

// --- [DISCOVERY]

#[rstest]
#[case::missing(None)]
#[case::damaged(Some("cpus: ["))]
#[case::unknown_driver(Some("vmType: abacus"))]
#[tokio::test]
async fn an_unusable_configuration_is_reported_with_the_reason_beside_the_other_instances(#[case] configuration: Option<&str>) -> Result<(), Box<dyn Error>> {
    let home = Home::with_instance().await?;
    let directory = home.directory.path().join("damaged");
    fs_err::create_dir(&directory)?;
    fs_err::write(directory.join("disk"), "data of the guest")?;
    configuration.map(|text| fs_err::write(directory.join("lima.yaml"), text)).transpose()?;
    let instances = home.lima.instances().await?;
    assert_matches!(instances.as_slice(), [Err(LimaError::Invalid { instance, errors }), Ok(Instance { name, .. })] if instance == "damaged" && !errors.is_empty() && name == "linux", "{instances:?}");
    assert_matches!(home.lima.plan("damaged", LIMIT, &without_an_image()).await, Err(LimaError::Invalid { .. }), "creation over the disk of a guest");
    Ok(())
}

#[tokio::test]
async fn capabilities_name_the_driver_a_new_instance_gets() -> Result<(), Box<dyn Error>> {
    let home = Home::new().await?;
    let capabilities = home.lima.capabilities().await?;
    home.apply_without_an_image(&Template { containerd: Some(Containerd { system: false, user: false }), ..without_an_image() }).await?;
    let Instance { driver, allocation, directory, .. } = home.instance().await?;
    assert_eq!((capabilities.drivers.contains(&driver), capabilities.allocation, capabilities.home.join("linux")), (true, allocation, directory));
    Ok(())
}

// --- [DISKS]

#[tokio::test]
async fn a_disk_grows_and_stays_while_an_instance_refers_to_it() -> Result<(), Box<dyn Error>> {
    let home = Home::new().await?;
    let sizes = async || Ok::<_, LimaError>(home.lima.disks().await?.into_iter().map(|Disk { name, size, instance, .. }| (name, size, instance)).collect::<Vec<_>>());
    for gibibytes in [1, 1, 2] {
        home.lima.ensure_disk("data", NonZero::new(gibibytes << 30).ok_or("a size")?).await?;
        assert_eq!(sizes().await?, [("data".to_owned(), gibibytes << 30, None)]);
    }
    assert_matches!(home.lima.ensure_disk("data", const { NonZero::new(1 << 30).unwrap() }).await, Err(LimaError::Command(_)), "a smaller disk");
    home.apply_without_an_image(&Template { additional_disks: vec!["data".to_owned()], ..without_an_image() }).await?;
    assert_matches!(home.lima.remove_disk("data").await, Err(LimaError::DiskInUse { disk }) if disk == "data", "a stopped instance");
    let lock = home.directory.path().join("_disks/data/in_use_by");
    fs_err::os::unix::fs::symlink(home.instance().await?.directory, &lock)?;
    assert_matches!(home.lima.remove_disk("data").await, Err(LimaError::DiskInUse { disk }) if disk == "data", "a running instance");
    fs_err::remove_file(&lock)?;
    home.lima.remove(&home.instance().await?).await?;
    home.lima.remove_disk("data").await?;
    assert_eq!(home.lima.disks().await?, Vec::<Disk>::new());
    Ok(())
}
