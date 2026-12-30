use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;

use zirbana_kubernetes::KubernetesError;
use zirbana_kubernetes::claims::{AccessMode, Claim, Storage};
use zirbana_kubernetes::program::{Mount, Program};
use zirbana_kubernetes::tasks::Dispatch;
use zirbana_kubernetes_tests::{SharedCluster, deadline};

use crate::host::tasks::{NAME, ended, give_word, prepare, remove, start, supervise};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn claim() -> Claim { Claim { name: "data".to_owned(), access: AccessMode::ReadWriteOnce, storage: Storage::Provisioned { class: None, bytes: const { NonZero::new(1 << 20).unwrap() } } } }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn data_on_a_claim_outlives_its_program_and_stays_while_one_uses_it() -> Result<(), Box<dyn Error + Send + Sync>> {
    let shared = SharedCluster::of_this_run().await?;
    let namespace = shared.namespace("claim").await?;
    let uid = namespace.provide(&claim()).await?.uid;
    let mounting = |script: &str| Program { mounts: [("/data".to_owned(), Mount { claim: claim().name, .. })].into(), ..shared.program(script) };

    let writer = prepare(&namespace, &mounting("echo first >/data/order; until [ -e /tmp/word ]; do sleep 0.1; done")).await?;
    start(&namespace, &writer, deadline(), None).await?;
    assert_matches!(namespace.delete_claim(&claim(), &uid, deadline()).await, Err(KubernetesError::InUse { pods, .. }) if pods.iter().eq([NAME]));
    give_word(&namespace).await?;
    assert_eq!(ended(supervise(&writer, None, Dispatch::Start).await?), Ok((0, None)));

    let reader = namespace.prepare_task("read", mounting("cat /data/order").workload("read", &BTreeMap::new())).await?;
    assert_eq!((ended(supervise(&reader, None, Dispatch::Start).await?), reader.output(10).await?.as_deref()), (Ok((0, None)), Some("first\n")));

    assert_matches!(
        namespace.delete_claim(&claim(), &uid, deadline()).await,
        Err(KubernetesError::InUse { pods, .. }) if pods.iter().eq([NAME, "read"]),
        "Kubernetes keeps a claim for as long as an ended pod names it"
    );
    remove(&namespace, writer).await?;
    remove(&namespace, reader).await?;
    assert_matches!(namespace.delete_claim(&claim(), "the one before", deadline()).await, Err(KubernetesError::Replaced { .. }));
    namespace.delete_claim(&claim(), &uid, deadline()).await?;
    assert_eq!(namespace.claim(&claim().name).await?, None);
    Ok(())
}
