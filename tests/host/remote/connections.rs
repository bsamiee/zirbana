use core::error::Error;
use core::time::Duration;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::json;
use tokio::time::{sleep, timeout};
use zirbana::literal;
use zirbana::names::Name;

use crate::support::machine::{Machine, WITHIN, answering, app, with};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_recorded_host_key_holds_until_known_hosts_revokes_it_and_states_the_next_one() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("revoked").await?;
    let apps = json!([app("web", &json!({}), &json!({ "serve": answering("first") }))]);
    machine.define(&apps, &json!({ "machines": [with(machine.named("machine:web"), &json!({ "connection": {} }))] }))?;
    let (served, known) = (machine.path("sshd/host"), machine.path("home/.ssh/known_hosts"));
    let (former, next) = (PrivateKey::read_openssh_file(&served)?, PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?);
    let [first, second] = [former.public_key().to_openssh()?, next.public_key().to_openssh()?];
    fs_err::create_dir(machine.path("home/.ssh"))?;
    let steps = [
        ("the first key", &former, String::new(), (true, &first)),
        ("a revoked key", &former, format!("@revoked * {first}\n"), (false, &first)),
        ("another key that is known", &next, format!("* {second}\n"), (false, &first)),
        ("another key that nothing states", &next, format!("@revoked * {first}\n"), (false, &first)),
        ("the key stated after a revocation", &next, format!("@revoked * {first}\n* {second}\n"), (true, &second)),
    ];
    for (case, key, lines, (is_accepted, recorded)) in steps {
        key.write_openssh_file(&served, LineEnding::LF)?;
        machine.exec(&["sh", "-c", "systemctl reset-failed ssh.service && systemctl restart ssh.service"])?;
        fs_err::write(&known, lines)?;
        let ended = timeout(WITHIN, machine.engine(&["state", "adopt", "production", "machine:web"]).output()).await??;
        let state = machine.state().await?;
        assert_eq!((ended.status.success(), state.hosts.get(&literal!(Name, "web"))), (is_accepted, Some(recorded)), "{case}: {}", String::from_utf8_lossy(&ended.stderr));
    }
    Ok(())
}

#[tokio::test]
async fn an_interrupted_run_ends_its_remote_commands_before_it_exits() -> Result<(), Box<dyn Error>> {
    const SLOW: &str = r#"cat > /usr/local/bin/printenv <<'END'
#!/bin/sh
trap 'sleep 1; touch /run/ended; exit' TERM
touch /run/started
while :; do sleep 0.1; done
END
chmod +x /usr/local/bin/printenv"#;
    let machine = Machine::start("goodbye").await?;
    machine.define(&json!([app("web", &json!({}), &json!({ "serve": answering("first") }))]), &json!({}))?;
    machine.exec(&["sh", "-c", SLOW])?;
    let mut planning = machine.engine(&["plan", "production"]).spawn()?;
    let pid = planning.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the engine has no process ID")?;
    timeout(WITHIN, async {
        while machine.exec(&["test", "-e", "/run/started"]).is_err() {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await?;
    kill_process(pid, Signal::INT)?;
    let status = timeout(WITHIN, planning.wait()).await??;
    let ended = machine.exec(&["test", "-e", "/run/ended"]);
    assert_eq!((status.success(), ended.is_ok()), (false, true), "{ended:?}");
    Ok(())
}
