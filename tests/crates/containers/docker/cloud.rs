use core::iter;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::thread::sleep;

use crate::{docker, named};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Store {
    Seaweedfs,
    Rustfs,
}

// --- [FIXTURES] ------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_millis(100);
const ATTEMPTS: usize = 300;

pub fn cloud() -> io::Result<String> {
    const IMAGE: &str = "motoserver/moto@sha256:9d6a02f85c40484818cece7a5f54cb27ca4a5eabcfe395c8da1462dcd4997219";
    served("zirbana-cloud", 5000, &[IMAGE], &["python", "-c", "import urllib.request; urllib.request.urlopen('http://127.0.0.1:5000/moto-api/')"])
}

pub fn store(kind: Store, id: &str, secret: &str) -> io::Result<String> {
    let (catalog, port) = match kind {
        Store::Seaweedfs => ("seaweedfs", 8333),
        Store::Rustfs => ("rustfs", 9000),
    };
    let mut images: BTreeMap<String, String> = toml::from_str(include_str!("../../../../crates/infrastructure/placement/images.toml")).map_err(io::Error::other)?;
    let image = images.remove(catalog).ok_or_else(|| io::Error::other("the catalog names no such store"))?;
    let (stated, command, asked): ([String; 2], &[&str], &[&str]) = match kind {
        Store::Seaweedfs => (
            [format!("AWS_ACCESS_KEY_ID={id}"), format!("AWS_SECRET_ACCESS_KEY={secret}")],
            &["mini", "-s3", "-ip.bind=0.0.0.0", "-s3.port=8333", "-s3.autoCreateBucket=false", "-s3.iam.readOnly=false"],
            &["wget", "-q", "-O-", "http://127.0.0.1:8333/healthz"],
        ),
        Store::Rustfs => ([format!("RUSTFS_ACCESS_KEY={id}"), format!("RUSTFS_SECRET_KEY={secret}")], &[], &["curl", "-sf", "http://127.0.0.1:9000/health/ready"]),
    };
    let [first, second] = &stated;
    served(&format!("zirbana-{catalog}"), port, &[&["--env", first, "--env", second, &image], command].concat(), asked)
}

fn served(purpose: &str, port: u16, started: &[&str], asked: &[&str]) -> io::Result<String> {
    let name = named(purpose)?;
    let published = format!("127.0.0.1::{port}");
    docker(&[&["run", "--detach", "--name", &name, "--publish", &published], started].concat(), "")?;
    let answers = || docker(&[&["exec", &name], asked].concat(), "").is_ok();
    let mut attempts = iter::repeat_with(answers).take(ATTEMPTS).inspect(|ready| {
        if !ready {
            sleep(PAUSE);
        }
    });
    attempts.any(|ready| ready).ok_or_else(|| io::Error::other(format!("`{name}` did not start")))?;
    Ok(format!("http://{}", docker(&["port", &name, &format!("{port}/tcp")], "")?))
}
