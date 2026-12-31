use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeSet;

use nonempty_collections::nev;
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker_tests::{Endpoint, Network, Outage, Service};
use zirbana_k3s::configuration::{NodeName, ObjectStorage, Token};
use zirbana_k3s::membership::Reason;
use zirbana_k3s::recovery::{Outcome, Stage};
use zirbana_k3s::snapshots::Unrestorable;
use zirbana_k3s::{K3sError, Members, connect};
use zirbana_k3s_tests::{Hosts, NEWER, converge, policy};
use zirbana_object_storage::REGION;

use crate::host::{read_marks, voters, write_mark};

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_mins(5);

const INVOCATION: &str = "systemctl show --property=InvocationID --value k3s";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn create_bucket(network: &Network) -> Result<(ObjectStorage, Endpoint), Box<dyn Error + Send + Sync>> {
    const KEY: AccessKey<'static> = AccessKey { id: "admin", secret: "admin-trial", session_token: None };
    let service = Service::seaweedfs(KEY.id, KEY.secret)?;
    let joined = network.join(&service.container)?;
    zirbana_object_storage::Endpoint::new(&service.url(), REGION).open(KEY).s3().create_bucket().bucket("snapshots").send().await?;
    let endpoint = format!("http://{}:{}", joined.address, service.port).parse()?;
    let storage = ObjectStorage { endpoint, region: REGION.to_owned(), bucket: "snapshots".to_owned(), folder: "trial".to_owned(), access_key: KEY.id.to_owned(), secret_key: KEY.secret.into(), .. };
    Ok((storage, joined))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_cluster_comes_back_from_its_bucket_after_all_of_its_servers_were_lost() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (mut hosts, policy) = (Hosts::launch(["a"], &[NEWER]).await?, policy());
    let (storage, _joined) = create_bucket(&hosts.network).await?;
    let (first, second) = (hosts.topology(&["a"], NEWER, "first", Some(&storage))?, hosts.topology(&["a"], NEWER, "second", Some(&storage))?);
    let members = Members { topology: &first, machines: &hosts.machines, policy: &policy, .. };
    converge(members).await?;
    write_mark(members, "kept").await?;
    let snapshot = members.take_snapshot("trial").await?;
    write_mark(members, "late").await?;
    converge(Members { topology: &second, ..members }).await?;

    hosts.replace("a").await?;
    hosts.add(["b"]).await?;
    let (topology, fenced) = (hosts.topology(&["a", "b"], NEWER, "second", Some(&storage))?, BTreeSet::from(["a".into(), "b".into()]));
    let members = Members { topology: &topology, machines: &hosts.machines, fenced: &fenced, policy: &policy };
    let refused = members.recover(snapshot.clone().into(), &"second".parse()?, WITHIN, async |_| Ok::<_, K3sError>(()), async |_| ()).await;
    assert_matches!(refused, Err(K3sError::Unrestorable(Unrestorable::OtherToken { .. })));

    let (token, saved) = ("first".parse::<Token>()?, RefCell::new(None));
    let dying = async |stage: Stage| match stage {
        Stage::Clearing { .. } => Err("the program died before it could save this stage".into()),
        stage => {
            saved.replace(Some(stage));
            Ok::<_, Box<dyn Error + Send + Sync>>(())
        }
    };
    let died = members.recover(snapshot.into(), &token, WITHIN, dying, async |_| Ok::<Option<String>, Box<dyn Error + Send + Sync>>(None)).await;
    let stage = saved.take().ok_or("no stage was saved")?;
    assert_matches!((&died, &stage), (Err(_), Stage::Restoring { .. }), "a program that dies right after it restored the database");
    let outcome = members.recover(stage, &token, WITHIN, async |_| Ok::<_, K3sError>(()), async |_| ()).await?;
    assert_eq!(outcome, Outcome::Recovered { volumes: Vec::new() });
    assert_eq!((voters(members).await?, read_marks(members).await?), (["a", "b"].map(NodeName::from).into(), BTreeSet::from(["kept".to_owned()])));
    Ok(())
}

#[tokio::test]
async fn a_recovery_reads_the_snapshot_and_asks_for_each_host_before_it_stops_the_cluster() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (hosts, policy) = (Hosts::launch(["a", "b"], &[NEWER]).await?, policy());
    let (topology, both) = (hosts.topology(&["a"], NEWER, "first", None)?, hosts.topology(&["a", "b"], NEWER, "first", None)?);
    let members = Members { topology: &topology, machines: &hosts.machines, policy: &policy, .. };
    converge(members).await?;
    let (snapshot, token) = (members.take_snapshot("trial").await?, "first".parse::<Token>()?);
    let running = hosts.sh("a", INVOCATION)?;

    let (members, stopped) = (Members { topology: &both, ..members }, BTreeSet::from(["b".into()]));
    hosts.sh("a", &format!("cd /var/lib/rancher/k3s/server/db/snapshots; cp '{0}' /srv/whole; truncate --size=$(($(stat -c %s '{0}') / 2)) '{0}'", snapshot.name))?;
    let refused = Members { fenced: &stopped, ..members }.recover(snapshot.clone().into(), &token, WITHIN, async |_| Ok::<_, K3sError>(()), async |_| ()).await;
    assert_matches!(refused, Err(K3sError::Damaged { .. }), "half a snapshot");

    hosts.sh("a", &format!("cp /srv/whole '/var/lib/rancher/k3s/server/db/snapshots/{}'", snapshot.name))?;
    let asked = members.recover(snapshot.into(), &token, WITHIN, async |_| Ok::<_, K3sError>(()), async |_| ()).await?;
    assert_eq!(asked, Outcome::Waiting(Reason::Unfenced("b".into())), "a host that never ran K3s may stand in for one that still does");
    assert_eq!(hosts.sh("a", INVOCATION)?, running, "nothing was stopped");
    Ok(())
}

#[tokio::test]
async fn a_recovery_that_a_silent_host_prevents_gives_the_cluster_back() -> Result<(), Box<dyn Error + Send + Sync>> {
    const STEADY: Duration = Duration::from_secs(20);
    let (hosts, policy) = (Hosts::launch(["a", "b"], &[NEWER]).await?, policy());
    let (topology, both) = (hosts.topology(&["a"], NEWER, "first", None)?, hosts.topology(&["a", "b"], NEWER, "first", None)?);
    let members = Members { topology: &topology, machines: &hosts.machines, policy: &policy, .. };
    converge(members).await?;
    let (snapshot, token) = (members.take_snapshot("trial").await?, "first".parse::<Token>()?);

    let (fenced, resuming, server) = (BTreeSet::from(["b".into()]), Notify::new(), hosts.machine("a")?);
    let save = async |stage: Stage| match stage {
        Stage::Stopping { .. } => hosts.system("b")?.interrupt(Outage::PowerLoss).map(drop).map_err(Into::into),
        Stage::Resuming => {
            resuming.notify_one();
            Ok(())
        }
        _ => Ok::<_, Box<dyn Error + Send + Sync>>(()),
    };
    let members = Members { topology: &both, fenced: &fenced, ..members };
    let mut recovering = pin!(members.recover(snapshot.into(), &token, WITHIN, save, async |_| Ok::<Option<String>, Box<dyn Error + Send + Sync>>(None)));
    let mut returning = pin!(async {
        let answering = async {
            resuming.notified().await;
            while !matches!(connect(nev![server.clone()]).await, Ok(cluster) if cluster.version().await.is_ok()) {
                sleep(Duration::from_secs(1)).await;
            }
        };
        timeout(Duration::from_mins(2), answering).await.map_err(|_| "the cluster never answered again")?;
        let running = hosts.sh("a", INVOCATION)?;
        sleep(STEADY).await;
        assert_eq!(hosts.sh("a", INVOCATION)?, running, "K3s runs on while the other host stays silent");
        Ok::<_, Box<dyn Error + Send + Sync>>(())
    });
    tokio::select! {
        returned = &mut returning => returned,
        outcome = &mut recovering => {
            outcome.map_or(Ok(()), |outcome| Err(format!("nothing could be restored, yet {outcome}")))?;
            returning.await
        }
    }
}
