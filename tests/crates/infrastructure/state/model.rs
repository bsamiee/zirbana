use core::assert_matches;
use std::collections::BTreeMap;

use object_store::path::Path;
use tokio::time::sleep;
use zirbana_state::{Claim, Environment, Scope, StateFailure};

use crate::holder;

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
enum Standing {
    Live,
    Crashed,
    Lapsed,
    Ended,
}

#[derive(Debug)]
struct Claimed {
    write: &'static str,
    read: Option<&'static str>,
    standing: Standing,
}

impl Claimed {
    fn covers(&self, address: &str) -> bool { [Some(self.write), self.read].into_iter().flatten().any(|held| is_within(held, address)) }

    fn meets(&self, write: &str, read: Option<&str>) -> bool {
        let pairs = [(Some(self.write), Some(write)), (Some(self.write), read), (self.read, Some(write))];
        pairs.into_iter().any(|pair| if let (Some(ours), Some(theirs)) = pair { is_within(ours, theirs) || is_within(theirs, ours) } else { false })
    }

    fn seen(&self, state: &BTreeMap<String, u8>) -> BTreeMap<String, u8> { state.iter().filter(|(address, _)| self.covers(address)).map(|(address, value)| (address.clone(), *value)).collect() }

    fn drafted(&self, state: &BTreeMap<String, u8>, changes: &[(&'static str, Option<u8>)]) -> Option<BTreeMap<String, u8>> {
        changes.iter().try_fold(state.clone(), |mut next, (address, value)| {
            let is_same = value.as_ref() == next.get(*address).filter(|_| self.covers(address));
            (is_same || is_within(self.write, address)).then_some(())?;
            next.retain(|held, _| is_same || held != address);
            next.extend(value.filter(|_| !is_same).map(|value| ((*address).to_owned(), value)));
            Some(next)
        })
    }
}

#[derive(Debug, Default)]
struct Model {
    state: BTreeMap<String, u8>,
    claims: Vec<Claimed>,
}

impl Model {
    fn meeting(&self, standings: &[Standing], write: &str, read: Option<&str>) -> Vec<String> {
        let claims = self.claims.iter().enumerate().filter(|(_, held)| standings.contains(&held.standing) && held.meets(write, read));
        claims.map(|(user, _)| user.to_string()).collect()
    }

    fn end(&mut self, standings: &[Standing], write: &str, read: Option<&str>, to: Standing) {
        self.claims.iter_mut().filter(|held| standings.contains(&held.standing) && held.meets(write, read)).for_each(|held| held.standing = to);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn keeps(environment: &Environment) -> Result<(), Parted> {
    let (store, folder) = (&*environment.store, environment.root.clone().join("conditions"));
    let (key, beside) = (folder.clone().join("head"), Path::from(format!("{folder}-2")).join("head"));
    let first = store.write(&key, None, "one".into()).await?;
    assert_matches!((&first, store.write(&key, None, "two".into()).await?), (Some(_), None), "{store} creates a key once");
    let second = store.write(&key, first.as_ref(), "two".into()).await?;
    assert_matches!((&second, store.write(&key, first.as_ref(), "three".into()).await?), (Some(_), None), "{store} replaces the current version alone");
    let found = store.read(&key).await?.map(|found| (Some(found.version), found.bytes));
    assert_eq!(found, Some((second.clone(), "two".into())), "{store} reads what it wrote last");
    store.write(&beside, None, "beside".into()).await?;
    assert_eq!(store.list(&folder).await?, core::slice::from_ref(&key), "{store} ends a prefix at a separator");
    store.remove(&key).await?;
    store.remove(&key).await?;
    assert_eq!(store.write(&key, second.as_ref(), "late".into()).await?, None, "{store} replaces no removed key");
    assert_eq!(store.list(&folder).await?, [], "{store} lists no removed key");
    store.remove(&beside).await?;

    let (ann, bob) = (holder("ann"), holder("bob"));
    let held = match tokio::join!(environment.claim::<String, u8>(Scope::everything(), &ann), environment.claim(Scope::everything(), &bob)) {
        (Ok(held), Err(StateFailure::Held { .. })) | (Err(StateFailure::Held { .. }), Ok(held)) => held,
        both => return Err(format!("{store} answered two claims at once with {both:?}").into()),
    };
    held.release().await?;

    let written = |by, address, value| Step::Write { by, changes: vec![(address, value)] };
    let steps = [
        Step::Claim { by: 0, write: "app/web", read: Some("db") },
        Step::Claim { by: 1, write: "app", read: None },
        Step::Claim { by: 1, write: "app/website", read: Some("db") },
        written(0, "app/web", Some(1)),
        written(1, "app/website", Some(2)),
        written(1, "db", Some(3)),
        Step::TakeOver { at: "app/web" },
        written(0, "app/web", Some(4)),
        Step::Claim { by: 2, write: "app/web", read: None },
        written(2, "app/web/process", Some(5)),
        written(2, "app/web", None),
        Step::Release { by: 2 },
        Step::Release { by: 1 },
        Step::Release { by: 0 },
    ];
    follows(environment, steps).await
}

pub async fn follows(environment: &Environment, steps: impl IntoIterator<Item = Step, IntoIter: Send> + Send) -> Result<(), Parted> {
    let (mut model, mut open) = (Model::default(), BTreeMap::<usize, (usize, Claim<String, u8>)>::new());
    let crashed = environment.store.is_held(&environment.root.clone().join("nobody")).await?.map_or(Standing::Crashed, |_| Standing::Lapsed);
    for step in steps {
        match &step {
            Step::Claim { by, .. } if open.contains_key(by) => (),
            &Step::Claim { by, write, read } => {
                let rivals = model.meeting(&[Standing::Live, Standing::Crashed], write, read);
                let user = model.claims.len();
                match environment.claim(Scope::write([write]).reading(read), &holder(user.to_string())).await {
                    Ok(claim) if rivals.is_empty() => {
                        model.end(&[Standing::Lapsed], write, read, Standing::Ended);
                        model.claims.push(Claimed { write, read, standing: Standing::Live });
                        open.insert(by, (user, claim));
                    }
                    Err(StateFailure::Held { holder, address, .. }) if rivals.contains(&holder.user) && [Some(write), read].into_iter().flatten().any(|ours| is_within(ours, address.as_deref().unwrap_or_default())) => (),
                    answer => return Err(format!("{step:?} answered {answer:?} beside {model:?}").into()),
                }
            }
            Step::Write { by, changes } =>
                if let Some((user, claim)) = open.get(by) {
                    let before = values(&claim.state());
                    let answer = claim.update(|draft| changes.iter().try_for_each(|(address, value)| draft.set((*address).to_owned(), *value))).await;
                    let drafted = model.claims.get(*user).map(|held| (held.drafted(&model.state, changes), held.standing));
                    let is_empty = model.claims.get(*user).and_then(|held| held.drafted(&before, changes)).as_ref() == Some(&before);
                    match (answer, drafted) {
                        (Ok(()), Some((Some(next), Standing::Live))) => model.state = next,
                        (Ok(()), Some((_, Standing::Ended))) if is_empty => (),
                        (Err(StateFailure::Conflict { .. }), Some((None, Standing::Live))) | (Err(StateFailure::Conflict { .. } | StateFailure::Ended { .. }), Some((_, Standing::Ended))) => (),
                        (answer, _) => return Err(format!("{step:?} answered {answer:?} beside {model:?}").into()),
                    }
                },
            Step::Release { by } =>
                if let Some((user, claim)) = open.remove(by) {
                    let is_live = model.claims.get(user).is_some_and(|held| held.standing == Standing::Live);
                    match (claim.release().await, is_live) {
                        (Ok(()), true) | (Err(StateFailure::Ended { .. }), false) => (),
                        (answer, _) => return Err(format!("{step:?} answered {answer:?} beside {model:?}").into()),
                    }
                    assert_matches!(claim.set(String::new(), Some(0)).await, Err(StateFailure::Ended { .. }), "a released claim writes nothing");
                    model.claims.get_mut(user).into_iter().for_each(|held| held.standing = Standing::Ended);
                },
            Step::Crash { by } => {
                let gone = open.remove(by).map(|(user, _)| user);
                gone.and_then(|user| model.claims.get_mut(user)).filter(|held| held.standing == Standing::Live).into_iter().for_each(|held| held.standing = crashed);
            }
            Step::TakeOver { at } => {
                let standing = [Standing::Live, Standing::Crashed, Standing::Lapsed];
                let mut ended = environment.take_over(&Scope::write([at])).await?.into_iter().map(|holder| holder.user).collect::<Vec<_>>();
                ended.sort_unstable();
                let mut met = model.meeting(&standing, at, None);
                met.sort_unstable();
                assert_eq!(ended, met, "holders ended by {step:?} beside {model:?}");
                model.end(&standing, at, None, Standing::Ended);
            }
            Step::Wait => {
                sleep(environment.lease * 2).await;
                model.end(&[Standing::Crashed], "", None, Standing::Lapsed);
            }
        }
        let stored = environment.inspect::<String, u8>().await?;
        let mut users = stored.claims.into_iter().map(|(holder, _)| holder.user).collect::<Vec<_>>();
        users.sort_unstable();
        let mut standing = model.meeting(&[Standing::Live, Standing::Crashed, Standing::Lapsed], "", None);
        standing.sort_unstable();
        assert_eq!((values(&stored.state), users), (model.state.clone(), standing), "the environment after {step:?}");
        for (user, claim) in open.values() {
            let live = model.claims.get(*user).filter(|held| held.standing == Standing::Live);
            live.into_iter().for_each(|held| assert_eq!(values(&claim.state()), held.seen(&model.state), "what claim {user} sees after {step:?}: {model:?}"));
        }
    }
    Ok(())
}

fn values(state: &zirbana_state::Snapshot<String, u8>) -> BTreeMap<String, u8> { state.iter().map(|(address, value)| (address.clone(), *value)).collect() }

fn is_within(parent: &str, address: &str) -> bool { parent.is_empty() || address == parent || address.starts_with(&format!("{parent}/")) }
