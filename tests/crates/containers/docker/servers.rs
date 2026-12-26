use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader};
use std::process::{Command, Stdio};

use crate::{docker, named};

// --- [VALUES] --------------------------------------------------------------------------

const CLOUD: &str = "ghcr.io/getmoto/motoserver@sha256:9d6a02f85c40484818cece7a5f54cb27ca4a5eabcfe395c8da1462dcd4997219";
const REGISTRY: &str = "public.ecr.aws/docker/library/registry:3@sha256:b16f50434f3fc0f545c4b340b166b0d80f229c027859729bff1407396d006586";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Store {
    Seaweedfs,
    Rustfs,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn cloud() -> io::Result<String> { Ok(format!("http://{}", serving("zirbana-cloud", 5000, &[CLOUD], "Running on")?)) }

pub fn registry(users: Option<&str>) -> io::Result<String> {
    const SERVE: &str = r#"printf '%s\n' "$USERS" > /users && exec registry serve /etc/distribution/config.yml"#;
    const PASSWORDS: [&str; 4] = ["--env=REGISTRY_AUTH=htpasswd", "--env=REGISTRY_AUTH_HTPASSWD_REALM=apps", "--env=REGISTRY_AUTH_HTPASSWD_PATH=/users", "--entrypoint=sh"];
    let stated = users.map(|users| format!("--env=USERS={users}"));
    let options = stated.as_ref().map_or_else(|| vec![REGISTRY], |stated| [&[stated.as_str()], &PASSWORDS[..], &[REGISTRY, "-c", SERVE]].concat());
    serving("zirbana-registry", 5000, &options, "listening on")
}

pub fn store(kind: Store, id: &str, secret: &str) -> io::Result<String> {
    let images: BTreeMap<String, String> = toml::from_str(include_str!("../../../../crates/infrastructure/placement/images.toml")).map_err(io::Error::other)?;
    let image = |name: &str| images.get(name).ok_or_else(|| io::Error::other(format!("missing {name} image in placement catalog")));
    let credentials = |access_key: &str, secret_key: &str| [format!("--env={access_key}={id}"), format!("--env={secret_key}={secret}")];
    let address = match kind {
        Store::Seaweedfs => {
            let [access_key, secret_key] = credentials("AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY");
            let options = [access_key.as_str(), &secret_key, image("seaweedfs")?];
            let command = ["mini", "-s3", "-ip.bind=0.0.0.0", "-s3.port=8333", "-master.volumeSizeLimitMB=64", "-s3.autoCreateBucket=false", "-s3.allowedOrigins=", "-s3.iam.readOnly=false"];
            serving("zirbana-seaweedfs", 8333, &[options.as_slice(), &command].concat(), "components are running and ready")
        }
        Store::Rustfs => {
            let [access_key, secret_key] = credentials("RUSTFS_ACCESS_KEY", "RUSTFS_SECRET_KEY");
            let name = started("zirbana-rustfs", 9000, &[&access_key, &secret_key, image("rustfs")?])?;
            docker(&["exec", &name, "curl", "-sf", "--retry", "60", "--retry-all-errors", "--retry-delay", "1", "http://127.0.0.1:9000/health/ready"], "")?;
            docker(&["port", &name, "9000/tcp"], "")
        }
    };
    Ok(format!("http://{}", address?))
}

fn started(purpose: &str, port: u16, options: &[&str]) -> io::Result<String> {
    let (name, published) = (named(purpose)?, format!("127.0.0.1::{port}"));
    docker(&[&["run", "--detach", "--name", &name, "--publish", &published], options].concat(), "")?;
    Ok(name)
}

fn serving(purpose: &str, port: u16, options: &[&str], ready: &str) -> io::Result<String> {
    let name = started(purpose, port, options)?;
    let mut following = Command::new("sh").args(["-c", r#"exec docker logs --follow "$1" 2>&1"#, "sh", &name]).stdout(Stdio::piped()).spawn()?;
    let output = following.stdout.take().ok_or_else(|| io::Error::other("the log opened no stream"))?;
    let found = BufReader::new(output).lines().find(|line| line.as_ref().is_ok_and(|line| line.contains(ready))).transpose();
    following.kill()?;
    following.wait()?;
    found?.ok_or_else(|| io::Error::other(format!("{name} ended before it was {ready}")))?;
    docker(&["port", &name, &format!("{port}/tcp")], "")
}
