use core::assert_matches;
use core::net::Ipv4Addr;
use core::time::Duration;

use itertools::Itertools;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::json;
use sysexits::ExitCode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;
use zirbana::decoding::read;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::plan::drift::Report;

use crate::support::WITHIN;
use crate::support::checkout::with;
use crate::support::deployment::{Deployment, answering, app, field, internet};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DRIFT]

#[tokio::test]
async fn a_setting_somebody_changed_on_a_machine_is_drift_until_an_apply_settles_it() -> Outcome {
    let shop = Deployment::start("settings").await?;
    let ([web], runtime, path) = (&shop.machines, "machine:web/runtime".parse::<Address>()?, "/etc/banner");
    let backlog = || web.exec(&["cat", "/proc/sys/net/core/somaxconn"]);
    let declare = |mode: &str, content: &str| {
        let upkeep = json!({ "files": { (path): { "content": content, "mode": mode } }, "sysctls": { "net.core.somaxconn": "2048" } });
        shop.define(&json!([]), &json!({ "machines": [with(web.declaration(), &json!({ "upkeep": upkeep }))] }))
    };
    let (installed, edited, outside) = ("0640", "0600", "0644");
    declare(installed, "Welcome")?;
    shop.converge().await?;
    let applied = backlog()?;
    web.reboot().await?;
    assert_eq!([applied, backlog()?], ["2048"; 2], "a kernel value once it is applied, and after the machine started again");
    declare(edited, "Closed")?;
    web.exec(&["sh", "-c", r#"printf Closed > "$0" && chmod "$1" "$0""#, path, outside])?;
    let drifted = shop.drift().await?;
    let mode = Field { name: format!("upkeep.files.{path}.mode"), declared: Reading::from(json!(edited)), recorded: Reading::from(json!(installed)), observed: Reading::from(json!(outside)) };
    assert_eq!(field(&drifted, &runtime, &mode.name), Some(&mode), "what the definition says now, what the last apply installed and what the machine has");
    assert_eq!(field(&drifted, &runtime, &format!("upkeep.files.{path}.content")).map(Field::is_drifted), Some(true));

    let entry = "net.core.somaxconn = 2048";
    let profile = web.exec(&["grep", "-rlFx", entry, "/etc/sysctl.d"])?;
    shop.define(&json!([]), &json!({}))?;
    shop.converge().await?;
    assert_eq!(field(&shop.drift().await?, &runtime, &mode.name), None, "an apply without the settings lets go of the file");
    web.exec(&["mkdir", &profile])?;
    let refused = timeout(WITHIN, shop.engine(&["drift", "--json", "production"]).envs(internet()).output()).await??;
    let unknown = read::<Report>(&refused.stdout)?;
    let unread = unknown.unread.iter().collect_vec();
    let outcome = (ExitCode::try_from(refused.status), unknown.is_drifted(), unread.as_slice());
    assert_matches!(outcome, (Ok(ExitCode::Unavailable), false, [unread]) if unread.address.as_ref() == Some(&runtime), "a profile nobody can read is neither there nor gone");
    web.exec(&["sh", "-c", r#"rmdir "$0" && printf '%s\n' "$1" > "$0""#, &profile, entry])?;
    assert_matches!(field(&shop.drift().await?, &runtime, "upkeep.sysctlProfile"), Some(Field { declared: Reading::Absent, recorded: Reading::Absent, observed: Reading::Value(_), .. }));
    shop.converge().await?;
    web.exec(&["test", "!", "-e", &profile])?;
    Ok(())
}

// --- [SSH]

#[tokio::test]
async fn a_recorded_host_key_holds_until_known_hosts_revokes_it_and_states_the_next_one() -> Outcome {
    const SERVED: &str = "/etc/ssh/ssh_host_ed25519_key";
    const INSTALL: &str = r#"rm -f "$0.pub" && cat > "$0" && systemctl reset-failed ssh.service && systemctl restart ssh.service"#;
    let shop = Deployment::start("revoked").await?;
    let ([web], known) = (&shop.machines, shop.path(".ssh/known_hosts"));
    shop.define(&json!([]), &json!({ "machines": [with(web.declaration(), &json!({ "connection": {} }))] }))?;
    let (former, next) = (PrivateKey::from_openssh(web.exec(&["cat", SERVED])?)?, PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?);
    let [first, second] = [former.public_key().to_openssh()?, next.public_key().to_openssh()?];
    fs_err::create_dir(shop.path(".ssh"))?;
    let steps = [
        ("the first key", &former, String::new(), (true, &first)),
        ("a revoked key", &former, format!("@revoked * {first}\n"), (false, &first)),
        ("another key that is known", &next, format!("* {second}\n"), (false, &first)),
        ("another key that nothing states", &next, format!("@revoked * {first}\n"), (false, &first)),
        ("the key stated after a revocation", &next, format!("@revoked * {first}\n* {second}\n"), (true, &second)),
    ];
    for (case, key, lines, (is_accepted, recorded)) in steps {
        web.system.exec(&["sh", "-c", INSTALL, SERVED], &key.to_openssh(LineEnding::LF)?)?;
        fs_err::write(&known, lines)?;
        let ended = timeout(WITHIN, shop.engine(&["state", "adopt", "production", "machine:web"]).output()).await??;
        let state = shop.state().await?;
        assert_eq!((ended.status.success(), state.hosts.values().collect_vec()), (is_accepted, vec![recorded]), "{case}: {}", String::from_utf8_lossy(&ended.stderr));
    }
    Ok(())
}

#[tokio::test]
async fn an_interrupted_run_ends_its_remote_commands_before_it_exits() -> Outcome {
    let shop = Deployment::start("interrupted").await?;
    let [web] = &shop.machines;
    shop.define(&json!([app("web", &json!({}), &json!({ "serve": answering("page") }))]), &json!({}))?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let published = web.publish(listener.local_addr()?).await?;
    let command = format!(
        "#!/bin/bash
exec 3<>/dev/tcp/{}
trap 'echo >&3; read -r release <&3; touch /run/ended; exit' TERM
echo >&3
read -r input <&3
",
        published.address.to_string().replace(':', "/")
    );
    web.system.exec(&["install", "-m755", "/dev/stdin", "/usr/local/bin/ip"], &command)?;
    let mut planning = shop.engine(&["plan", "production"]).spawn()?;
    let engine = planning.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the engine has no process ID")?;
    let (mut remote, _) = timeout(WITHIN, listener.accept()).await??;
    timeout(WITHIN, remote.read_u8()).await??;
    kill_process(engine, Signal::INT)?;
    timeout(WITHIN, remote.read_u8()).await??;
    let early = timeout(Duration::from_millis(500), planning.wait()).await;
    assert_matches!(early, Err(_), "the engine exited while its remote command was handling TERM");
    remote.shutdown().await?;
    let stopped = timeout(WITHIN, planning.wait_with_output()).await??;
    web.exec(&["test", "-e", "/run/ended"])?;
    assert_eq!(ExitCode::try_from(stopped.status), Ok(ExitCode::TempFail), "{stopped:?}");
    Ok(())
}
