use core::iter;
use core::time::Duration;
use std::io;
use std::thread::sleep;

use crate::{docker, named};

// --- [FIXTURES] ------------------------------------------------------------------------

const IMAGE: &str = "motoserver/moto@sha256:9d6a02f85c40484818cece7a5f54cb27ca4a5eabcfe395c8da1462dcd4997219";
const PAUSE: Duration = Duration::from_millis(100);
const ATTEMPTS: usize = 300;

pub fn cloud() -> io::Result<String> {
    let name = named("zirbana-cloud")?;
    docker(&["run", "--detach", "--name", &name, "--publish", "127.0.0.1::5000", IMAGE], "")?;
    let answers = || docker(&["exec", &name, "python", "-c", "import urllib.request; urllib.request.urlopen('http://127.0.0.1:5000/moto-api/')"], "").is_ok();
    let mut attempts = iter::repeat_with(answers).take(ATTEMPTS).inspect(|ready| {
        if !ready {
            sleep(PAUSE);
        }
    });
    attempts.any(|ready| ready).ok_or_else(|| io::Error::other("the cloud did not start"))?;
    Ok(format!("http://{}", docker(&["port", &name, "5000/tcp"], "")?))
}
