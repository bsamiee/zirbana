//! The SSH driver of slice S3 against OpenSSH on a machine before its baseline, as a rented machine's first connection meets it: a host key
//! of the second algorithm the machine holds, a command whose input outruns its channel's window and which exits before it reads it, Docker
//! reached where the machine holds none, a remote forward of a stated port, and that port forwarded by a second connection while the first
//! holds it (`docs/DESIGN.md` decisions 576 and 578, gap 04.3 of `docs/research/phase-07-plan.md`).
//!
//! The machine is a Lima guest of this computer's own, Debian 13 by the image the engine's guest names, on Apple's virtualization with a
//! `vzNAT` network that gives it an address this computer reaches at port 22, its root logging in by the key Lima made for its user. Lima runs
//! from its pin under a home of the case's own, `zirbana-trial-ssh-...` under `/tmp`, short enough for the guest's own SSH socket, with the
//! guest `zirbana-trial-ssh`, deleted with that home on every path out, so the Mac's own Colima, Lima, Docker settings, and launchd stay as
//! they were. A person runs it with `cargo nextest run -P live -E 'test(/^ssh_holds_a_bare_machine::/)'`.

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
use zirbana_planner::guest::file;
use zirbana_types::Host;

type Failure = Box<dyn core::error::Error>;

/// The guest of the stand-in.
const GUEST: &str = "zirbana-trial-ssh";

/// A home of the case's own under `/tmp`, holding Lima at its pin, whose guest is deleted when dropped.
struct Home(TempDir);

impl Home {
    /// What `limactl` printed for `arguments` under this home, once it exited 0.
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

/// The images of the engine's own guest file, which the stand-in boots.
#[derive(serde::Deserialize)]
struct Images {
    images: serde_json::Value,
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_bare_machine_holds_its_connection_its_commands_its_docker_s_absence_and_its_forwards() -> Result<(), Failure> {
    /// A loopback port below the ephemeral ranges, as a repository's `git daemon` takes one (decision 578).
    const PORT: u16 = 31_337;
    // The stand-in under a home of its own, its root taking the key Lima made for its user, and expected by its ECDSA host key.
    let home = Home(tempfile::Builder::new().prefix("zirbana-trial-ssh-").tempdir_in("/tmp")?);
    let (url, sha256) = LIMA;
    installed(url, sha256, home.0.path(), "bin/limactl", Packed::Whole("./bin/limactl")).await?;
    let sized = zirbana_document::Docker { cpus: NonZero::new(1), memory: None, start: None };
    let Images { images } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&file(&sized, NonZero::<usize>::MIN, NonZero::<u64>::MIN, "")))?;
    let guest = json!({ "vmType": "vz", "images": images, "cpus": 1, "memory": "1GiB", "mounts": [], "containerd": { "system": false, "user": false }, "networks": [{ "vzNAT": true }] });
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

    // Four MiB past the 2 MiB window OpenSSH opens, into a command that reads none of it.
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
