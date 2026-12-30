use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;

use zirbana_docker_tests::Outage;
use zirbana_k3s::Members;
use zirbana_k3s::configuration::NodeName;
use zirbana_k3s::membership::{Reason, Step};
use zirbana_k3s_tests::{Hosts, NEWER, converge, policy};

use crate::host::{read_marks, voters, write_mark};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_cluster_keeps_its_data_through_another_token_and_the_loss_of_a_server() -> Result<(), Box<dyn Error + Send + Sync>> {
    const SERVERS: [&str; 3] = ["a", "b", "c"];
    let (mut hosts, policy) = (Hosts::launch(SERVERS, &[NEWER]).await?, policy());
    let (first, second) = (hosts.topology(&SERVERS, NEWER, "first", None)?, hosts.topology(&SERVERS, NEWER, "second", None)?);
    let members = Members { topology: &first, machines: &hosts.machines, policy: &policy, .. };
    converge(members).await?;
    write_mark(members, "kept").await?;

    let members = Members { topology: &second, ..members };
    converge(members).await?;
    hosts.system("b")?.reboot()?;
    converge(members).await?;

    let lost = BTreeSet::from([NodeName::from("c")]);
    let _outage = hosts.system("c")?.interrupt(Outage::PowerLoss)?;
    assert_eq!(members.converge(Duration::from_secs(30), |_| ()).await?, Step::Wait(Reason::Unanswered(lost.clone())));

    hosts.replace("c").await?;
    let topology = hosts.topology(&SERVERS, NEWER, "second", None)?;
    let members = Members { topology: &topology, machines: &hosts.machines, policy: &policy, .. };
    assert_eq!(members.converge(Duration::from_mins(2), |_| ()).await?, Step::Wait(Reason::Unfenced("c".into())), "the former `c` may still run");
    converge(Members { fenced: &lost, ..members }).await?;
    assert_eq!((voters(members).await?, read_marks(members).await?), (SERVERS.map(NodeName::from).into(), BTreeSet::from(["kept".to_owned()])));
    Ok(())
}
