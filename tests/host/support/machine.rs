use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, io};

use bollard::models::ContainerSummaryStateEnum::RUNNING;
use bollard::models::ExecConfig;
use hyper::{Method, Uri};
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use tokio_util::task::AbortOnDropHandle;
use zirbana::literal;
use zirbana::names::Name;
use zirbana_deployment::ownership::{NAMESPACE, project};
use zirbana_docker::{Docker, DockerError, Host, Label, Project};
use zirbana_docker_tests::{Object, docker as native};
use zirbana_faults::{Line, wire};

use crate::support::endpoint::local_docker;
use crate::support::{BUSYBOX, ENGINE, home, own, unique};

// --- [VALUES] --------------------------------------------------------------------------

const IMAGE: &str = "FROM public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends iproute2 openssh-server systemd-sysv \\
    && ln -s /dev/null /etc/systemd/system/systemd-sysctl.service && echo 'L /run/docker.sock - - - - /srv/relay/docker.sock' > /etc/tmpfiles.d/docker.conf
STOPSIGNAL SIGRTMIN+3
CMD [\"/sbin/init\"]
";

pub(crate) const WITHIN: Duration = Duration::from_mins(2);

// --- [TYPES] ---------------------------------------------------------------------------

type Relay = AbortOnDropHandle<io::Result<()>>;

pub(crate) struct Machine {
    pub(crate) docker: Docker,
    pub(crate) project: Project,
    container: String,
    author: TempDir,
    folder: TempDir,
    backend: Name,
    connection: Value,
    key: String,
    relay: Mutex<Option<Relay>>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Report {
    pub(crate) withheld: BTreeMap<String, BTreeSet<String>>,
    pub(crate) failures: Vec<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Machine {
    pub(crate) async fn start(purpose: &str) -> Result<Self, Box<dyn Error>> {
        const SSH: u16 = 2222;
        let (docker, folder, backend) = (local_docker().await?, home()?, Name::try_new(unique(purpose))?);
        let (project, container) = (project(&backend, &literal!(Name, "production")), unique("release-machine"));
        own(&docker, &[Object::Named(&container), Object::Image(&container), Object::Labelled(&NAMESPACE.key(Label::Project), &project.name)])?;
        let [user, sshd, relay] = ["home", "sshd", "relay"].map(|part| folder.path().join(part));
        [&user, &sshd, &relay].into_iter().try_for_each(fs_err::create_dir)?;
        let [host, login] = [PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?, PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?];
        host.write_openssh_file(sshd.join("host"), LineEnding::LF)?;
        fs_err::write(sshd.join("authorized"), login.public_key().to_openssh()?)?;
        let [third, second, first] = UnwrapErr(SysRng).random::<[u8; 3]>();
        let address = format!("127.{first}.{second}.{}", third.max(2));
        let settings = format!("ListenAddress {address}:{SSH}\nHostKey /etc/ssh/sshd_config.d/host\nAuthorizedKeysFile /etc/ssh/sshd_config.d/authorized\nStrictModes no\nUsePAM no\nMaxSessions 60\n");
        fs_err::write(sshd.join("machine.conf"), settings)?;
        let mounts = [format!("--volume={}:/etc/ssh/sshd_config.d:ro", sshd.display()), format!("--volume={}:/srv/relay", relay.display())];
        native(&["build", "--quiet", "--tag", &container, "-"], IMAGE)?;
        native(
            &[
                "run",
                "--detach",
                "--privileged",
                "--cgroupns=private",
                "--tmpfs=/run",
                "--network=host",
                "--env=container=docker",
                "--volume=/var/lib/docker",
                "--name",
                &container,
                &mounts[0],
                &mounts[1],
                &container,
            ],
            "",
        )?;
        timeout(WITHIN, async {
            while TcpStream::connect((address.as_str(), SSH)).await.is_err() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        let connection = json!({ "capacity": { "ssh": { "host": address, "port": SSH } }, "connection": { "host": { "hostKey": host.public_key().to_openssh()? } } });
        let author = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
        let machine = Self { docker, project, container, author, folder, backend, connection, key: login.to_openssh(LineEnding::LF)?.to_string(), relay: Mutex::default() };
        machine.through(&Arc::new(Line::intact()), |_, _| false)?;
        Ok(machine)
    }

    pub(crate) fn through(&self, line: &Arc<Line>, is_effect: fn(&Method, &Uri) -> bool) -> Result<(), Box<dyn Error>> {
        let Host::Socket(engine) = self.docker.host() else { return Err("the machine needs a local Docker socket".into()) };
        let socket = self.folder.path().join("relay/docker.sock");
        let mut relay = self.relay.lock().unwrap_or_else(PoisonError::into_inner);
        if relay.take().is_some() {
            fs_err::remove_file(&socket)?;
        }
        *relay = Some(wire::http(&socket, engine, line, is_effect)?);
        Ok(())
    }

    pub(crate) fn named(&self, id: &str) -> Value {
        let mut machine = self.connection.clone();
        machine["id"] = json!(id);
        machine
    }

    pub(crate) fn define(&self, apps: &Value, environment: &Value) -> io::Result<()> {
        let mut production = json!({ "id": "environment:production", "machines": [self.named("machine:web")] });
        production.as_object_mut().into_iter().for_each(|fields| fields.extend(environment.as_object().cloned().unwrap_or_default()));
        let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.backend, "apps": apps, "environments": [production] });
        fs_err::write(self.author.path().join("backend.ts"), format!("export default {document};\n"))
    }

    pub(crate) fn engine(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(ENGINE);
        command
            .env_clear()
            .envs(env::var_os("PATH").map(|path| ("PATH", path)))
            .env("HOME", self.folder.path().join("home"))
            .env("DOCKER_HOST", format!("unix://{}", self.path("absent.sock").display()))
            .envs(["ZIRBANA_MACHINE_WEB_KEY", "ZIRBANA_MACHINE_EDGE_KEY"].map(|variable| (variable, &self.key)))
            .current_dir(&self.author)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

    pub(crate) async fn apply(&self) -> Result<Report, Box<dyn Error>> {
        let Output { stdout, stderr, .. } = timeout(WITHIN, self.engine(&["apply", "--json", "production"]).output()).await??;
        Ok(zirbana::decoding::read(&stdout).map_err(|error| format!("{error}: {}{}", String::from_utf8_lossy(&stderr), String::from_utf8_lossy(&stdout)))?)
    }

    pub(crate) async fn converge(&self) -> Result<(), Box<dyn Error>> {
        let Report { withheld, failures, .. } = self.apply().await?;
        (failures.is_empty() && withheld.is_empty()).ok_or_else(|| format!("{failures:?} hold back {withheld:?}").into())
    }

    pub(crate) async fn running(&self) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
        let listed = self.docker.project_containers(&self.project).await?.into_iter().filter(|held| held.state == Some(RUNNING));
        let prefix = self.project.container_name("");
        let named = listed.map(|held| Some((held.names?.into_iter().next()?.trim_start_matches('/').trim_start_matches(&prefix).to_owned(), held.id?)));
        Ok(named.collect::<Option<_>>().ok_or("Docker omitted a container's name or ID")?)
    }

    pub(crate) async fn served(&self, host: &str) -> Result<String, DockerError> {
        let command = ["wget", "-qO-", "--header", &format!("Host: {host}"), "http://127.0.0.1:8081/"].map(str::to_owned);
        let answer = self.docker.output(&self.project.container_name("ingress.proxy"), ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await?;
        Ok(String::from_utf8_lossy_owned(answer))
    }

    pub(crate) fn changes(&self, since: SystemTime) -> Result<String, Box<dyn Error>> {
        let [since, until] = [since, SystemTime::now()].map(|at| at.duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_secs_f64().to_string()));
        let label = format!("label={}={}", NAMESPACE.key(Label::Project), self.project.name);
        let printed = native(&["events", "--since", &since?, "--until", &until?, "--filter", "type=container", "--filter", &label, "--format", "{{.Action}} {{.Actor.Attributes.name}}"], "")?;
        Ok(printed.lines().filter(|event| !event.starts_with("exec_") && !event.starts_with("health_status")).collect::<Vec<_>>().join("\n"))
    }

    pub(crate) fn exec(&self, command: &[&str]) -> io::Result<String> { native(&[&["exec", self.container.as_str()], command].concat(), "") }
}

pub(crate) fn app(name: &str, resources: &Value, processes: &Value) -> Value {
    json!({ "id": format!("app:{name}"), "source": { "image": { "reference": BUSYBOX } }, "resources": resources, "processes": processes })
}

pub(crate) fn answering(word: &str) -> Value {
    json!({ "entry": ["sh", "-c", format!("mkdir /www && printf {word} > /www/index.html && exec httpd -f -p 8080 -h /www")], "port": 8080, "keep": { "ready": { "http": "/" } } })
}

pub(crate) fn routed(process: &str) -> Value {
    json!({
        "zone": { "cloudflare.zone": { "id": "zone:example.org" } }, "ingress": { "machine": "machine:web" },
        "routes": [{ "target": process, "visibility": "private" }], "place": [{ "workload": process, "on": "machine:web", "replicas": 2 }]
    })
}
