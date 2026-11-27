use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::error::Report;
use std::ffi::OsStr;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::{io, thread};

use futures::{StreamExt as _, TryStreamExt as _, stream};
use russh::keys::{PublicKey, load_secret_key};
use serde_json::json;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpListener;
use tokio::time::{self, Instant};
use zirbana_document::Ssh;
use zirbana_drivers::docker::dialed;
use zirbana_drivers::docker::guest::LIMA;
use zirbana_drivers::fetch::{Packed, installed};
use zirbana_drivers::ssh::{Ran, connected, forwarded, ran};
use zirbana_planner::docker::guest::file;
use zirbana_types::Host;

type Failure = Box<dyn core::error::Error>;

const GUEST: &str = "zirbana-trial-ssh";

struct Home(TempDir);

impl Home {
    fn limactl<I>(&self, arguments: I) -> io::Result<String>
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let mut command = Command::new(self.0.path().join("bin/limactl"));
        command.args(arguments).env("LIMA_HOME", self.0.path().join("lima")).env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin").stdin(Stdio::null());
        let Output { status, stdout, stderr } = command.output()?;
        status.success().then(|| String::from_utf8_lossy(&stdout).trim_end().to_owned()).ok_or_else(|| io::Error::other(format!("limactl {status}: {}", String::from_utf8_lossy(&stderr))))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let deleted = fs_err::exists(self.0.path().join("bin/limactl")).and_then(|fetched| if fetched { self.limactl(["delete", "--force", GUEST]).map(drop) } else { Ok(()) });
        assert!(thread::panicking() || deleted.is_ok(), "the case deletes {GUEST}: {deleted:?}");
    }
}

#[derive(serde::Deserialize)]
struct Base {
    base: serde_json::Value,
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_bare_machine_holds_its_connection_its_commands_its_docker_s_absence_and_its_forwards() -> Result<(), Failure> {
    const PORT: u16 = 31_337;
    let home = Home(tempfile::Builder::new().prefix("zirbana-trial-ssh-").tempdir_in("/tmp")?);
    let (url, sha256) = LIMA;
    installed(url, sha256, &home.0.path().join("bin/limactl"), Packed::Whole { member: "./bin/limactl", root: home.0.path() }).await?;
    let sized = zirbana_document::Docker { cpus: NonZero::new(1), memory: None, start: None };
    let Base { base } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&file(&sized, NonZero::<usize>::MIN, NonZero::<u64>::MIN, "")))?;
    let guest = json!({ "vmType": "vz", "base": base, "cpus": 1, "memory": "1GiB", "mounts": [], "containerd": { "system": false, "user": false }, "networks": [{ "vzNAT": true }] });
    let yaml = home.0.path().join(format!("{GUEST}.yaml"));
    fs_err::tokio::write(&yaml, guest.to_string()).await?;
    home.limactl([OsStr::new("start"), OsStr::new("--tty=false"), OsStr::new("--name"), OsStr::new(GUEST), yaml.as_os_str()])?;
    let shell = |words: &[&str]| home.limactl(iter::chain(&["shell", "--workdir", "/", GUEST], words));
    let address = shell(&["ip", "-4", "-o", "addr", "show", "lima0"])?;
    let address = address.split_whitespace().skip_while(|word| *word != "inet").nth(1).and_then(|cidr| cidr.split_once('/')).map(|(address, _)| address.to_owned());
    let host = Host::try_new(address.ok_or("the guest holds no address on `lima0`")?)?;
    let ecdsa = PublicKey::from_openssh(&shell(&["cat", "/etc/ssh/ssh_host_ecdsa_key.pub"])?)?;
    shell(&["sh", "-c", r#"sudo install -D -m 0600 "$HOME/.ssh/authorized_keys" /root/.ssh/authorized_keys"#])?;
    let key = Arc::new(load_secret_key(home.0.path().join("lima/_config/user"), None)?);
    let reach = async || connected(&Ssh { host: host.clone(), user: None }, Arc::clone(&key), ecdsa.clone()).await;
    let machine = reach().await?;

    let early = time::timeout(Duration::from_secs(30), ran(&machine, "exit 3", &*vec![b'x'; 4 << 20])).await?;
    assert_eq!(early?, Ran { out: Vec::new(), err: Vec::new(), status: 3 }, "a command that exits before it reads its input answers its status, the rest unsent");

    let absent = dialed(&machine)?.ping().await.map(drop);
    let named = |said: String| said.contains("`docker system dial-stdio`") && said.contains("exited 127") && said.contains("not found");
    assert!(absent.as_ref().is_err_and(|error| named(Report::new(error).to_string())), "a machine with no Docker ends the stream to it in the command's failure, with what it printed: {absent:?}");

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let local = listener.local_addr()?;
    let serving = tokio::spawn(async move {
        let mut accepted = pin!(stream::repeat(()).then(|()| listener.accept()));
        while let Some((mut stream, _)) = accepted.try_next().await? {
            stream.write_all(b"served\n").await?;
        }
        Ok::<(), io::Error>(())
    });
    let read = format!("exec 3<>/dev/tcp/127.0.0.1/{PORT} && cat <&3");
    assert_eq!(forwarded(&machine, PORT.into(), local).await?, u32::from(PORT), "a stated port is the port bound, which OpenSSH answers with no port");
    let carried = ran(&machine, &read, &b""[..]).await?;
    assert_eq!((carried.status, carried.out.as_slice()), (0, &b"served\n"[..]), "the machine's loopback port carries a connection to this computer's: {carried:?}");

    let other = reach().await?;
    let waiting = Instant::now();
    let held = tokio::spawn(async move { forwarded(&other, PORT.into(), SocketAddr::from((Ipv4Addr::LOCALHOST, local.port()))).await.map(|bound| (bound, other)) });
    time::sleep(Duration::from_secs(3)).await;
    assert!(!held.is_finished(), "a second connection's forward of a port the first holds waits");
    drop(machine);
    let (bound, second) = time::timeout(Duration::from_secs(30), held).await???;
    let again = ran(&second, &read, &b""[..]).await?;
    serving.abort();
    tokio::io::stdout().write_all(format!("the second forward bound {bound} after {:?}\n", waiting.elapsed()).as_bytes()).await?;
    assert_eq!((bound, again.out.as_slice()), (u32::from(PORT), &b"served\n"[..]), "once the first connection ends, the second binds the port and carries it");
    Ok(())
}
