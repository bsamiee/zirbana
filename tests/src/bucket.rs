//! The store's bucket form, its pure half: the object each unit's state, credentials, lock, and history sit at in the account's bucket, the
//! lock's JSON naming the run that holds it, and the refusals of a held lock and of a bucket that holds no lock.
//!
//! Written ahead of its code from `ARCHITECTURE.md` section 02.3, decision 548 of `DESIGN.md` section 16, and gaps 04.1 03, 04, and 10 of
//! `research/phase-07-plan.md` with its drafted decision new-1; `live-tests/tests/store_locks_a_unit.rs` holds the half only a bucket shows.

use hyper::StatusCode;
use jiff::Timestamp;
use zirbana_store::{Holder, Kept, StoreError, Unit, object};
use zirbana_types::{Name, Refusal};

/// The lock a run of `zirbana apply production` wrote, by hand from gap 04.1 04: its user, host, engine version, command, and start.
const LOCK: &str = include_str!("../fixtures/store-lock.json");

/// What fails a case before its assertions run.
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

/// The holder the golden lock names.
fn ann() -> Result<Holder, jiff::Error> {
    Ok(Holder { user: "ann".into(), host: "ann-mac.local".into(), engine: "0.7.0".into(), command: "zirbana apply production".into(), started: "2026-11-25T09:30:07Z".parse()? })
}

#[test]
fn each_unit_keeps_its_state_credentials_and_lock_under_its_backend_and_its_history_apart() -> Result<(), Failure> {
    let (tools, shop) = (Name::try_new("tools")?, Name::try_new("shop-api")?);
    let applied: Timestamp = "2026-11-25T09:30:07.25Z".parse()?;
    let rows = [
        (&tools, Unit::Account, Kept::State, "tools/account/state.age"),
        (&tools, Unit::Account, Kept::Lock, "tools/account/lock"),
        (&tools, Unit::Machine(Name::try_new("web-1")?), Kept::Credentials, "tools/machine/web-1/credentials.age"),
        (&shop, Unit::Environment(Name::try_new("production")?), Kept::Lock, "shop-api/environment/production/lock"),
        (&shop, Unit::Environment(Name::try_new("production")?), Kept::Credentials, "shop-api/environment/production/credentials.age"),
        (&tools, Unit::App(Name::try_new("api")?), Kept::State, "tools/app/api/state.age"),
        (&tools, Unit::App(Name::try_new("api")?), Kept::History(applied), "tools/history/app/api/20261125T093007Z.age"),
    ];
    let named = rows.each_ref().map(|(backend, unit, kept, _)| object(backend, unit, *kept));
    assert_eq!(named, rows.map(|(_, _, _, want)| want.to_owned()), "gaps 04.1 03 and 10: a unit's objects under `<backend>/<unit>/`, its history under `<backend>/history/<unit>/`");
    Ok(())
}

#[test]
fn a_history_lists_in_the_order_its_runs_applied() -> Result<(), Failure> {
    let (tools, unit) = (Name::try_new("tools")?, Unit::Environment(Name::try_new("production")?));
    let applied = ["2026-09-30T23:59:59Z", "2026-10-01T00:00:00Z", "2026-10-01T09:00:00Z", "2027-01-01T00:00:00Z"].map(str::parse::<Timestamp>);
    let keys = applied.into_iter().map(|at| at.map(|at| object(&tools, &unit, Kept::History(at)))).collect::<Result<Vec<_>, _>>()?;
    let mut listed = keys.clone();
    listed.sort();
    assert_eq!(listed, keys, "a listing by prefix comes back in key order, which is the order of the runs");
    Ok(())
}

#[test]
fn a_lock_names_the_run_that_holds_it_as_json() -> Result<(), Failure> {
    let holder = ann()?;
    assert_eq!(serde_json::to_string(&holder)?, LOCK.trim_end(), "gap 04.1 04: user, host, engine version, command, and start, and no expiry");
    assert_eq!(zirbana_types::read::<Holder>(LOCK.as_bytes())?, holder, "the lock read back by the run it refuses");
    Ok(())
}

#[test]
fn a_lock_a_later_engine_wrote_still_names_its_holder() -> Result<(), Failure> {
    let later = LOCK.trim_end().replace('}', r#","pid":4242}"#);
    assert_eq!(zirbana_types::read::<Holder>(later.as_bytes())?, ann()?, "a refusal names the holder whatever field a later engine adds");
    Ok(())
}

#[test]
fn a_held_lock_is_refused_naming_its_unit_and_its_holder() -> Result<(), Failure> {
    let held = StoreError::Held { backend: Name::try_new("tools")?, unit: Unit::Environment(Name::try_new("production")?), holder: Box::new(ann()?) };
    assert_eq!(
        held.to_string(),
        "`environment/production` of backend `tools` is held since 2026-11-25T09:30:07Z by ann on ann-mac.local, running `zirbana apply production` on engine 0.7.0",
        "gap 04.1 04: the second run names the first"
    );
    Ok(())
}

#[test]
fn a_bucket_that_answers_a_conditional_write_with_neither_200_nor_412_is_refused_by_name() {
    let refused = StoreError::Unlocking { bucket: "tools-state".into(), status: StatusCode::NOT_IMPLEMENTED };
    assert_eq!(refused.to_string(), "`tools-state` answered 501 Not Implemented to a write under `If-None-Match: *`, so it holds no lock of a unit", "decision 548");
}
