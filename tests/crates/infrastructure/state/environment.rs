use core::assert_matches;
use std::{collections::BTreeMap, sync::Arc};

use jiff::Timestamp;
use object_store::path::Path;
use tokio::time::sleep;
use zirbana_state::{Claim, Environment, Holder, Scope, Snapshot, StateFailure, Store};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Step {
    Claim { by: usize, write: &'static str, read: Option<&'static str> },
    Write { by: usize, changes: Vec<(&'static str, Option<u8>)> },
    Release { by: usize },
    Crash { by: usize },
    TakeOver { at: &'static str },
    Wait,
}

#[derive(Debug, derive_more::Display, derive_more::Error, derive_more::From)]
pub enum Parted {
    State(StateFailure),
    Store(object_store::Error),
    Answer(#[error(not(source))] String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaimStatus {
    Active,
    Crashed,
    Expired,
    Ended,
}

#[derive(Debug)]
struct ExpectedClaim {
    write: &'static str,
    read: Option<&'static str>,
    status: ClaimStatus,
}

impl ExpectedClaim {
    fn covers(&self, address: &str) -> bool { is_within(self.write, address) || self.read.is_some_and(|read| is_within(read, address)) }

    fn conflicts(&self, write: &str, read: Option<&str>) -> bool {
        let overlaps = |left: &str, right: &str| is_within(left, right) || is_within(right, left);
        overlaps(self.write, write) || self.read.is_some_and(|address| overlaps(address, write)) || read.is_some_and(|address| overlaps(self.write, address))
    }

    fn visible_values(&self, state: &BTreeMap<&'static str, u8>) -> BTreeMap<&'static str, u8> {
        state.iter().filter(|(address, _)| self.covers(address)).map(|(&address, &value)| (address, value)).collect()
    }

    fn updated(&self, state: &BTreeMap<&'static str, u8>, changes: &[(&'static str, Option<u8>)]) -> Option<BTreeMap<&'static str, u8>> {
        let mut next = state.clone();
        for &(address, value) in changes {
            match (is_within(self.write, address), value) {
                (true, Some(value)) => _ = next.insert(address, value),
                (true, None) => _ = next.remove(address),
                (false, value) => (value.as_ref() == state.get(address).filter(|_| self.covers(address))).then_some(())?,
            }
        }
        Some(next)
    }
}

#[derive(Debug, Default)]
struct ClaimModel {
    state: BTreeMap<&'static str, u8>,
    claims: Vec<ExpectedClaim>,
}

impl ClaimModel {
    fn conflicting_users(&self, statuses: &[ClaimStatus], write: &str, read: Option<&str>) -> Vec<String> {
        let conflicts = self.claims.iter().enumerate().filter(|(_, claim)| statuses.contains(&claim.status) && claim.conflicts(write, read));
        sorted_users(conflicts.map(|(user, _)| user.to_string()))
    }

    fn transition(&mut self, statuses: &[ClaimStatus], write: &str, read: Option<&str>, to: ClaimStatus) {
        self.claims.iter_mut().filter(|held| statuses.contains(&held.status) && held.conflicts(write, read)).for_each(|held| held.status = to);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn holder(user: impl Into<String>) -> Holder {
    Holder { user: user.into(), host: "runner".into(), program: "deployer 1.0".into(), command: "apply production".into(), started: Timestamp::UNIX_EPOCH }
}

pub fn over(store: impl Store + 'static) -> Environment { Environment { store: Arc::new(store), root: Path::from("shop/production"), .. } }

pub async fn keeps(environment: &Environment) -> Result<(), Parted> {
    let (store, folder) = (&*environment.store, environment.root.clone().join("conditions"));
    let (key, adjacent) = (folder.clone().join("head"), Path::from(format!("{folder}-2")).join("head"));
    let first = store.write(&key, None, "one".into()).await?;
    assert_matches!((&first, store.write(&key, None, "two".into()).await?), (Some(_), None), "{store} creates a key once");
    let second = store.write(&key, first.as_ref(), "two".into()).await?;
    assert_matches!((&second, store.write(&key, first.as_ref(), "three".into()).await?), (Some(_), None), "{store} replaces the current version alone");
    let found = store.read(&key).await?.map(|entry| (entry.version, entry.bytes));
    assert_eq!(found, second.clone().map(|version| (version, "two".into())), "{store} reads what it wrote last");
    store.write(&adjacent, None, "beside".into()).await?;
    assert_eq!(store.list(&folder).await?, core::slice::from_ref(&key), "{store} ends a prefix at a separator");
    store.remove(&key).await?;
    store.remove(&key).await?;
    assert_eq!(store.write(&key, second.as_ref(), "late".into()).await?, None, "{store} replaces no removed key");
    assert_eq!(store.list(&folder).await?, [], "{store} lists no removed key");
    store.remove(&adjacent).await?;

    let (ann, bob) = (holder("ann"), holder("bob"));
    let held = match tokio::join!(environment.claim::<String, u8>(Scope::everything(), &ann), environment.claim(Scope::everything(), &bob)) {
        (Ok(held), Err(StateFailure::Held { .. })) | (Err(StateFailure::Held { .. }), Ok(held)) => held,
        both => return Err(format!("{store} answered two claims at once with {both:?}").into()),
    };
    held.release().await?;

    let write = |by, address, value| Step::Write { by, changes: vec![(address, value)] };
    let steps = [
        Step::Claim { by: 0, write: "app/web", read: Some("db") },
        Step::Claim { by: 1, write: "app", read: None },
        Step::Claim { by: 1, write: "app/website", read: Some("db") },
        write(0, "app/web", Some(1)),
        write(1, "app/website", Some(2)),
        write(1, "db", Some(3)),
        Step::TakeOver { at: "app/web" },
        write(0, "app/web", Some(1)),
        write(0, "app/web", Some(4)),
        Step::Claim { by: 2, write: "app/web", read: None },
        write(2, "app/web/process", Some(5)),
        write(2, "app/web", None),
        Step::Release { by: 2 },
        Step::Release { by: 1 },
        Step::Release { by: 0 },
    ];
    follows(environment, steps).await
}

pub async fn follows(environment: &Environment, steps: impl IntoIterator<Item = Step, IntoIter: Send> + Send) -> Result<(), Parted> {
    let listed = [ClaimStatus::Active, ClaimStatus::Crashed, ClaimStatus::Expired];
    let (mut model, mut open) = (ClaimModel::default(), BTreeMap::<usize, (usize, Claim<String, u8>)>::new());
    let after_crash = environment.store.is_held(&environment.root.clone().join("nobody")).await?.map_or(ClaimStatus::Crashed, |_| ClaimStatus::Expired);
    for step in steps {
        match &step {
            Step::Claim { by, .. } if open.contains_key(by) => (),
            &Step::Claim { by, write, read } => {
                let requested = ExpectedClaim { write, read, status: ClaimStatus::Active };
                let rivals = model.conflicting_users(&[ClaimStatus::Active, ClaimStatus::Crashed], write, read);
                let user = model.claims.len();
                match environment.claim(Scope::write([write]).reading(read), &holder(user.to_string())).await {
                    Ok(claim) if rivals.is_empty() => {
                        model.transition(&[ClaimStatus::Expired], write, read, ClaimStatus::Ended);
                        model.claims.push(requested);
                        open.insert(by, (user, claim));
                    }
                    Err(StateFailure::Held { holder, address, .. }) if rivals.contains(&holder.user) && requested.covers(address.as_deref().unwrap_or_default()) => (),
                    answer => return Err(format!("{step:?} returned {answer:?} for {model:?}").into()),
                }
            }
            Step::Write { by, changes } =>
                if let Some((user, claim)) = open.get(by) {
                    let answer = claim.update(|draft| changes.iter().try_for_each(|(address, value)| draft.set((*address).to_owned(), *value))).await;
                    let updated = model.claims.get(*user).map(|held| (held.updated(&model.state, changes), held.status));
                    match (answer, updated) {
                        (Ok(()), Some((Some(next), ClaimStatus::Active))) => model.state = next,
                        (Err(StateFailure::Conflict { .. }), Some((None, ClaimStatus::Active))) | (Err(StateFailure::Conflict { .. } | StateFailure::Ended { .. }), Some((_, ClaimStatus::Ended))) =>
                            (),
                        (answer, _) => return Err(format!("{step:?} returned {answer:?} for {model:?}").into()),
                    }
                },
            Step::Release { by } =>
                if let Some((user, claim)) = open.remove(by) {
                    let is_active = model.claims.get(user).is_some_and(|held| held.status == ClaimStatus::Active);
                    match (claim.release().await, is_active) {
                        (Ok(()), true) | (Err(StateFailure::Ended { .. }), false) => (),
                        (answer, _) => return Err(format!("{step:?} returned {answer:?} for {model:?}").into()),
                    }
                    assert_matches!(claim.set(String::new(), Some(0)).await, Err(StateFailure::Ended { .. }), "a released claim writes nothing");
                    model.claims.get_mut(user).into_iter().for_each(|held| held.status = ClaimStatus::Ended);
                },
            Step::Crash { by } => {
                let claim = open.remove(by).and_then(|(user, _)| model.claims.get_mut(user));
                claim.filter(|held| held.status == ClaimStatus::Active).into_iter().for_each(|held| held.status = after_crash);
            }
            Step::TakeOver { at } => {
                let ended = sorted_users(environment.take_over(&Scope::write([at])).await?.into_iter().map(|holder| holder.user));
                assert_eq!(ended, model.conflicting_users(&listed, at, None), "holders ended by {step:?} for {model:?}");
                model.transition(&listed, at, None, ClaimStatus::Ended);
            }
            Step::Wait => {
                sleep(environment.lease * 2).await;
                model.transition(&[ClaimStatus::Crashed], "", None, ClaimStatus::Expired);
            }
        }
        let stored = environment.inspect::<String, u8>().await?;
        let users = sorted_users(stored.claims.into_iter().map(|(holder, _)| holder.user));
        let expected = model.conflicting_users(&listed, "", None);
        assert_eq!((&values(&stored.state), users), (&model.state, expected), "the environment after {step:?}");
        for (user, claim) in open.values() {
            if let Some(held) = model.claims.get(*user).filter(|held| held.status == ClaimStatus::Active) {
                assert_eq!(values(&claim.state()), held.visible_values(&model.state), "claim {user} after {step:?} with {model:?}");
            }
        }
    }
    Ok(())
}

fn sorted_users(users: impl Iterator<Item = String>) -> Vec<String> {
    let mut users = users.collect::<Vec<_>>();
    users.sort_unstable();
    users
}

fn values(state: &Snapshot<String, u8>) -> BTreeMap<&str, u8> { state.iter().map(|(address, value)| (address.as_str(), *value)).collect() }

fn is_within(parent: &str, address: &str) -> bool { parent.is_empty() || address == parent || address.strip_prefix(parent).is_some_and(|suffix| suffix.starts_with('/')) }
