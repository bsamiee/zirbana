use std::io::{self, BufRead, BufReader};
use std::process::{Command, Stdio};

use crate::{docker, named};

// --- [VALUES] --------------------------------------------------------------------------

const CLOUD: &str = "motoserver/moto@sha256:9d6a02f85c40484818cece7a5f54cb27ca4a5eabcfe395c8da1462dcd4997219";
const REGISTRY: &str = "public.ecr.aws/docker/library/registry:3@sha256:b16f50434f3fc0f545c4b340b166b0d80f229c027859729bff1407396d006586";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn cloud() -> io::Result<String> { Ok(format!("http://{}", serving("zirbana-cloud", &[CLOUD], "Running on")?)) }

pub fn registry(users: Option<&str>) -> io::Result<String> {
    const LISTENING: &str = "listening on";
    const SERVE: &str = r#"printf '%s\n' "$USERS" > /users && exec registry serve /etc/distribution/config.yml"#;
    match users {
        None => serving("zirbana-registry", &[REGISTRY], LISTENING),
        Some(users) => {
            let stated = format!("USERS={users}");
            let options =
                ["--env", &stated, "--env=REGISTRY_AUTH=htpasswd", "--env=REGISTRY_AUTH_HTPASSWD_REALM=apps", "--env=REGISTRY_AUTH_HTPASSWD_PATH=/users", "--entrypoint=sh", REGISTRY, "-c", SERVE];
            serving("zirbana-registry", &options, LISTENING)
        }
    }
}

fn serving(purpose: &str, options: &[&str], ready: &str) -> io::Result<String> {
    let name = named(purpose)?;
    docker(&[&["run", "--detach", "--name", &name, "--publish", "127.0.0.1::5000"], options].concat(), "")?;
    let mut following = Command::new("sh").args(["-c", r#"exec docker logs --follow "$1" 2>&1"#, "sh", &name]).stdout(Stdio::piped()).spawn()?;
    let output = following.stdout.take().ok_or_else(|| io::Error::other("the log opened no stream"))?;
    let found = BufReader::new(output).lines().find(|line| line.as_ref().is_ok_and(|line| line.contains(ready))).transpose();
    following.kill()?;
    following.wait()?;
    found?.ok_or_else(|| io::Error::other(format!("{name} ended before it was {ready}")))?;
    docker(&["port", &name, "5000/tcp"], "")
}
