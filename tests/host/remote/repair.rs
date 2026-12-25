use core::error::Error;
use core::net::SocketAddr;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Output;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use hyper::{Method, Uri};
use rstest::rstest;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::process::Command;
use tokio::time::timeout;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_deployment::state::DeploymentIdentity;
use zirbana_docker::Label;
use zirbana_docker_tests::{Store, docker, store};
use zirbana_faults::{Broken, Fault, Line, sweep, wire};
use zirbana_object_storage::{AccessKey, AddressingStyle, ObjectStorage};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_state::Holder;

use crate::support::machine::{Machine, WITHIN, answering, app, routed, with};
use crate::support::{BUSYBOX, unique};

// --- [VALUES] --------------------------------------------------------------------------

const ARCHIVES: AccessKey<'static> = AccessKey { id: "archives", secret: "archives-secret", session_token: None };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Unlocked {
    removed: Vec<Holder>,
}

#[derive(Debug, Deserialize)]
struct Repaired {
    pending: Option<DeploymentIdentity>,
    resources: BTreeMap<String, Result<(), String>>,
}

#[derive(Debug, Deserialize)]
struct Backups {
    archives: Vec<Archive>,
}

#[derive(Debug, Deserialize)]
struct Archive {
    id: String,
}

#[derive(Debug, Clone, Copy)]
enum Ending {
    Killed,
    WithoutDocker,
}

impl Ending {
    const fn fault(self) -> Fault {
        match self {
            Self::Killed => Fault::KilledAfter,
            Self::WithoutDocker => Fault::Dropped,
        }
    }

    const fn claims(self) -> &'static [&'static str] {
        match self {
            Self::Killed => &["apply production"],
            Self::WithoutDocker => &[],
        }
    }

    async fn leaves_open(self, machine: &Machine, line: &Line) -> Result<bool, Box<dyn Error>> {
        match self {
            Self::Killed => Ok(line.until_killed(machine.engine(&["apply", "production"]).output()).await.is_none()),
            Self::WithoutDocker => {
                let mut applying = pin!(machine.apply());
                match line.until_killed(&mut applying).await {
                    Some(_) => Ok(false),
                    None => {
                        machine.disconnect()?;
                        let report = applying.await?;
                        assert!(!report.failures.is_empty(), "the run ended without Docker and reports no failure: {report:?}");
                        Ok(true)
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Disk {
    Proxy,
    Daemons,
}

impl Disk {
    fn folder(self) -> String {
        match self {
            Self::Proxy => "/var/lib/traefik".to_owned(),
            Self::Daemons => EngineHome::System.path(Location::Data).display().to_string(),
        }
    }

    fn bound(self, machine: &Machine) -> io::Result<String> {
        match self {
            Self::Proxy => {
                let (label, volume) = (format!("--label={}={}", NAMESPACE.key(Label::Project), machine.project.name), machine.project.container_name("ingress.proxy.state"));
                docker(&["volume", "create", &label, "--opt=type=tmpfs", "--opt=device=tmpfs", "--opt=o=size=256k", &volume], "")
            }
            Self::Daemons => self.run(machine, &format!("mkdir -p {0} && mount -t tmpfs -o size=256k tmpfs {0}", self.folder())),
        }
    }

    fn run(self, machine: &Machine, script: &str) -> io::Result<String> {
        match self {
            Self::Proxy => docker(&["exec", &machine.project.container_name("ingress.proxy"), "sh", "-c", script], ""),
            Self::Daemons => machine.exec(&["sh", "-c", script]),
        }
    }

    async fn serves(self, machine: &Machine) -> Result<String, Box<dyn Error>> {
        match self {
            Self::Proxy => Ok(machine.served("example.org").await?),
            Self::Daemons => {
                let process = format!("systemctl show --property=MainPID --value {}agent.service", service_prefix(&machine.project));
                Ok(machine.exec(&["sh", "-c", &format!(r"tr '\0' '\n' < /proc/$({process})/cmdline | tail -n 1")])?)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn answered<T: DeserializeOwned>(mut command: Command) -> Result<(bool, T), Box<dyn Error>> {
    let Output { status, stdout, stderr } = timeout(WITHIN, command.output()).await??;
    let answer = zirbana::decoding::read(&stdout).map_err(|error| format!("{status}, {error}: {}{}", String::from_utf8_lossy(&stderr), String::from_utf8_lossy(&stdout)))?;
    Ok((status.success(), answer))
}

fn changes_a_container(method: &Method, uri: &Uri) -> bool {
    let is_named = uri.query().is_some_and(|query| query.starts_with("name="));
    ![Method::GET, Method::HEAD].contains(method) && (is_named || ["/archive", "/stop"].iter().any(|change| uri.path().ends_with(change)))
}

fn release(machine: &Machine, word: &str) -> io::Result<()> {
    let beside = json!({ "id": "container:beside", "image": BUSYBOX, "command": ["sleep", "infinity"], "env": { "VERSION": word }, "keep": { "stop": { "signal": "KILL" } } });
    let environment = with(routed("app:web/process:serve"), &json!({ "containers": [beside], "place": [{ "workload": "app:web/process:serve", "on": "machine:web" }] }));
    machine.define(&json!([app("web", &json!({}), &json!({ "serve": answering(word) }))]), &environment)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::by_a_killed_controller(Ending::Killed)]
#[case::by_docker_going_away(Ending::WithoutDocker)]
#[tokio::test]
async fn a_release_left_open_at_any_change_is_named_by_a_repair_that_creates_nothing_and_finished_by_the_next_apply(#[case] ending: Ending) -> Result<(), Broken<Box<dyn Error>>> {
    let idle = Mutex::new(Vec::<(Machine, String)>::new());
    let swept = sweep(ending.fault(), 4, async |line: &Arc<Line>| {
        let held = idle.lock().pop();
        let (machine, former) = match held {
            Some(held) => held,
            None => {
                let (machine, first) = (Machine::start("repair").await?, unique("version"));
                release(&machine, &first)?;
                machine.converge().await?;
                (machine, first)
            }
        };
        let next = unique("version");
        release(&machine, &next)?;
        machine.through(line, changes_a_container)?;
        if !ending.leaves_open(&machine, line).await? {
            return Ok(());
        }
        let during = machine.served("example.org").await?;
        machine.through(&Arc::new(Line::intact()), |_, _| false)?;

        let (_, Unlocked { removed }) = answered(machine.engine(&["state", "unlock", "--json", "production"])).await?;
        assert_eq!(removed.iter().map(|holder| holder.command.as_str()).collect::<Vec<_>>(), ending.claims(), "the claims that were left");
        let ((is_settled, repaired), changed) = machine.changes(answered::<Repaired>(machine.engine(&["state", "repair", "--json", "production"]))).await?;
        let unsettled = repaired.resources.iter().filter(|(address, outcome)| outcome.is_err() && *address != "app:web/release").collect::<Vec<_>>();
        assert_eq!((is_settled, repaired.pending.is_some(), unsettled), (false, true, Vec::new()), "the release alone is left to the next apply: {repaired:?}");
        let created = changed.into_iter().filter(|event| event.starts_with("create ")).collect::<Vec<_>>();
        assert_eq!(created, Vec::<String>::new(), "a repair creates no container");
        let served = [during, machine.served("example.org").await?];
        assert!(served.iter().all(|word| [&former, &next].contains(&word)), "the route answers {served:?} before and after the repair, not {former} or {next}");

        let applied = machine.apply().await?;
        assert_eq!((applied.release, applied.failures, applied.withheld), (repaired.pending, Vec::new(), BTreeMap::new()), "the next apply finishes the release the repair named");
        let running = machine.running().await?;
        assert_eq!((machine.served("example.org").await?, running.keys().map(String::as_str).collect::<Vec<_>>()), (next.clone(), vec!["app.web.serve.1", "beside", "ingress.proxy"]));
        idle.lock().push((machine, next));
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map(drop)
}

#[tokio::test]
async fn a_backup_killed_at_any_request_is_settled_by_a_repair_that_keeps_every_archive_and_no_part_of_another() -> Result<(), Box<dyn Error>> {
    const BUCKET: &str = "archives";
    const REGION: &str = "us-east-1";
    let (machine, endpoint) = (Machine::start("archive").await?, store(Store::Seaweedfs, ARCHIVES.id, ARCHIVES.secret)?);
    let upstream = endpoint.trim_start_matches("http://").parse::<SocketAddr>()?;
    let storage = ObjectStorage::compatible(&endpoint, REGION, ARCHIVES, AddressingStyle::Path);
    storage.s3().create_bucket().bucket(BUCKET).send().await?;
    let rows = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table note as select gen_random_uuid() as word from generate_series(1, 2000000)""#;
    let processes = json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } }, "fill": { "entry": ["sh", "-c", rows], "run": "release" } });
    let source = json!({ "image": { "reference": ServiceEngine::Postgres.image().to_string() } });
    let apps = json!([{ "id": "app:shop", "source": source, "resources": { "db": { "postgres": {} } }, "processes": processes }]);
    machine.define(&apps, &json!({}))?;
    machine.converge().await?;

    let engine = |arguments: &[&str]| {
        let mut command = machine.engine(arguments);
        command.envs([("S3_ACCESS_KEY_ID", ARCHIVES.id), ("S3_SECRET_ACCESS_KEY", ARCHIVES.secret)]);
        command
    };
    let archives = async |request: &str| -> Result<BTreeSet<String>, Box<dyn Error>> {
        let (is_complete, Backups { archives }) = answered(engine(&["backup", request, "--json", "production"])).await?;
        assert!(is_complete, "`backup {request}` answers {archives:?} and fails");
        Ok(archives.into_iter().map(|archive| archive.id).collect())
    };
    let swept = sweep(Fault::Dropped, 1, async |line: &Arc<Line>| {
        let (address, _relay) = wire::http_over_tcp(upstream, line, |_, _| true).await?;
        let declared = json!({ "s3Compatible": { "bucket": BUCKET, "endpoint": format!("http://{address}"), "region": REGION } });
        machine.define(&apps, &json!({ "backup": { "store": declared } }))?;
        if line.until_killed(engine(&["backup", "create", "production"]).output()).await.is_some() {
            return Ok(());
        }
        let stored = archives("list").await?;
        let (is_settled, repaired) = answered::<Repaired>(engine(&["state", "repair", "--json", "production"])).await?;
        assert_eq!((is_settled, repaired.resources.get("app:shop/database:db/backup")), (true, Some(&Ok(()))), "{repaired:?}");
        let unfinished = storage.s3().list_multipart_uploads().bucket(BUCKET).send().await?;
        assert_eq!((archives("list").await?, unfinished.uploads().len()), (stored.clone(), 0), "archives and unfinished uploads after the repair");

        let made = archives("create").await?;
        assert_eq!((made.len(), &archives("list").await? - &stored), (1, made), "the next backup is an archive of its own");
        Ok::<_, Box<dyn Error>>(())
    });
    let cuts = swept.await.map_err(|broken| broken.to_string())?;
    assert!(cuts > 2, "the archive went up whole in {cuts} requests, so no kill left a part behind");
    Ok(())
}

#[rstest]
#[case::under_the_routes(Disk::Proxy)]
#[case::under_the_daemons(Disk::Daemons)]
#[tokio::test]
async fn a_release_that_meets_a_full_disk_names_it_keeps_what_served_and_finishes_once_there_is_room(#[case] disk: Disk) -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("full").await?;
    let define = |version: &str| {
        let environment = with(routed("app:web/process:serve"), &json!({ "daemons": [{ "id": "daemon:agent", "command": ["sleep", version] }] }));
        machine.define(&json!([app("web", &json!({}), &json!({ "serve": answering(version) }))]), &environment)
    };
    let ([former, next], filler) = (["3601", "3602"], format!("{}/filler", disk.folder()));
    disk.bound(&machine)?;
    define(former)?;
    machine.converge().await?;
    assert_eq!(disk.serves(&machine).await?, former);

    disk.run(&machine, &format!("! dd if=/dev/zero of={filler} bs=4k count=128 2>/dev/null"))?;
    define(next)?;
    let report = machine.apply().await?;
    assert!(report.failures.iter().any(|failure| failure.to_ascii_lowercase().contains("no space left on device")), "no failure names the full disk: {report:?}");
    assert_eq!(disk.serves(&machine).await?, former, "what served before the disk was full");

    disk.run(&machine, &format!("rm {filler}"))?;
    machine.converge().await?;
    assert_eq!(disk.serves(&machine).await?, next);
    Ok(())
}
