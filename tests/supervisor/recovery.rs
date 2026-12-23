use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use zirbana::host::Scope;
use zirbana_service_manager::endpoint::Endpoint;
use zirbana_service_manager::SupervisorError;
use zirbana_service_manager::jobs::recover;

use super::ssh::with_host;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Effect {
    Stop(Scope),
    Restore(Scope, &'static str),
    Reload(Scope),
    Reset(Scope),
    Start(Scope),
    Forget,
}

#[rstest]
#[case::legacy_staging(None, "''")]
#[case::receipt_owned_staging(Some(true), "system")]
#[tokio::test]
async fn recovery_stops_both_scopes_before_restoring_and_resumes_only_the_previous_owner(
    #[case] scoped_staging: Option<bool>, #[case] owner: &'static str,
) -> Result<(), Box<dyn Error>> {
    const USER_DIRECTORY: &str = "/home/dev/.zirbana/daemons";
    const SYSTEM_DIRECTORY: &str = "/var/lib/zirbana/daemons";
    const USER_UNIT: &str = "/home/dev/.config/systemd/user/zirbana.tools.local.sync.service";
    const SYSTEM_UNIT: &str = "/etc/systemd/system/zirbana.tools.local.sync.service";
    const FOREIGN: &str = "/home/dev/.config/systemd/user/other.service";
    const RECEIPT: &str = "/var/lib/zirbana/daemons/.zirbana.tools.local.sync.receipt";

    let published = |path, intent: Value| format!("{path}\0{}\0", STANDARD.encode(intent.to_string())).into_bytes();
    let foreign = published(
        "/home/dev/.zirbana/daemons/.zirbana.tools.local.wrong.receipt",
        json!({
            "name": "zirbana.tools.local.wrong", "phase": "Applying", "scopes": {"user": {"active": false, "paths": [FOREIGN]}}
        }),
    );
    let mut owned = json!({
        "name": "zirbana.tools.local.sync", "phase": "Applying", "scopes": {
            "user": {"active": true, "paths": [USER_UNIT]},
            "system": {"active": false, "paths": [SYSTEM_UNIT]}
        }
    });
    if let Some(scoped) = scoped_staging {
        owned.as_object_mut().ok_or("missing receipt")?.insert("scoped_staging".into(), json!(scoped));
    }
    let owned = published(RECEIPT, owned);
    let (events, mut observed) = mpsc::unbounded_channel();
    let reply = move |command: &str| match command {
        command if command.contains(" directory ") && command.contains(USER_DIRECTORY) => (0, foreign.clone()),
        command if command.contains(" directory ") && command.contains(SYSTEM_DIRECTORY) => (0, owned.clone()),
        command if command.contains("test -e") && command.contains("/systemd/private") => (0, Vec::new()),
        "sh -c 'test -e /run/systemd/system'" => (0, Vec::new()),
        command if command.ends_with(" list-units --all '--output=json' zirbana.tools.local.sync.service") => (0, br#"[{"unit":"zirbana.tools.local.sync.service","active":"inactive"}]"#.to_vec()),
        command => {
            let scope = if command.contains("systemctl --user") { Scope::User } else { Scope::System };
            let effect = match command {
                command if command.ends_with(" stop -- zirbana.tools.local.sync.service") => Some(Effect::Stop(scope)),
                command if command.contains(r#"mv -- "$staged/previous""#) && command.ends_with(&format!(" sh {owner} {USER_UNIT}")) =>
                    Some(Effect::Restore(Scope::User, owner)),
                command if command.contains(r#"mv -- "$staged/previous""#) && command.ends_with(&format!(" sh {owner} {SYSTEM_UNIT}")) =>
                    Some(Effect::Restore(Scope::System, owner)),
                command if command.ends_with(" daemon-reload") => Some(Effect::Reload(scope)),
                command if command.ends_with(" reset-failed -- zirbana.tools.local.sync.service") => Some(Effect::Reset(scope)),
                command if command.ends_with(" start -- zirbana.tools.local.sync.service") => Some(Effect::Start(scope)),
                command if command.ends_with(&format!("rm -rf -- {RECEIPT}")) => Some(Effect::Forget),
                _ => None,
            };
            match effect.map(|effect| events.send(effect)) {
                Some(Ok(())) => (0, Vec::new()),
                Some(Err(error)) => (125, error.to_string().into_bytes()),
                None => (127, command.as_bytes().to_vec()),
            }
        }
    };
    let result = with_host(reply, async |host| Ok(recover(Endpoint::Machine(&host), Path::new("/home/dev"), "zirbana.tools.local.", NonZero::<usize>::MIN).await)).await?;
    assert_matches!(
        result, Err(failures) if matches!(failures.split_first(), (SupervisorError::ForeignReceipt { path }, []) if path.as_path() == Path::new(FOREIGN)),
        "only the receipt claiming {FOREIGN} should be refused",
    );
    let effects = core::iter::from_fn(|| observed.try_recv().ok()).collect::<Vec<_>>();
    let (stops, restores, resumes) = match effects.as_slice() {
        [stop_a, stop_b, restore_a, restore_b, resumed @ .., Effect::Forget] => Ok(([stop_a, stop_b], [restore_a, restore_b], resumed)),
        _ => Err(format!("expected both scopes to be stopped and restored before receipt removal, got {effects:?}")),
    }?;
    assert_eq!(BTreeSet::from(stops), BTreeSet::from([&Effect::Stop(Scope::User), &Effect::Stop(Scope::System)]), "{effects:?}");
    assert_eq!(BTreeSet::from(restores), BTreeSet::from([&Effect::Restore(Scope::User, owner), &Effect::Restore(Scope::System, owner)]), "{effects:?}");
    let (system, user): (Vec<_>, Vec<_>) = resumes.iter().partition(|effect| **effect == Effect::Reload(Scope::System));
    assert_eq!(system, [&Effect::Reload(Scope::System)], "{effects:?}");
    assert_eq!(user, [&Effect::Reload(Scope::User), &Effect::Reset(Scope::User), &Effect::Start(Scope::User)], "recovery restarts only the previous owner, {effects:?}");
    Ok(())
}
