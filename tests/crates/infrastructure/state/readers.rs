use core::{assert_matches, error::Error, fmt::Display};
use std::sync::Arc;

use futures::{FutureExt, future::join_all};
use object_store::path::Path;
use proptest::{prelude::prop_assert_eq, property_test, test_runner::TestCaseError};
use rstest::rstest;
use secrecy::ExposeSecret;
use tokio::time::sleep;
use zirbana_faults::{Fault, Schedule, block_on_paused, sweep};
use zirbana_state::{Document, KeyFault, Partition, Readers, Scope, Sealed, StateFailure, StateKey, Store};
use zirbana_state_tests::{Memory, holder, over};

use crate::{entries, key, object_count};

// --- [VALUES] --------------------------------------------------------------------------

const PLAINTEXT: &str = "correct horse";

// --- [FIXTURES] ------------------------------------------------------------------------

fn published(partition: &Partition) -> Document<String> { partition.document("published") }

async fn write(partition: &Partition) -> Result<(), StateFailure> {
    let claim = partition.claim::<String, String>(Scope::everything(), &holder("ann")).await?;
    claim.set("database".into(), Some(PLAINTEXT.into())).await?;
    claim.release().await
}

async fn publish(partition: &Partition) -> Result<(), StateFailure> { published(partition).revise(|_| Ok((PLAINTEXT.to_owned(), ()))).await }

async fn plant(partition: &Partition) -> Result<(), StateFailure> {
    write(partition).await?;
    write(&partition.child("runs")).await?;
    publish(partition).await
}

async fn assert_readable(partition: &Partition, context: impl Display) -> Result<(), StateFailure> {
    for place in [partition.clone(), partition.child("runs")] {
        assert_eq!(entries(&place.inspect().await?.state), [("database", PLAINTEXT)], "{context} {place}");
    }
    assert_eq!(published(partition).read().await?.as_deref(), Some(PLAINTEXT), "{context}");
    Ok(())
}

async fn assert_closed(partition: &Partition, context: impl Display) {
    for place in [partition.clone(), partition.child("runs")] {
        assert_matches!(place.inspect::<String, String>().await, Err(StateFailure::Key { .. }), "{context} {place}");
    }
    assert_matches!(published(partition).read().await, Err(StateFailure::Key { .. }), "{context}");
}

fn encrypted(memory: &Memory, key: &Arc<StateKey>) -> Partition { Partition { key: Some(Arc::clone(key)), ..over(memory.clone()) } }

async fn plaintext_objects(memory: &Memory) -> Result<Vec<Path>, StateFailure> {
    let read = async |path: Path| {
        let stored = memory.read(&path).await?;
        let found = stored.is_some_and(|entry| entry.bytes.windows(PLAINTEXT.len()).any(|window| window == PLAINTEXT.as_bytes()));
        Ok::<_, StateFailure>(found.then_some(path))
    };
    join_all(memory.list(&Path::default()).await?.into_iter().map(read)).await.into_iter().filter_map(Result::transpose).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn one_value_in_open_state_has_readers_of_its_own() -> Result<(), StateFailure> {
    let (memory, ann, bob, eve) = (Memory::default(), key()?, key()?, key()?);
    let exchange = over(memory.clone());
    let claim = exchange.claim::<String, Sealed<String>>(Scope::write(["bob"]), &holder("ann")).await?;
    claim.set("bob".into(), Some(Sealed::new(&PLAINTEXT.to_owned(), Some(ann.readers() | bob.readers()))?)).await?;
    claim.release().await?;
    assert_eq!(plaintext_objects(&memory).await?, [], "nobody else reads it from the store");
    let state = exchange.inspect::<String, Sealed<String>>().await?.state;
    let sealed = state.get(&"bob".to_owned()).ok_or_else(|| StateFailure::conflict(&exchange, "lost the value"))?;
    assert_eq!((sealed.open(Some(&ann))?.as_str(), sealed.open(Some(&bob))?.as_str()), (PLAINTEXT, PLAINTEXT));
    for stranger in [Some(&*eve), None] {
        assert_matches!(sealed.open(stranger), Err(StateFailure::Key { .. }));
    }
    assert_eq!(Sealed::new(&PLAINTEXT.to_owned(), None)?.open(None)?, PLAINTEXT, "a store without a key");
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_remaining_reader_can_retry_an_interrupted_revocation(#[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let (ann, bob) = (key()?, key()?);
    let readers = ann.readers() | bob.readers();
    sweep(fault, 1, async |point| {
        let memory = Memory::default();
        let owner = encrypted(&memory, &ann);
        owner.share(&readers, &holder("ann"), &[]).await?;
        plant(&encrypted(&memory, &bob)).await?;
        assert_readable(&owner, "written by another reader").await?;
        point.run(encrypted(&memory.behind(point), &ann).share(ann.readers(), &holder("ann"), &[])).await;
        sleep(owner.lease * 2).await;
        owner.share(ann.readers(), &holder("ann"), &[]).await?;
        assert_readable(&owner, point).await?;
        assert_closed(&encrypted(&memory, &bob), point).await;
        assert_eq!((plaintext_objects(&memory).await?, object_count(&owner).await?), (Vec::new(), 5), "{point} two heads with checkpoints and a document");
        Ok::<_, StateFailure>(())
    })
    .await?;
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn sharing_a_plain_tree_seals_all_of_it(#[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let ann = key()?;
    sweep(fault, 1, async |point| {
        let memory = Memory::default();
        let owner = encrypted(&memory, &ann);
        plant(&over(memory.clone())).await?;
        point.run(encrypted(&memory.behind(point), &ann).share(ann.readers(), &holder("ann"), &[])).await;
        sleep(owner.lease * 2).await;
        owner.share(ann.readers(), &holder("ann"), &[]).await?;
        assert_readable(&owner, point).await?;
        assert_closed(&over(memory.clone()), point).await;
        assert_eq!(plaintext_objects(&memory).await?, [], "{point}");
        Ok::<_, StateFailure>(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_plain_partition_of_a_sealed_tree_stays_plain() -> Result<(), StateFailure> {
    let (memory, target, ann, bob) = (Memory::default(), Memory::default(), key()?, key()?);
    let [owner, next] = [&memory, &target].map(|store| encrypted(store, &ann));
    let open = |partition: &Partition| Partition { key: None, ..partition.child("notices") };
    plant(&owner).await?;
    write(&open(&owner)).await?;
    publish(&open(&owner)).await?;
    owner.share(&(ann.readers() | bob.readers()), &holder("ann"), &[]).await?;
    owner.transfer(&next, &holder("ann"), &[]).await?;
    assert_eq!(entries(&open(&next).inspect().await?.state), [("database", PLAINTEXT)]);
    assert_eq!(published(&open(&next)).read().await?.as_deref(), Some(PLAINTEXT));
    assert_readable(&encrypted(&target, &bob), "sealed for both readers").await?;
    assert_closed(&over(target), "without a key").await;
    Ok(())
}

#[rstest]
#[case::nothing("", 1)]
#[case::comments_alone("# nobody\n\n", 1)]
#[case::a_word_after_a_comment_and_a_blank_line("# ours\n\nword\n", 3)]
fn a_list_without_keys_names_the_line_to_correct(#[case] text: &str, #[case] expected: usize) {
    assert_matches!(text.parse::<StateKey>(), Err(StateFailure::Key(KeyFault::Unusable { line })) if line == expected);
    assert_matches!(text.parse::<Readers>(), Err(StateFailure::Reader { line }) if line == expected);
}

#[test]
fn a_file_of_keys_can_hold_comments_and_blank_lines() -> Result<(), StateFailure> {
    let texts = [StateKey::generate(), StateKey::generate()];
    let [ann, bob] = texts.each_ref().map(|text| text.expose_secret().parse::<StateKey>());
    let readers = ann?.readers() | bob?.readers();
    let [first, second] = texts.each_ref().map(ExposeSecret::expose_secret);
    assert_eq!(format!("# ann\n{first}\n\n  {second}\n").parse::<StateKey>()?.readers(), &readers);
    assert_eq!(format!("# both\n{readers}").parse::<Readers>()?, readers);
    Ok(())
}

#[tokio::test]
async fn readers_above_a_partition_come_before_those_beside_it() -> Result<(), StateFailure> {
    let (memory, ann, bob, eve) = (Memory::default(), key()?, key()?, key()?);
    let shop = |key: &Arc<StateKey>| Partition { root: Path::from("shop"), ..encrypted(&memory, key) };
    shop(&ann).child("staging").share(&(ann.readers() | bob.readers()), &holder("ann"), &[]).await?;
    write(&shop(&ann)).await?;
    assert_eq!(shop(&ann).child("production").readers().await?.as_ref(), Some(ann.readers()));
    assert_matches!(shop(&eve).child("production").readers().await, Err(StateFailure::Key(KeyFault::Excluded)));
    Ok(())
}

#[tokio::test]
async fn a_reader_added_to_the_list_alone_is_refused() -> Result<(), Box<dyn Error>> {
    let (memory, ann, eve) = (Memory::default(), key()?, key()?);
    let owner = encrypted(&memory, &ann);
    plant(&owner).await?;
    for (name, readers) in [("head", "/value/vault/readers"), ("published", "/value/contents/sealed/vault/readers")] {
        let path = owner.root.clone().join(name);
        let stored = memory.read(&path).await?.ok_or("missing record")?;
        let mut record = str::from_utf8(&stored.bytes)?.parse::<serde_json::Value>()?;
        *record.pointer_mut(readers).ok_or("missing readers")? = serde_json::to_value(ann.readers() | eve.readers())?;
        memory.write(&path, Some(&stored.version), serde_json::to_vec(&record)?.into()).await?;
    }
    assert_matches!(owner.claim::<String, String>(Scope::everything(), &holder("ann")).await, Err(StateFailure::Altered { .. }));
    assert_matches!(publish(&owner).await, Err(StateFailure::Altered { .. }));
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn the_first_claim_with_a_key_seals_an_environment_that_began_without_one(
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), Box<dyn Error>> {
    let ann = key()?;
    sweep(fault, 1, async |point| {
        let memory = Memory::default();
        let owner = encrypted(&memory, &ann);
        let plain = over(memory.clone()).claim::<String, String>(Scope::write(["database"]), &holder("bob")).await?;
        plain.set("database".into(), Some(PLAINTEXT.into())).await?;
        let blocked = owner.claim::<String, String>(Scope::write(["app"]), &holder("ann")).await;
        assert_matches!(blocked, Err(StateFailure::Held { address: Some(address), .. }) if address == "database", "{point} active plaintext writer");
        plain.release().await?;

        point.run(encrypted(&memory.behind(point), &ann).claim::<String, String>(Scope::write(["app"]), &holder("ann"))).await;
        sleep(owner.lease * 2).await;
        let claim = owner.claim::<String, String>(Scope::write(["app"]), &holder("ann")).await?;
        claim.set("app".into(), Some(PLAINTEXT.into())).await?;
        claim.release().await?;
        assert_eq!(plaintext_objects(&memory).await?, [], "{point} plaintext records");
        assert_eq!(entries(&owner.inspect().await?.state), [("app", PLAINTEXT), ("database", PLAINTEXT)], "{point}");
        assert_matches!(over(memory).inspect::<String, String>().await, Err(StateFailure::Key { .. }), "{point}");
        Ok::<_, StateFailure>(())
    })
    .await?;
    Ok(())
}

#[property_test]
fn concurrent_plain_writes_and_transfers_leave_encrypted_values_sealed(schedule: Schedule) {
    let (memory, ann) = (Memory::default(), key()?);
    let (sealed, origin) = (encrypted(&memory, &ann), over(Memory::default()));
    let writing = async |environment: Partition, address: &'static str, value: &str| {
        let claim = match environment.claim::<String, String>(Scope::write([address]), &holder(address)).await {
            Err(StateFailure::Held { .. } | StateFailure::Key(_) | StateFailure::Arriving { .. }) => return Ok(()),
            claimed => claimed?,
        };
        claim.set(address.into(), Some(value.into())).await?;
        claim.release().await
    };
    let moving = async || match origin.transfer(&sealed, &holder("eve"), &[]).await {
        Err(StateFailure::Held { .. } | StateFailure::Conflict { .. }) => Ok(()),
        moved => moved,
    };
    block_on_paused(async {
        writing(origin.clone(), "database", PLAINTEXT).await?;
        let programs = [writing(sealed.clone(), "app", PLAINTEXT).boxed_local(), writing(over(memory.clone()), "plain", "nothing").boxed_local(), moving().boxed_local()];
        schedule.run(programs).await.into_iter().collect::<Result<(), StateFailure>>()?;
        prop_assert_eq!(plaintext_objects(&memory).await?, [], "plaintext records after concurrent writes and transfer");
        Ok::<_, TestCaseError>(())
    })??;
}

#[property_test]
fn a_document_first_sealed_while_a_reader_leaves_is_closed_to_it(schedule: Schedule) {
    let (memory, ann, bob) = (Memory::default(), key()?, key()?);
    let (owner, left) = (encrypted(&memory, &ann), encrypted(&memory, &bob));
    let publishing = async || match publish(&owner).await {
        Err(StateFailure::Held { .. }) => Ok(()),
        published => published,
    };
    let leaving = async || owner.share(ann.readers(), &holder("ann"), &[]).await;
    block_on_paused(async {
        published(&over(memory.clone())).revise(|_| Ok::<_, StateFailure>(("nothing".to_owned(), ()))).await?;
        owner.claim::<String, String>(Scope::everything(), &holder("ann")).await?.release().await?;
        owner.share(&(ann.readers() | bob.readers()), &holder("ann"), &[]).await?;
        schedule.run([publishing().boxed_local(), leaving().boxed_local()]).await.into_iter().collect::<Result<(), StateFailure>>()?;
        let opened = published(&left).read().await.ok().flatten().filter(|text| text == PLAINTEXT);
        prop_assert_eq!(opened, None, "a reader who left opens what was written since");
        Ok::<_, TestCaseError>(())
    })??;
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn transferred_state_inherits_readers_from_the_destination_store(#[values(Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let (ann, bob) = (key()?, key()?);
    let readers = ann.readers() | bob.readers();
    sweep(fault, 1, async |point| {
        let (memory, plain) = (Memory::default(), over(Memory::default()));
        let staging = Partition { root: Path::from("shop/staging"), ..encrypted(&memory, &ann) };
        staging.share(&readers, &holder("ann"), &[]).await?;
        plant(&plain).await?;
        let origin = Partition { key: Some(Arc::clone(&ann)), ..plain };
        point.run(origin.transfer(&encrypted(&memory.behind(point), &ann), &holder("ann"), &[])).await;
        sleep(origin.lease * 2).await;
        origin.transfer(&encrypted(&memory, &ann), &holder("ann"), &[]).await?;
        assert_readable(&encrypted(&memory, &bob), format_args!("{point} inherited reader")).await?;
        assert_eq!(plaintext_objects(&memory).await?, [], "{point}");
        Ok::<_, StateFailure>(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn new_environments_inherit_readers_only_from_accessible_environments() -> Result<(), StateFailure> {
    let (memory, ann, bob, eve) = (Memory::default(), key()?, key()?, key()?);
    let named = |name: &str, key: &Arc<StateKey>| Partition { root: Path::from("shop").join(name), ..encrypted(&memory, key) };
    let readers = ann.readers() | bob.readers();
    assert_matches!(named("staging", &ann).share(bob.readers(), &holder("ann"), &[]).await, Err(StateFailure::Key { .. }), "a reader cannot lock itself out");
    named("staging", &ann).share(&readers, &holder("ann"), &[]).await?;
    for (name, opened, expected) in [("production", &bob, &readers), ("preview", &eve, eve.readers())] {
        let claim = named(name, opened).claim::<String, String>(Scope::everything(), &holder("bob")).await?;
        claim.release().await?;
        assert_eq!(named(name, opened).readers().await?.as_ref(), Some(expected), "readers of {name}");
    }
    let stored = Partition { root: Path::from("shop"), ..over(memory.clone()) }.stored().await?;
    assert_eq!(stored.iter().map(AsRef::as_ref).collect::<Vec<_>>(), ["shop/preview", "shop/production", "shop/staging"]);
    Ok(())
}
