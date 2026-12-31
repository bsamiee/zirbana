use core::{assert_matches, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::StreamExt;
use object_store::path::Path;
use tokio::time::{sleep, timeout};
use zirbana_state::{Claim, Partition, Scope, Snapshot, StateFailure, store::Since};
use zirbana_state_tests::holder;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ADDRESSES: [&str; 5] = ["", "app", "app/web", "app/website", "db"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) enum Step {
    Claim { by: usize, write: &'static str, read: Option<&'static str>, except: Option<&'static str> },
    Write { by: usize, changes: Vec<(&'static str, Option<u8>)> },
    GiveUp { by: usize, at: &'static str },
    Release { by: usize },
    Crash { by: usize },
    TakeOver { at: &'static str },
    Wait,
}

#[derive(Debug, derive_more::Display, derive_more::Error, derive_more::From)]
pub(crate) enum Parted {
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
struct ExpectedScope {
    write: &'static str,
    read: Option<&'static str>,
    except: BTreeSet<&'static str>,
}

impl ExpectedScope {
    fn requested(&self) -> Scope { Scope::write([self.write]).reading(self.read).except(&self.except) }

    fn excepts(&self, address: &str) -> bool { self.except.iter().any(|except| is_within(except, address)) }

    fn writes(&self, address: &str) -> bool { is_within(self.write, address) && !self.excepts(address) }

    fn covers(&self, address: &str) -> bool { self.writes(address) || self.read.is_some_and(|read| is_within(read, address)) && !self.excepts(address) }

    fn is_everything(&self) -> bool { self.write.is_empty() && self.except.is_empty() }

    fn conflicts(&self, other: &Self) -> bool {
        let is_shared = |address: &str| self.writes(address) && other.covers(address) || self.covers(address) && other.writes(address);
        self.is_everything() || other.is_everything() || ADDRESSES.into_iter().any(is_shared)
    }
}

#[derive(Debug)]
struct ExpectedClaim {
    scope: ExpectedScope,
    status: ClaimStatus,
}

impl ExpectedClaim {
    fn visible(&self, state: &BTreeMap<&'static str, u8>) -> BTreeMap<&'static str, u8> {
        state.iter().filter(|(address, _)| self.scope.covers(address)).map(|(&address, &value)| (address, value)).collect()
    }

    fn updated(&self, state: &BTreeMap<&'static str, u8>, changes: &[(&'static str, Option<u8>)]) -> Option<BTreeMap<&'static str, u8>> {
        let (visible, mut next) = (self.visible(state), state.clone());
        for &(address, value) in changes {
            match (self.scope.writes(address), value) {
                (true, Some(value)) => _ = next.insert(address, value),
                (true, None) => _ = next.remove(address),
                (false, value) => (value.as_ref() == visible.get(address)).then_some(())?,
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
    fn users(&self, statuses: &[ClaimStatus], concerns: impl Fn(&ExpectedScope) -> bool) -> Vec<String> {
        let selected = self.claims.iter().enumerate().filter(|(_, claim)| statuses.contains(&claim.status) && concerns(&claim.scope));
        sorted_users(selected.map(|(user, _)| user.to_string()))
    }

    fn transition(&mut self, statuses: &[ClaimStatus], concerns: impl Fn(&ExpectedScope) -> bool, to: ClaimStatus) {
        self.claims.iter_mut().filter(|held| statuses.contains(&held.status) && concerns(&held.scope)).for_each(|held| held.status = to);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn keeps(environment: &Partition) -> Result<(), Parted> {
    let (store, root) = (&*environment.store, environment.root.clone().join("store"));
    let folder = root.clone().join("conditions");
    let (key, adjacent) = (folder.clone().join("head"), Path::from(format!("{folder}-2")).join("head"));
    let first = store.write(&key, None, "one".into()).await?;
    assert_matches!((&first, store.write(&key, None, "two".into()).await?), (Some(_), None), "{store} creates a key once");
    let second = store.write(&key, first.as_ref(), "two".into()).await?;
    assert_matches!((&second, store.write(&key, first.as_ref(), "three".into()).await?), (Some(_), None), "{store} replaces the current version alone");
    let found = store.read(&key).await?.map(|entry| (entry.version, entry.bytes));
    assert_eq!(found, second.clone().map(|version| (version, "two".into())), "{store} reads what it wrote last");
    assert_matches!(store.read_since(&key, second.as_ref()).await?, Since::Unchanged, "{store} answers a known version");
    assert_matches!(store.read_since(&key, first.as_ref()).await?, Since::Changed(Some(entry)) if entry.bytes == "two", "{store} answers a former version");
    store.write(&adjacent, None, "beside".into()).await?;
    assert_eq!(store.list(&folder).await?, core::slice::from_ref(&key), "{store} ends a prefix at a separator");
    let (above, within) = (store.folders(&root).await?, store.folders(&folder).await?);
    assert_eq!((above, within), (BTreeSet::from([folder.clone(), Path::from(format!("{folder}-2"))]), BTreeSet::new()), "{store} names each folder once");
    store.remove(&key).await?;
    store.remove(&key).await?;
    assert_eq!(store.write(&key, second.as_ref(), "late".into()).await?, None, "{store} replaces no removed key");
    assert_eq!(store.list(&folder).await?, [], "{store} lists no removed key");
    store.remove(&adjacent).await?;

    let dated = environment.document::<u8>("dated");
    dated.revise(|_| Ok::<_, StateFailure>((1, ()))).await?;
    let (at, now) = (dated.read_dated().await?.map(|(at, _)| at), environment.time().await?);
    assert!(at.is_some_and(|at| at <= now), "{store} dates a write at {at:?} and tells {now}");
    dated.remove().await?;

    let (ann, bob) = (holder("ann"), holder("bob"));
    let held = match tokio::join!(environment.claim::<String, u8>(Scope::everything(), &ann), environment.claim(Scope::everything(), &bob)) {
        (Ok(held), Err(StateFailure::Held { .. })) | (Err(StateFailure::Held { .. }), Ok(held)) => held,
        both => return Err(format!("{store} answered two claims at once with {both:?}").into()),
    };
    held.release().await?;

    let write = |by, address, value| Step::Write { by, changes: vec![(address, value)] };
    let steps = [
        Step::Claim { by: 0, write: "app/web", read: Some("db"), except: None },
        Step::Claim { by: 1, write: "app", read: None, except: None },
        Step::Claim { by: 1, write: "app", read: Some("db"), except: Some("app/web") },
        write(0, "app/web", Some(1)),
        write(1, "app/website", Some(2)),
        write(1, "db", Some(3)),
        Step::GiveUp { by: 1, at: "app/website" },
        Step::Claim { by: 2, write: "app/website", read: None, except: None },
        write(2, "app/website", Some(6)),
        write(1, "app/website", Some(7)),
        Step::Release { by: 2 },
        Step::TakeOver { at: "app/web" },
        write(0, "app/web", Some(1)),
        write(0, "app/web", Some(4)),
        Step::Claim { by: 2, write: "app/web", read: None, except: None },
        write(2, "app/web/process", Some(5)),
        write(2, "app/web", None),
        Step::Release { by: 2 },
        Step::Release { by: 1 },
        Step::Release { by: 0 },
    ];
    follows(environment, steps).await
}

pub(crate) async fn notifies(partition: &Partition) -> Result<(), Parted> {
    let document = partition.document::<u8>("announced");
    let mut changes = pin!(document.changes(Duration::from_hours(1)));
    changes.next().await.transpose()?;
    for version in 1..=3 {
        document.revise(|_| Ok::<_, StateFailure>((version, ()))).await?;
        let change = timeout(Duration::from_secs(20), changes.next()).await;
        assert_matches!(change, Ok(Some(Ok(()))), "{} tells of version {version} before the next question", partition.store);
    }
    Ok(())
}

pub(crate) async fn follows(environment: &Partition, steps: impl IntoIterator<Item = Step, IntoIter: Send> + Send) -> Result<(), Parted> {
    let listed = [ClaimStatus::Active, ClaimStatus::Crashed, ClaimStatus::Expired];
    let (mut model, mut open) = (ClaimModel::default(), BTreeMap::<usize, (usize, Claim<String, u8>)>::new());
    let after_crash = environment.store.locks().map_or(ClaimStatus::Crashed, |_| ClaimStatus::Expired);
    for step in steps {
        match &step {
            Step::Claim { by, .. } if open.contains_key(by) => (),
            &Step::Claim { by, write, read, except } => {
                let requested = ExpectedScope { write, read, except: except.into_iter().collect() };
                let unended = [ClaimStatus::Active, ClaimStatus::Crashed];
                let (rivals, whole) = (model.users(&unended, |held| held.conflicts(&requested)), model.users(&unended, ExpectedScope::is_everything));
                let user = model.claims.len();
                match environment.claim(requested.requested(), &holder(user.to_string())).await {
                    Ok(claim) if rivals.is_empty() => {
                        model.transition(&[ClaimStatus::Expired], |held| held.conflicts(&requested), ClaimStatus::Ended);
                        model.claims.push(ExpectedClaim { scope: requested, status: ClaimStatus::Active });
                        open.insert(by, (user, claim));
                    }
                    Err(StateFailure::Held { holder, address, .. })
                        if rivals.contains(&holder.user) && (requested.covers(address.as_deref().unwrap_or_default()) || address.is_none() && whole.contains(&holder.user)) => {}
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
            &Step::GiveUp { by, at } =>
                if let Some((claim, expected)) = open.get(&by).and_then(|(user, claim)| Some((claim, model.claims.get_mut(*user)?))) {
                    expected.scope.except.insert(at);
                    match (claim.narrow(expected.scope.requested()).await, expected.status) {
                        (Ok(()), ClaimStatus::Active) | (Err(StateFailure::Ended { .. }), ClaimStatus::Ended) => (),
                        (answer, _) => return Err(format!("{step:?} returned {answer:?}").into()),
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
                let unlocked = ExpectedScope { write: at, read: None, except: BTreeSet::new() };
                let ended = sorted_users(environment.take_over(&Scope::write([at])).await?.into_iter().map(|holder| holder.user));
                assert_eq!(ended, model.users(&listed, |held| held.conflicts(&unlocked)), "holders ended by {step:?} for {model:?}");
                model.transition(&listed, |held| held.conflicts(&unlocked), ClaimStatus::Ended);
            }
            Step::Wait => {
                sleep(environment.lease * 2).await;
                model.transition(&[ClaimStatus::Crashed], |_| true, ClaimStatus::Expired);
            }
        }
        let stored = environment.inspect::<String, u8>().await?;
        let users = sorted_users(stored.claims.into_iter().map(|(holder, _)| holder.user));
        let expected = model.users(&listed, |_| true);
        assert_eq!((&values(&stored.state), users), (&model.state, expected), "the environment after {step:?}");
        for within in ADDRESSES {
            let read = environment.read::<String, u8>(&Scope::write([within])).await?;
            let written = model.state.iter().filter(|(address, _)| is_within(within, address)).map(|(&address, &value)| (address, value)).collect::<BTreeMap<_, _>>();
            assert_eq!(values(&read), written, "`{within}` after {step:?}");
        }
        for (user, claim) in open.values() {
            if let Some(held) = model.claims.get(*user).filter(|held| held.status == ClaimStatus::Active) {
                assert_eq!(values(&claim.state()), held.visible(&model.state), "claim {user} after {step:?} with {model:?}");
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
