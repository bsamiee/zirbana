use core::assert_matches;
use core::future::pending;
use core::net::Ipv4Addr;
use core::time::Duration;

use itertools::Itertools;
use rustix::process::Signal;
use serde_json::json;
use sysexits::ExitCode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{HostFile, Upkeep, environment, machine, ssh};
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::plan::drift::Report;

use crate::support::deployment::{Deployment, field};
use crate::support::{Invocation, WITHIN};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_setting_somebody_changed_on_a_machine_is_drift_until_an_apply_settles_it_and_an_interrupted_plan_ends_its_remote_commands() -> Outcome {
    const WAITING: &str = "#!/bin/bash
exec 3<>/dev/tcp/ADDRESS
trap 'echo >&3; read -r release <&3; touch /run/ended; exit' TERM
echo >&3
read -r input <&3
";
    let shop = Deployment::start("settings").await?;
    let ([web], runtime, path) = (&shop.machines, "machine:web/runtime".parse::<Address>()?, "/etc/banner");
    let backlog = || web.exec(&["cat", "/proc/sys/net/core/somaxconn"]);
    let kept = |upkeep: Upkeep| shop.backend().environments(environment("production").machines(machine("web", ssh(web.address().to_string())).upkeep(upkeep)));
    let banner = |mode: &str, content: &str| Upkeep::new().files(path, HostFile::new(content).mode(mode)).sysctls("net.core.somaxconn", "2048");
    let (installed, edited, outside) = ("0640", "0600", "0644");
    shop.deploy(&kept(banner(installed, "Welcome"))).await?;
    let applied = backlog()?;
    web.reboot().await?;
    assert_eq!([applied, backlog()?], ["2048"; 2], "a kernel value once it is applied, and after the machine started again");
    assert_eq!(shop.state().await?.hosts.values().collect_vec(), [&web.host_key], "the key that a login recorded, as the definition states none");
    shop.declare(&kept(banner(edited, "Closed")))?;
    web.exec(&["sh", "-c", r#"printf Closed > "$0" && chmod "$1" "$0""#, path, outside])?;
    let drifted = shop.drift().await?;
    let [declared, recorded, observed] = [edited, installed, outside].map(|mode| Reading::from(json!(mode)));
    let mode = Field { name: format!("upkeep.files.{path}.mode"), declared, recorded, observed, .. };
    assert_eq!(field(&drifted, &runtime, &mode.name), Some(&mode), "what the definition says now, what the last apply installed and what the machine has");
    assert_eq!(field(&drifted, &runtime, &format!("upkeep.files.{path}.content")).map(Field::is_drifted), Some(true));

    let entry = "net.core.somaxconn = 2048";
    let profile = web.exec(&["grep", "-rlFx", entry, "/etc/sysctl.d"])?;
    shop.deploy(&kept(Upkeep::new())).await?;
    assert_eq!(field(&shop.drift().await?, &runtime, &mode.name), None, "an apply without the settings lets go of the file");
    web.exec(&["mkdir", &profile])?;
    let (exit, unknown) = shop.engine(&["drift", "production"]).answered::<Report>().await?;
    let unread = unknown.unread.iter().map(|unread| unread.address.as_ref()).collect_vec();
    assert_eq!((exit, unknown.is_drifted(), unread), (ExitCode::Unavailable, false, vec![Some(&runtime)]), "a profile nobody can read is neither there nor gone");
    web.exec(&["sh", "-c", r#"rmdir "$0" && printf '%s\n' "$1" > "$0""#, &profile, entry])?;
    assert_matches!(field(&shop.drift().await?, &runtime, "upkeep.sysctlProfile"), Some(Field { declared: Reading::Absent, recorded: Reading::Absent, observed: Reading::Value(_), .. }));
    shop.converge().await?;
    web.exec(&["test", "!", "-e", &profile])?;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let published = web.publish(listener.local_addr()?).await?;
    let command = WAITING.replace("ADDRESS", &published.address.to_string().replace(':', "/"));
    web.system.exec(&["install", "-m755", "/dev/stdin", "/usr/local/bin/ip"], &command)?;
    let mut planning = shop.engine(&["plan", "production"]).start()?;
    let (mut remote, _) = planning.until(listener.accept()).await??;
    planning.until(remote.read_u8()).await??;
    planning.signal(Signal::INT)?;
    planning.until(remote.read_u8()).await??;
    let early = timeout(Duration::from_millis(500), planning.until(pending::<!>())).await;
    assert_matches!(early, Err(_), "the engine exited while its remote command was handling TERM");
    remote.shutdown().await?;
    let stopped = planning.ended(WITHIN).await?;
    web.exec(&["test", "-e", "/run/ended"])?;
    assert_eq!(ExitCode::try_from(stopped.status), Ok(ExitCode::TempFail), "{stopped:?}");
    Ok(())
}
