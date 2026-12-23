use core::assert_matches;
use core::error::Error;

use serde_json::json;
use zirbana_postgres::configuration::{ServerSettings, SettingChanges, SettingsError, SettingsFile};

// --- [VALUES] --------------------------------------------------------------------------

const FILE: SettingsFile<'static> = SettingsFile { revision_setting: "platform.revision" };

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_server_configuration_plan_distinguishes_restart_reload_and_overrides() -> Result<(), Box<dyn Error>> {
    let server = "primary";
    let desired = [
        ("max_connections".to_owned(), "220".to_owned()),
        ("log_min_duration_statement".to_owned(), "250ms".to_owned()),
        ("log_disconnections".to_owned(), "on".to_owned()),
        ("log_connections".to_owned(), "receipt".to_owned()),
    ]
    .into();
    let identity = 7_519_405_218_081_764_213_u64;
    let mut catalog = json!({
        "system": identity,
        "declared": {
            "max_connections": "150", "log_min_duration_statement": "500ms",
            "log_connections": "receipt", "log_disconnections": "off", "log_lock_waits": "on"
        },
        "contexts": {
            "max_connections": "postmaster", "log_min_duration_statement": "superuser",
            "log_connections": "superuser-backend", "log_disconnections": "superuser-backend",
            "log_lock_waits": "superuser", "shared_buffers": "postmaster", "block_size": "internal"
        },
        "overrides": ["track_activities"],
        "pending": ["shared_buffers"],
        "loaded": false
    });
    let observed = ServerSettings::decode(&serde_json::to_vec(&catalog)?)?;
    let SettingChanges { reload, restart, reconnect, loaded } = observed.plan(FILE, server, &desired, Some(identity))?;
    assert_eq!(
        (reload, restart, reconnect, loaded),
        (
            ["log_disconnections", "log_lock_waits", "log_min_duration_statement"].map(str::to_owned).into(),
            ["max_connections", "shared_buffers"].map(str::to_owned).into(),
            ["log_disconnections"].map(str::to_owned).into(),
            false,
        )
    );
    let unavailable = [("block_size".to_owned(), "4096".to_owned()), ("nonexistent_setting".to_owned(), "on".to_owned())].into();
    assert_matches!(
        ServerSettings::decode(&serde_json::to_vec(&catalog)?)?.plan(FILE, server, &unavailable, Some(identity)),
        Err(SettingsError::Unavailable { server: subject, settings })
            if subject == server && settings.iter().map(String::as_str).eq(["block_size", "nonexistent_setting"])
    );
    *catalog.get_mut("overrides").ok_or("missing override list")? = json!(["max_connections", "track_activities", "platform.revision"]);
    let answer = serde_json::to_vec(&catalog)?;
    assert_matches!(
        ServerSettings::decode(&answer)?.plan(FILE, server, &desired, Some(identity)),
        Err(SettingsError::Overridden { server: subject, settings })
            if subject == server && settings.iter().map(String::as_str).eq(["max_connections", "platform.revision"])
    );
    assert_matches!(
        ServerSettings::decode(&answer)?.plan(FILE, server, &desired, Some(identity + 1)),
        Err(SettingsError::ClusterMismatch { server: subject, expected, found }) if subject == server && expected == identity + 1 && found == identity
    );
    Ok(())
}
