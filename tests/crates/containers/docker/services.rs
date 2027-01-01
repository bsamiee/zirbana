use core::error::Error;
use core::time::Duration;
use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::{Command, Output};
use std::sync::Arc;
use std::thread::sleep;

use http::Request;
use object_store::azure::{AzureAccessKey, AzureAuthorizer, AzureCredential, MicrosoftAzureBuilder};
use object_store::client::{HttpConnector, HttpRequestBody, ReqwestConnector};
use object_store::{ClientOptions, ObjectStore};
use tokio::time::Instant;

use crate::{docker, image, unique_name};

// --- [VALUES] --------------------------------------------------------------------------

pub const AZURITE_ACCOUNT: &str = "devstoreaccount1";
pub const AZURITE_KEY: &str = "Eby8vdM02xNOcqFlqUwJPLlmEtlCDXJ1OUzFT50uSRZ6IFsuFq2UVErCz4I6tq/K1SZFPTOtr/KBHBeksoGMGw==";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Service {
    pub container: String,
    pub address: String,
    pub port: u16,
}

impl Service {
    pub fn azurite() -> io::Result<Self> { Self::start("azurite", 10_000, &[], &["azurite-blob", "--blobHost", "0.0.0.0", "--skipApiVersionCheck", "--inMemoryPersistence"], "/") }
    pub fn moto() -> io::Result<Self> { Self::start("moto", 5000, &[], &[], "/") }
    pub fn zot() -> io::Result<Self> { Self::start("zot", 5000, &[], &[], "/") }

    pub fn pebble(resolver: &str, configuration: &str, options: &[&str]) -> io::Result<Self> {
        let settings = ["--env=PEBBLE_VA_NOSLEEP=1", "--env=PEBBLE_AUTHZREUSE=0", "--env=PEBBLE_WFE_NONCEREJECT=5"];
        Self::start("pebble", 14_000, &[&settings[..], options].concat(), &["-strict", "-config", configuration, "-dnsserver", resolver], "/dir")
    }

    pub fn registry(users: Option<&str>) -> io::Result<Self> {
        const SERVE: &str = r#"printf '%s\n' "$USERS" > /users && exec registry serve /etc/distribution/config.yml"#;
        const PASSWORDS: [&str; 4] = ["--env=REGISTRY_AUTH=htpasswd", "--env=REGISTRY_AUTH_HTPASSWD_REALM=apps", "--env=REGISTRY_AUTH_HTPASSWD_PATH=/users", "--entrypoint=sh"];
        let users = users.map(|users| format!("--env=USERS={users}"));
        let (passwords, command) = users.as_deref().map_or_default(|users| ([&[users], &PASSWORDS[..]].concat(), vec!["-c", SERVE]));
        Self::start("registry", 5000, &[&["--env=REGISTRY_STORAGE_DELETE_ENABLED=true"], passwords.as_slice()].concat(), &command, "/")
    }

    pub fn rustfs(id: &str, secret: &str) -> io::Result<Self> {
        let key = [format!("--env=RUSTFS_ACCESS_KEY={id}"), format!("--env=RUSTFS_SECRET_KEY={secret}")];
        Self::start("rustfs", 9000, &key.each_ref().map(String::as_str), &[], "/health/ready")
    }

    pub fn seaweedfs(id: &str, secret: &str) -> io::Result<Self> {
        let key = [format!("--env=AWS_ACCESS_KEY_ID={id}"), format!("--env=AWS_SECRET_ACCESS_KEY={secret}")];
        let command = ["mini", "-s3", "-ip.bind=0.0.0.0", "-s3.port=8333", "-master.volumeSizeLimitMB=64", "-s3.autoCreateBucket=false", "-s3.allowedOrigins=", "-s3.iam.readOnly=false"];
        Self::start("seaweedfs", 8333, &key.each_ref().map(String::as_str), &command, "/healthz")
    }

    fn start(name: &str, port: u16, options: &[&str], command: &[&str], ready: &str) -> io::Result<Self> {
        let container = unique_name(&format!("zirbana-{name}"))?;
        docker(&[&["run", "--detach", "--name", &container, "--publish", &format!("127.0.0.1::{port}")], options, &[image(name)?.as_str()], command].concat(), "")?;
        let address = docker(&["port", &container, &format!("{port}/tcp")], "")?;
        Self { container, address, port }.wait_ready(ready)
    }

    pub fn url(&self) -> String { format!("http://{}", self.address) }

    pub async fn blobs(&self, container: &str) -> Result<Arc<dyn ObjectStore>, Box<dyn Error>> {
        let endpoint = format!("{}/{AZURITE_ACCOUNT}", self.url());
        let mut creation = Request::put(format!("{endpoint}/{container}?restype=container")).header("content-length", "0").body(HttpRequestBody::empty())?;
        AzureAuthorizer::new(&AzureCredential::AccessKey(AzureAccessKey::try_new(AZURITE_KEY)?), AZURITE_ACCOUNT).try_authorize(&mut creation)?;
        let status = ReqwestConnector::default().connect(&ClientOptions::new().with_allow_http(true))?.execute(creation).await?.status();
        status.is_success().ok_or_else(|| format!("Azurite answered {status} to a new container"))?;
        let store = MicrosoftAzureBuilder::new().with_account(AZURITE_ACCOUNT).with_access_key(AZURITE_KEY).with_container_name(container);
        Ok(Arc::new(store.with_endpoint(endpoint).with_allow_http(true).build()?))
    }

    fn wait_ready(self, path: &str) -> io::Result<Self> {
        let deadline = Instant::now() + Duration::from_mins(1);
        loop {
            match self.status(path) {
                Ok(100..500) => break Ok(self),
                Ok(_) | Err(_) if Instant::now() < deadline => sleep(Duration::from_millis(10)),
                answer => break Err(io::Error::other(format!("{} never got ready. GET {path} gave {answer:?}, and it logged:\n{}", self.container, self.logs()?))),
            }
        }
    }

    fn status(&self, path: &str) -> io::Result<u16> {
        let (mut stream, mut line) = (TcpStream::connect(&self.address)?, String::new());
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        write!(stream, "GET {path} HTTP/1.1\r\nhost: {}\r\nconnection: close\r\n\r\n", self.address)?;
        BufReader::new(stream).read_line(&mut line)?;
        line.split(' ').nth(1).and_then(|status| status.parse().ok()).ok_or_else(|| io::Error::other(format!("no HTTP status in {line:?}")))
    }

    fn logs(&self) -> io::Result<String> {
        let Output { stdout, stderr, .. } = Command::new("docker").args(["logs", "--tail", "50", &self.container]).output()?;
        Ok([stdout, stderr].map(|stream| String::from_utf8_lossy(&stream).into_owned()).concat())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn buildkit(options: &[&str], command: &[&str]) -> io::Result<String> {
    let name = unique_name("zirbana-buildkit")?;
    docker(&[&["run", "--detach", "--privileged", "--name", &name], options, &[image("buildkit")?.as_str(), "--addr=unix:///run/buildkit/buildkitd.sock"], command].concat(), "")?;
    docker(&["exec", &name, "buildctl", "--wait", "debug", "workers"], "")?;
    Ok(name)
}

pub async fn azurite(container: &str) -> Result<Arc<dyn ObjectStore>, Box<dyn Error>> { Service::azurite()?.blobs(container).await }
