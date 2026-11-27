use jiff::Timestamp;
use semver::Version;
use zirbana_store::{Holder, Kept, StoreError, Unit, object};
use zirbana_types::{Name, Refusal};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ann() -> Result<Holder, jiff::Error> {
    Ok(Holder { user: "ann".into(), host: "ann-mac.local".into(), engine: Version::new(0, 7, 0), command: "zirbana apply production".into(), started: "2026-11-25T09:30:07Z".parse()? })
}

#[test]
fn each_unit_keeps_its_objects_under_its_backend_and_its_history_apart_by_utc_second() -> Result<(), Failure> {
    let (tools, shop) = (Name::try_new("tools")?, Name::try_new("shop-api")?);
    let applied: Timestamp = "2026-11-25T11:30:07.75+02:00".parse()?;
    let rows = [
        (&tools, Unit::Account, Kept::State, "tools/account/state.age"),
        (&tools, Unit::Machine(Name::try_new("web-1")?), Kept::Credentials, "tools/machine/web-1/credentials.age"),
        (&shop, Unit::Environment(Name::try_new("production")?), Kept::Lock, "shop-api/environment/production/lock"),
        (&tools, Unit::App(Name::try_new("api")?), Kept::History(applied), "tools/history/app/api/20261125T093007Z.age"),
    ];
    let named = rows.each_ref().map(|(backend, unit, kept, _)| object(backend, unit, *kept));
    assert_eq!(named, rows.map(|(_, _, _, want)| want.to_owned()), "`<backend>/<unit>/state.age`, `credentials.age`, `lock`, and `<backend>/history/<unit>/<YYYYMMDDTHHMMSSZ>.age`");
    Ok(())
}

#[test]
fn a_lock_is_its_holder_as_json_read_back_whatever_field_a_later_engine_adds() -> Result<(), Failure> {
    const LOCK: &str = include_str!("../fixtures/store-lock.json");
    let (holder, later) = (ann()?, LOCK.trim_end().replace('}', r#","pid":4242}"#));
    assert_eq!(serde_json::to_string(&holder)?, LOCK.trim_end(), "user, host, engine version, command, and start, and no expiry");
    assert_eq!(zirbana_types::read::<Holder>(later.as_bytes())?, holder, "a refusal names the holder of a lock a later engine wrote");
    Ok(())
}

#[test]
fn a_held_lock_is_refused_naming_its_holder_and_the_command_that_removes_it() -> Result<(), Failure> {
    let refusal = StoreError::Held { backend: Name::try_new("tools")?, unit: Unit::Environment(Name::try_new("production")?), holder: Box::new(ann()?) }.to_string();
    let named = ["`environment/production`", "`tools`", "2026-11-25T09:30:07Z", "ann on ann-mac.local", "`zirbana apply production`", "0.7.0", "`zirbana unlock environment/production`"];
    for fact in named {
        assert!(refusal.contains(fact), "the unit, its backend, the holder's start, user, host, command, and engine, and `zirbana unlock <unit>`, `{fact}` among them: {refusal}");
    }
    Ok(())
}
