use core::error::Error;
use core::iter;
use core::time::Duration;
use std::process::Command;
use std::{io, thread};

use uuid::Uuid;
use zirbana_accounts::Location;
use zirbana_accounts::aws::{Account, Credential, connect};

// --- [FIXTURES] ------------------------------------------------------------------------

const IMAGE: &str = "motoserver/moto@sha256:9d6a02f85c40484818cece7a5f54cb27ca4a5eabcfe395c8da1462dcd4997219";
const PAUSE: Duration = Duration::from_millis(100);
const ATTEMPTS: usize = 300;

pub(crate) struct Cloud {
    name: String,
}

impl Drop for Cloud {
    fn drop(&mut self) { drop(docker(&["rm", "--force", &self.name])); }
}

impl Cloud {
    pub(crate) async fn start() -> Result<(Self, Account), Box<dyn Error>> {
        let cloud = Self { name: format!("zirbana-virtual-networks-{}", Uuid::new_v4().simple()) };
        docker(&["run", "--detach", "--name", &cloud.name, "--publish", "127.0.0.1::5000", IMAGE])?;
        let address = docker(&["port", &cloud.name, "5000/tcp"])?;
        let answers = || docker(&["exec", &cloud.name, "python", "-c", "import urllib.request; urllib.request.urlopen('http://127.0.0.1:5000/moto-api/')"]).is_ok();
        let is_ready = iter::repeat_with(answers)
            .take(ATTEMPTS)
            .inspect(|ready| {
                if !ready {
                    thread::sleep(PAUSE)
                }
            })
            .any(|ready| ready);
        is_ready.ok_or("the cloud did not start")?;
        let config = connect(Credential::Key { id: "testing", secret: "testing", session_token: None }, Some("us-west-2")).await;
        Ok((cloud, Account::new(&config.into_builder().endpoint_url(format!("http://{address}")).build(), Location { region: Some("us-west-2".to_owned()), zone: None })))
    }
}

fn docker(arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("docker").args(arguments).output()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()).ok_or_else(|| io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()))
}
