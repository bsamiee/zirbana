use core::{assert_matches, error::Error};
use std::{collections::BTreeSet, sync::Arc};

use object_store::path::Path;
use rstest::rstest;
use secrecy::ExposeSecret;
use tokio::time::sleep;
use zirbana_faults::{Fault, interleave, sweep};
use zirbana_state::{KeyFault, Partition, Readers, Scope, Sealed, StateFailure, StateKey, Store};
use zirbana_state_tests::{Memory, holder, over};

use crate::tree::{Part, Tree, claim, plaintext_objects, share, text, transfer};
use crate::{begun, encrypted, key, object_count};

// --- [VALUES] --------------------------------------------------------------------------

const DOCUMENT: Part = Part::Document("first");

// --- [TESTS] ---------------------------------------------------------------------------

// --- [KEYS]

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
async fn one_value_in_open_state_has_readers_of_its_own() -> Result<(), StateFailure> {
    let (memory, ann, bob, eve) = (Memory::default(), key()?, key()?, key()?);
    let exchange = over(memory.clone());
    let claim = exchange.claim::<String, Sealed<String>>(Scope::write(["bob"]), &holder("ann")).await?;
    claim.set("bob".into(), Some(Sealed::new(&text(1), Some(ann.readers() | bob.readers()))?)).await?;
    claim.release().await?;
    assert_eq!(plaintext_objects(&memory).await?, [], "nobody else reads it from the store");
    let state = exchange.inspect::<String, Sealed<String>>().await?.state;
    let sealed = state.get(&"bob".to_owned()).ok_or_else(|| StateFailure::conflict(&exchange, "lost the value"))?;
    assert_eq!([sealed.open(Some(&ann))?, sealed.open(Some(&bob))?], [text(1), text(1)]);
    for stranger in [Some(&*eve), None] {
        assert_matches!(sealed.open(stranger), Err(StateFailure::Key { .. }));
    }
    assert_eq!(Sealed::new(&text(1), None)?.open(None)?, text(1), "a store without a key");
    Ok(())
}

// --- [ENVIRONMENTS]

#[rstest]
#[tokio::test(start_paused = true)]
async fn an_interrupted_change_of_readers_is_finished_by_the_next(
    #[values(0, 1)] earlier_changes: usize,
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), Box<dyn Error>> {
    let (ann, bob) = (key()?, key()?);
    sweep(fault, 1, async |point| {
        let memory = Memory::default();
        let ([owner, left], plain) = ([&ann, &bob].map(|key| encrypted(&memory, key)), over(memory.clone()));
        let mut tree = Tree::planted(&plain).await?;
        for _ in 0..earlier_changes {
            share(&owner, &(ann.readers() | bob.readers())).await?;
            tree.renew(&left).await?;
        }
        drop(point.run(share(&encrypted(&memory.behind(point), &ann), ann.readers())).await);
        sleep(owner.lease * 2).await;
        share(&owner, ann.readers()).await?;
        tree.assert_at(&owner, point).await?;
        tree.assert_closed(&left, point).await;
        tree.assert_closed(&plain, point).await;
        assert_eq!((plaintext_objects(&memory).await?, object_count(&owner).await?), (Vec::new(), tree.objects()), "{point}");
        Ok::<_, StateFailure>(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_plain_partition_of_a_sealed_tree_stays_plain() -> Result<(), StateFailure> {
    let (memory, target, ann, bob) = (Memory::default(), Memory::default(), key()?, key()?);
    let [owner, next] = [&memory, &target].map(|store| encrypted(store, &ann));
    let open = |environment: &Partition| Partition { key: None, ..environment.child("notices") };
    let (sealed, plain) = (Tree::planted(&owner).await?, Tree::planted(&open(&owner)).await?);
    share(&owner, &(ann.readers() | bob.readers())).await?;
    transfer(&owner, &next).await?;
    plain.assert_at(&open(&next), "without a key").await?;
    sealed.assert_at(&encrypted(&target, &bob), "sealed for both readers").await?;
    sealed.assert_closed(&over(target), "without a key").await;
    Ok(())
}

#[tokio::test]
async fn new_environments_inherit_the_readers_above_them_before_those_beside_them() -> Result<(), StateFailure> {
    let (memory, ann, bob, eve) = (Memory::default(), key()?, key()?, key()?);
    let shop = |key: &Arc<StateKey>| Partition { root: Path::from("shop"), ..encrypted(&memory, key) };
    let (staging, readers) = (shop(&ann).child("staging"), ann.readers() | bob.readers());
    assert_matches!(share(&staging, bob.readers()).await, Err(StateFailure::Key { .. }), "a reader cannot lock itself out");
    share(&staging, &readers).await?;
    for (name, opened, expected) in [("production", &bob, &readers), ("preview", &eve, eve.readers())] {
        let environment = shop(opened).child(name);
        claim(&environment).await?.release().await?;
        assert_eq!(environment.readers().await?.as_ref(), Some(expected), "readers of {name}");
    }
    claim(&shop(&ann)).await?.release().await?;
    assert_eq!(shop(&ann).child("later").readers().await?.as_ref(), Some(ann.readers()), "of the partition above");
    assert_matches!(shop(&eve).child("later").readers().await, Err(StateFailure::Key(KeyFault::Excluded)));
    Ok(())
}

// --- [SEALING]

#[tokio::test(start_paused = true)]
async fn the_first_claim_with_a_key_seals_an_environment_whatever_a_program_without_one_does() -> Result<(), Box<dyn Error>> {
    let ann = key()?;
    let writing = async |environment: Partition, address: &'static str, value: String| {
        let claim = match environment.claim::<String, String>(Scope::write([address]), &holder(address)).await {
            Err(StateFailure::Held { .. } | StateFailure::Key(_)) => return Ok(None),
            claimed => claimed?,
        };
        claim.set(address.to_owned(), Some(value)).await?;
        claim.release().await.map(|()| Some(address))
    };
    let interleaving = interleave(async |point| {
        let memory = Memory::default();
        let (plain, owner) = (begun(&memory).await?, encrypted(&memory, &ann));
        let before = writing(plain.clone(), "database", text(1)).await?;
        let (beside, sealed) = (writing(over(memory.behind(&point.first)), "plain", "nothing".to_owned()), writing(encrypted(&memory.behind(&point.second), &ann), "app", text(2)));
        let (beside, sealed) = point.run(beside, sealed).await;
        let written = [before, beside?, sealed?, writing(owner.clone(), "last", text(3)).await?].into_iter().flatten().collect::<BTreeSet<_>>();
        let state = owner.inspect::<String, String>().await?.state;
        assert_eq!((state.addresses().map(String::as_str).collect(), state.get(&"database".to_owned())), (written, Some(&text(1))), "{point}");
        assert_eq!((plaintext_objects(&memory).await?, object_count(&owner).await?), (Vec::new(), 2), "{point}");
        assert_matches!(plain.inspect::<String, String>().await, Err(StateFailure::Key { .. }), "{point}");
        Ok::<_, StateFailure>(())
    });
    Ok(interleaving.await?)
}

#[tokio::test(start_paused = true)]
async fn a_reader_who_leaves_opens_nothing_that_is_sealed_since() -> Result<(), Box<dyn Error>> {
    let (ann, bob) = (key()?, key()?);
    let interleaving = interleave(async |point| {
        let memory = Memory::default();
        DOCUMENT.write(&begun(&memory).await?, Some(1)).await?;
        let [owner, left] = [&ann, &bob].map(|key| encrypted(&memory, key));
        claim(&owner).await?.release().await?;
        share(&owner, &(ann.readers() | bob.readers())).await?;
        let [leaving, publishing] = [&point.first, &point.second].map(|point| encrypted(&memory.behind(point), &ann));
        let (shared, published) = point.run(share(&leaving, ann.readers()), DOCUMENT.write(&publishing, Some(2))).await;
        shared?;
        assert_matches!(published, Ok(()) | Err(StateFailure::Held { .. }), "{point}");
        assert_ne!(DOCUMENT.read(&left).await.ok().flatten(), Some(text(2)), "{point} what was written since");
        Ok::<_, StateFailure>(())
    });
    Ok(interleaving.await?)
}

#[tokio::test]
async fn a_reader_added_to_the_list_alone_is_refused() -> Result<(), Box<dyn Error>> {
    let (memory, ann, eve) = (Memory::default(), key()?, key()?);
    let owner = encrypted(&memory, &ann);
    claim(&owner).await?.release().await?;
    DOCUMENT.write(&owner, Some(1)).await?;
    for path in ["head", "documents/first/head"].map(|name| Path::from(format!("{}/{name}", owner.root))) {
        let stored = memory.read(&path).await?.ok_or("missing record")?;
        let mut record = str::from_utf8(&stored.bytes)?.parse::<serde_json::Value>()?;
        *record.pointer_mut("/value/vault/readers").ok_or("missing readers")? = serde_json::to_value(ann.readers() | eve.readers())?;
        memory.write(&path, Some(&stored.version), serde_json::to_vec(&record)?.into()).await?;
    }
    assert_matches!(claim(&owner).await, Err(StateFailure::Altered { .. }));
    assert_matches!(DOCUMENT.write(&owner, Some(2)).await, Err(StateFailure::Altered { .. }));
    Ok(())
}
