use core::assert_matches;

use semver::Version;
use zirbana_document::{By, DocumentError, Field, Name, Refusal, Subject, decoded};
use zirbana_plan::StateUnit;
use zirbana_state::{Holder, Revision, StateError, object};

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
fn each_unit_keeps_one_document_under_its_backend_and_own_identity() -> Result<(), Failure> {
    let (tools, shop) = (Name::try_new("tools")?, Name::try_new("shop-api")?);
    let rows = [
        (&tools, StateUnit::Account, "tools/account/state"),
        (&tools, StateUnit::Machine(Name::try_new("web-1")?), "tools/machine/web-1/state"),
        (&shop, StateUnit::Environment(Name::try_new("production")?), "shop-api/environment/production/state"),
        (&tools, StateUnit::App(Name::try_new("api")?), "tools/app/api/state"),
    ];
    let named = rows.each_ref().map(|(backend, unit, _)| object(backend, unit));
    assert_eq!(named, rows.map(|(_, _, want)| want.to_owned()));
    let now = ann()?.started;
    let first = Revision::new(now);
    let second = Revision::new(now);
    assert_eq!(first.object(&tools, &StateUnit::Account), format!("tools/account/history/{}.age", first.id));
    assert_ne!(first.object(&tools, &StateUnit::Account), second.object(&tools, &StateUnit::Account), "the timestamp can repeat without reusing an immutable object");
    Ok(())
}

#[test]
fn a_backup_cannot_target_the_backends_state_bucket() {
    let document = format!(
        r#"{{"schema":"{}","backend":"tools","state":{{"aws.s3":{{"bucket":"tools-state"}}}},
            "environments":[{{"id":"environment:production","backup":{{"aws.s3":{{"bucket":"tools-state","region":"us-west-2"}}}}}}]}}"#,
        env!("CARGO_PKG_VERSION"),
    );
    assert_matches!(decoded(document.as_bytes()), Err(DocumentError::Rules { refusals, .. }) if refusals.iter().any(|refusal| matches!(
        refusal, Refusal::Unhonored { subject, field: Field::Backup, by: By::Backup, .. }
            if matches!(subject.as_ref(), Subject::Thing { name, .. } if name.as_ref() == "production")
    )));
}

#[test]
fn a_lock_is_its_holder_as_json_read_back_whatever_field_a_later_engine_adds() -> Result<(), Failure> {
    const LOCK: &str = include_str!("../fixtures/store/lock.json");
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
