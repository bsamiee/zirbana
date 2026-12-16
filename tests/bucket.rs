use jiff::Timestamp;
use semver::Version;
use zirbana_document::{Name, Refusal};
use zirbana_plan::StateUnit;
use zirbana_state::{Holder, ObjectKind, StateError, object};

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
        (&tools, StateUnit::Account, ObjectKind::State, "tools/account/state.age"),
        (&tools, StateUnit::Machine(Name::try_new("web-1")?), ObjectKind::Credentials, "tools/machine/web-1/credentials.age"),
        (&shop, StateUnit::Environment(Name::try_new("production")?), ObjectKind::Lock, "shop-api/environment/production/lock"),
        (&tools, StateUnit::App(Name::try_new("api")?), ObjectKind::History(applied), "tools/history/app/api/20261125T093007Z.age"),
    ];
    let named = rows.each_ref().map(|(backend, unit, kept, _)| object(backend, unit, *kept));
    assert_eq!(named, rows.map(|(_, _, _, want)| want.to_owned()), "`<backend>/<unit>/state.age`, `credentials.age`, `lock`, and `<backend>/history/<unit>/<YYYYMMDDTHHMMSSZ>.age`");
    Ok(())
}

#[test]
fn a_lock_is_its_holder_as_json_read_back_whatever_field_a_later_engine_adds() -> Result<(), Failure> {
    const LOCK: &str = include_str!("fixtures/store/lock.json");
    let (holder, later) = (ann()?, LOCK.trim_end().replace('}', r#","pid":4242}"#));
    assert_eq!(serde_json::to_string(&holder)?, LOCK.trim_end(), "user, host, engine version, command, and start, and no expiry");
    assert_eq!(zirbana_document::read::<Holder>(later.as_bytes())?, holder, "a refusal names the holder of a lock a later engine wrote");
    Ok(())
}

#[test]
fn a_held_lock_is_refused_naming_its_unit_backend_and_holder() -> Result<(), Failure> {
    let refusal = StateError::Held { backend: Name::try_new("tools")?, unit: StateUnit::Environment(Name::try_new("production")?), holder: Box::new(ann()?) }.to_string();
    let named = ["`environment/production`", "`tools`", "2026-11-25T09:30:07Z", "ann on ann-mac.local", "`zirbana apply production`", "0.7.0"];
    named.into_iter().for_each(|fact| {
        assert!(refusal.contains(fact), "the unit, its backend, and the holder's start, user, host, command, and engine, `{fact}` among them: {refusal}");
    });
    Ok(())
}
