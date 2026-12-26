use core::error::Error;
use core::sync::atomic::{AtomicU32, Ordering};
use core::time::Duration;
use std::io;
use std::process::Stdio;
use std::sync::Arc;

use http::{Method, StatusCode};
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, reply};
use zirbana_docker::Docker;
use zirbana_docker_tests::Object;

use crate::support::{home, own, unique};

// --- [VALUES] --------------------------------------------------------------------------

const NAME_SERVER: &str = "registry.k8s.io/coredns/coredns:v1.15.0@sha256:0a9d8c8ddf34347eb59aad9a8784f0710de88d6d112726d11d271f9bc6daca26";

const ENTER: &str = r#"mount --bind "$0" /etc/resolv.conf && exec "$@""#;

const TOKEN: &str =
    "eyJhIjoiMDIzZTEwNWY0ZWNlZjhhZDljYTMxYTgzNzJkMGMzNTMiLCJ0IjoiZjcwZmY5ODUtYTRlZi00NjQzLWJiYmMtNGEwZWQ0ZmM4NDE1IiwicyI6Ik1EQXdNREF3TURBd01EQXdNREF3TURBd01EQXdNREF3TURBd01EQXdNREE9In0=";

const RECORDS: &str = "/client/v4/zones/shop/dns_records";

const WITHIN: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Names {
    shelf: Arc<Shelf>,
    serial: Arc<AtomicU32>,
    folder: Arc<TempDir>,
    address: String,
    zone: &'static str,
}

#[async_trait::async_trait]
impl Cloud for Names {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (path, is_read) = (request.uri().path().to_owned(), *request.method() == Method::GET);
        let shown = |result: &Value| reply(StatusCode::OK, json!({ "success": true, "result": result }).to_string());
        match path.strip_suffix("/connections").filter(|_| is_read) {
            Some(tunnel) => {
                let held = self.held(&format!("{tunnel}/configurations")).await;
                shown(&json!([{ "id": "connector", "config_version": held.get("version"), "conns": [{}] }]))
            }
            None if path.ends_with("/token") => shown(&json!(TOKEN)),
            None => {
                let answer = self.shelf.answer(request).await;
                match self.serve().await {
                    Ok(()) => answer,
                    Err(error) => reply(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
                }
            }
        }
    }

    async fn reset(&self) -> Outcome {
        self.shelf.reset().await?;
        Ok(self.serve().await?)
    }

    fn is_near(&self) -> bool { false }
}

impl Names {
    pub(crate) fn new(zone: &'static str, shelf: Shelf) -> io::Result<Self> {
        let [first, second, third] = UnwrapErr(SysRng).random::<[u8; 3]>();
        let address = format!("127.{first}.{second}.{}", third.clamp(2, 254));
        Ok(Self { shelf: Arc::new(shelf), serial: Arc::new(AtomicU32::new(1)), folder: Arc::new(home()?), address, zone })
    }

    pub(crate) async fn start(&self, docker: &Docker) -> Result<(), Box<dyn Error>> {
        let (Self { address, zone, .. }, name) = (self, unique("name-server"));
        let label = zone.strip_suffix(".test").ok_or("the name server answers below test")?;
        let block = |apex: &str, serves: &str| format!("{apex} {{\n    bind {address}\n    {serves}\n}}\n");
        let blocks = [block("test", "file parent"), block(zone, "file zone {\n        reload 1s\n    }"), block(".", "forward . /etc/resolv.conf")];
        let parent = format!("$TTL 300\n@ SOA ns hostmaster 1 3600 600 86400 60\n@ NS ns\nns A {address}\n{label} NS ns\n");
        let files = [("Corefile", blocks.concat()), ("parent", parent), ("resolv.conf", format!("nameserver {address}\n"))];
        files.iter().try_for_each(|(file, text)| fs_err::write(self.folder.path().join(file), text))?;
        own(docker, &[Object::Named(&name)])?;
        let volume = format!("{}:/names:ro", self.folder.path().display());
        zirbana_docker_tests::docker(&["run", "--detach", "--name", &name, "--network", "host", "--user", "0", "--volume", &volume, "--workdir", "/names", NAME_SERVER], "")?;
        let answers = async {
            while TcpStream::connect((address.as_str(), 53)).await.is_err() {
                sleep(Duration::from_millis(50)).await;
            }
        };
        timeout(WITHIN, answers).await.map_err(|_| format!("no name server answers at {address}: {}", zirbana_docker_tests::docker(&["logs", &name], "").unwrap_or_default()))?;
        Ok(())
    }

    pub(crate) fn entered(&self, engine: &Command) -> Result<Command, Box<dyn Error>> {
        let (stated, mut entered) = (engine.as_std(), Command::new("unshare"));
        entered.args(["--user", "--map-root-user", "--mount", "sh", "-c", ENTER]).arg(self.folder.path().join("resolv.conf")).arg(stated.get_program()).args(stated.get_args());
        entered.env_clear().envs(stated.get_envs().filter_map(|(name, value)| Some((name, value?))));
        entered.current_dir(stated.get_current_dir().ok_or("the engine runs in a checkout")?);
        entered.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        Ok(entered)
    }

    pub(crate) async fn records(&self) -> Vec<Value> { self.held(RECORDS).await.as_array().cloned().unwrap_or_default() }

    pub(crate) async fn held(&self, path: &str) -> Value {
        let answer = self.shelf.answer(Request::builder().uri(path).body(Bytes::new()).unwrap_or_default()).await;
        let answered = str::from_utf8(answer.body()).ok().and_then(|text| text.parse::<Value>().ok());
        answered.and_then(|answered| answered.get("result").cloned()).unwrap_or_default()
    }

    async fn serve(&self) -> io::Result<()> {
        let records = self.records().await;
        let served = records.iter().map(|record| {
            let ttl = record.get("ttl").and_then(Value::as_u64).unwrap_or_default();
            let [name, kind, content] = ["name", "type", "content"].map(|field| text(record, field));
            if is_proxied(record) { format!("{name}. 300 A 104.16.0.1\n") } else { format!("{name}. {ttl} {kind} {content}\n") }
        });
        let (served, zone) = (served.collect::<String>(), self.folder.path().join("zone"));
        let known = fs_err::read_to_string(&zone).unwrap_or_default();
        if known.split_once("\n\n").is_none_or(|(_, listed)| listed != served) {
            let serial = self.serial.fetch_add(1, Ordering::Relaxed);
            fs_err::write(&zone, format!("$TTL 300\n@ SOA ns.test. hostmaster {serial} 3600 600 86400 60\n@ NS ns.test.\n\n{served}"))?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn text<'value>(value: &'value Value, field: &str) -> &'value str { value.get(field).and_then(Value::as_str).unwrap_or_default() }

pub(crate) fn is_proxied(record: &Value) -> bool { record.get("proxied").and_then(Value::as_bool).unwrap_or_default() }
