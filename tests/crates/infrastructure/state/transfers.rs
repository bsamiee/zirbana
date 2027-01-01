use core::{assert_matches, error::Error, time::Duration};

use object_store::path::Path;
use proptest::{array::uniform2, collection::vec, property_test};
use rstest::rstest;
use tempfile::TempDir;
use tokio::time::sleep;
use zirbana_faults::{Fault, SweepError, block_on_paused, sweep};
use zirbana_state::{Files, Partition, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::tree::{Part, Tree, claim, plaintext_objects, record, share, text, transfer};
use crate::{encrypted, key, object_count};

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: Part = Part::Partition("");

const MEANWHILE: &[(Part, Option<u8>)] =
    &[(ROOT, Some(2)), (Part::Partition("runs/1"), None), (Part::Document("views/theme"), Some(2)), (Part::Document("runs/notice"), None), (Part::Document("first"), Some(2))];

// --- [TYPES] ---------------------------------------------------------------------------

struct Place {
    partition: Partition,
    lineage: Vec<usize>,
    value: Option<u8>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn value(place: &Partition) -> Result<Option<String>, StateFailure> {
    match ROOT.read(place).await {
        Err(StateFailure::Moved { .. } | StateFailure::Arriving { .. }) => Ok(None),
        found => found,
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [INTERRUPTIONS]

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_tree_is_served_whole_at_one_place_and_arrives_when_a_move_that_met_a_fault_is_repeated(
    #[values(Fault::LostReply, Fault::CrashAfter, Fault::DelayedRequest)] fault: Fault,
    #[values(&[], MEANWHILE)] meanwhile: &[(Part, Option<u8>)],
    #[values(0, 1, 2)] moves: usize,
) -> Result<(), Box<dyn Error>> {
    const LATER: &[(Part, Option<u8>)] = &[(Part::Partition("runs"), Some(3)), (Part::Document("views/size"), Some(3)), (Part::Document("runs/notice"), None), (Part::Document("first"), None)];
    let (ann, bob) = (key()?, key()?);
    let sweeping = sweep(fault, 1, async |point| {
        let [laptop, bucket] = [Memory::default(), Memory::default()];
        let (from, [to, teammate]) = (over(laptop.clone()), [&ann, &bob].map(|key| encrypted(&bucket, key)));
        share(&Partition { root: Path::from("shop/staging"), ..to.clone() }, &(ann.readers() | bob.readers())).await?;
        let mut tree = Tree::planted(&from).await?;
        let others = async {
            sleep(from.lease * 2).await;
            for root in [&from, &to] {
                root.take_over(&Scope::everything()).await?;
            }
            tree.edit(&from, meanwhile).await?;
            for (from, to, path) in [(&from, &to, "later"), (&to, &from, "last")].into_iter().take(moves) {
                transfer(from, to).await?;
                tree.edit(to, LATER).await?;
                tree.attach(to, path).await?;
            }
            Ok::<_, StateFailure>(())
        };
        let (answer, acted) = point.preempt(transfer(&over(laptop.behind(point)), &encrypted(&bucket.behind(point), &ann)), others).await;
        acted?;
        let has_answered = matches!(answer, Some(Ok(())));
        match [value(&from).await?, value(&to).await?] {
            [Some(_), None] if moves > 0 || !has_answered => tree.assert_at(&from, point).await?,
            [None, Some(_)] => tree.assert_at(&to, point).await?,
            [None, None] if !has_answered => (),
            served => return Err(StateFailure::conflict(&from, format_args!("is served as {served:?} after {answer:?}"))),
        }

        transfer(&from, &to).await?;
        tree.assert_at(&teammate, point).await?;
        assert!(moves > 0 || object_count(&from).await? == tree.places(), "{point} leaves one mark for each partition and document");
        tree.renew(&teammate).await?;
        tree.assert_at(&to, point).await?;
        tree.assert_closed(&over(bucket.clone()), point).await;
        let left = (object_count(&to).await?, plaintext_objects(&laptop).await?, plaintext_objects(&bucket).await?);
        assert_eq!(left, (tree.objects(), Vec::new(), Vec::new()), "{point} leaves nothing else at the new place, and no text at the old one");
        Ok::<_, StateFailure>(())
    });
    Ok(sweeping.await?)
}

#[tokio::test(start_paused = true)]
async fn only_the_original_state_can_resume_an_interrupted_move() -> Result<(), SweepError<StateFailure>> {
    sweep(Fault::CrashAfter, 1, async |point| {
        let [first, bucket] = [Memory::default(), Memory::default()];
        ROOT.write(&over(first.clone()), Some(1)).await?;
        let second = first.copied();
        ROOT.write(&over(second.clone()), Some(2)).await?;
        drop(point.run(transfer(&over(first.behind(point)), &over(bucket.behind(point)))).await);
        let places = [first, second, bucket].map(over);
        let [first, second, bucket] = &places;
        sleep(first.lease * 2).await;
        let answers = [transfer(second, bucket).await, transfer(first, bucket).await];
        assert_matches!(&answers, [Ok(()), Err(StateFailure::Conflict { .. })] | [Err(StateFailure::Conflict { .. } | StateFailure::Arriving { .. }), Ok(())], "{point}");
        let mut kept = Vec::new();
        for place in &places {
            kept.extend(value(place).await?);
        }
        kept.sort_unstable();
        assert_eq!(kept, [text(1), text(2)], "{point} one copy of each state");
        Ok(())
    })
    .await
}

// --- [ANSWERS]

#[property_test]
fn a_state_moves_on_from_its_present_place_alone(#[strategy = vec(uniform2(0_usize..4), 1..12)] moves: Vec<[usize; 2]>) {
    block_on_paused(async {
        let [first, another] = [Memory::default(), Memory::default()];
        ROOT.write(&over(first.clone()), Some(0)).await?;
        let copy = first.copied();
        ROOT.write(&over(copy.clone()), Some(1)).await?;
        ROOT.write(&over(another.clone()), Some(2)).await?;
        let begun = [(first, vec![0], Some(0)), (copy, vec![0], Some(1)), (another, vec![1], Some(2)), (Memory::default(), Vec::new(), None)];
        let mut places = begun.map(|(memory, lineage, value)| Place { partition: over(memory), lineage, value });
        for (turn, pair) in (2..).zip(moves) {
            let Ok([source, destination]) = places.get_disjoint_mut(pair) else { continue };
            let answer = transfer(&source.partition, &destination.partition).await;
            match (source.value, destination.value) {
                (Some(_), None) if source.lineage.starts_with(&destination.lineage) => {
                    answer?;
                    source.lineage.push(turn);
                    destination.lineage.clone_from(&source.lineage);
                    destination.value = source.value.take();
                }
                (value, Some(_)) if value.is_some() || source.lineage.is_empty() =>
                    assert_matches!(answer, Err(StateFailure::Conflict { .. }), "{turn} from {:?} onto {:?}", source.lineage, destination.lineage),
                (None, Some(_)) if source.lineage == destination.lineage => answer?,
                (_, None | Some(_)) => assert_matches!(answer, Err(StateFailure::Moved { .. }), "{turn} from {:?} onto {:?}", source.lineage, destination.lineage),
            }
            for Place { partition, lineage, value: expected } in &places {
                assert_eq!(value(partition).await?, expected.map(text), "{lineage:?} after {pair:?}");
            }
        }
        Ok::<_, StateFailure>(())
    })??;
}

#[tokio::test]
async fn a_move_ends_the_claims_it_may_displace_and_is_refused_by_any_other() -> Result<(), Box<dyn Error>> {
    let (folder, bob) = (TempDir::new()?, holder("bob"));
    let from = Partition { lease: Duration::from_millis(500), ..over(Files::new(folder.path().to_owned())) };
    let [occupied, to] = [Memory::default(), Memory::default()].map(over);
    let mut tree = Tree::planted(&from).await?;
    Part::Partition("runs").write(&occupied, Some(8)).await?;
    assert_matches!(transfer(&from, &occupied).await, Err(StateFailure::Conflict { .. }));
    claim(&occupied).await?.release().await?;

    let displaced = [from.clone(), from.child("runs")];
    let [leader, queue] = [claim(&from).await?, claim(&from.child("runs")).await?];
    let attempt = claim(&from.child("runs").child("1")).await?;
    assert_matches!(from.transfer(&to, &bob, &displaced).await, Err(StateFailure::Held { partition, holder, .. }) if partition == "1" && holder.user == "ann");
    record(&queue, 7).await?;
    tree.set(Part::Partition("runs"), Some(7));
    tree.assert_at(&from, "while a run works").await?;
    assert_eq!(object_count(&to).await?, 0);

    attempt.release().await?;
    from.transfer(&to, &bob, &displaced).await?;
    for claim in [&leader, &queue] {
        assert_matches!(record(claim, 8).await, Err(StateFailure::Ended { .. }), "{}", claim.partition());
    }
    tree.assert_at(&to, "with what was written before").await?;
    transfer(&to, &from).await?;
    Ok(tree.assert_at(&from, "back in local files").await?)
}
