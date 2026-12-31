use rstest::rstest;
use zirbana::literal;
use zirbana::reference::{Address, Segment};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Backend, HostIdentity, Machine, MachineConnection};
use zirbana_declarations::{backend, environment, machine, ssh};
use zirbana_deployment::FailureClass;
use zirbana_deployment::rotation::Requested;
use zirbana_deployment::state::Snapshot;
use zirbana_project_tests::document;
use zirbana_state::Scope;

use crate::environments::{Checkout, holder};
use crate::rotation::rotate;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const HOST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEFrGTZGIBXlo14kHzAQ8/8DxTdT92uxYu+4pHZ7LpVu";

// --- [FIXTURES] ------------------------------------------------------------------------

fn beside_production(name: &str, machines: impl IntoIterator<Item = Machine>) -> Backend {
    backend("tools").environments((environment("production").machines(machine("web", ssh("203.0.113.7"))), environment(name).machines(machines)))
}

impl Checkout {
    async fn enroll(&self, machine: &str) -> Outcome {
        self.update(|state| state.hosts.insert(literal!(Id<Machine>, machine), HOST_KEY.to_owned())).await?;
        Ok(())
    }

    async fn is_login_shared(&self, machine: &str) -> Outcome<bool> {
        let machine = machine.parse::<Address>()?;
        match rotate(self, Requested { addresses: [machine.clone()].into(), ..Requested::default() }).await {
            Ok((receipt, _)) => Ok(receipt.unsupported.into_keys().eq([machine])),
            Err(failure) if failure.class() == FailureClass::Refused => Ok(false),
            Err(failure) => Err(failure.into()),
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::at_the_same_address(machine("api", ssh("::ffff:203.0.113.7")), true)]
#[case::with_the_same_host_key(machine("api", ssh("web.example.com")).connection(MachineConnection::new().host(HostIdentity::host_key(HOST_KEY))), true)]
#[case::under_another_user(machine("api", ssh("203.0.113.7").user("deploy")), false)]
#[case::behind_another_port(machine("api", ssh("203.0.113.7").port(2222)), false)]
#[tokio::test]
async fn a_login_that_another_environment_uses_is_never_rotated(#[case] other: Machine, #[case] is_shared: bool) -> Outcome {
    let checkout = Checkout::declaring(&beside_production("staging", [other]))?;
    checkout.enroll("web").await?;
    assert_eq!(checkout.is_login_shared("machine:web").await?, is_shared);
    Ok(())
}

#[rstest]
#[case::by_the_login_of_its_next_apply(Some(machine("api", ssh("web.example.com").user("deploy"))), "root", true)]
#[case::by_no_login_before_its_first_apply(None, "deploy", false)]
#[tokio::test]
async fn a_server_known_by_its_host_key_is_shared_through_every_login_of_its_machine(#[case] applied: Option<Machine>, #[case] next: &str, #[case] is_shared: bool) -> Outcome {
    let checkout = Checkout::declaring(&beside_production("staging", [machine("api", ssh("web.example.com").user(next))]))?;
    checkout.enroll("web").await?;
    let applied = document(&beside_production("staging", applied))?;
    let mut staging = checkout.beside(applied.clone())?;
    staging.environment = literal!(Name, "staging");
    staging.enroll("api").await?;
    staging.update(|state| state.declared = applied.environments.into_iter().next_back().map(Box::new)).await?;
    assert_eq!(checkout.is_login_shared("machine:web").await?, is_shared);
    Ok(())
}

#[rstest]
#[case::by_their_host_key(&["web"], true)]
#[case::and_never_itself(&[], false)]
#[tokio::test]
async fn a_preview_finds_the_servers_that_production_recorded(#[case] recorded: &[&str], #[case] is_shared: bool) -> Outcome {
    let (mut checkout, preview) = (Checkout::declaring(&beside_production("pr-7", [machine("pr-7", ssh("web.example.com"))]))?, literal!(Name, "pr-7"));
    checkout.document.environments.iter_mut().filter(|named| *named.id.name() == preview).for_each(|named| named.preview = true);
    for machine in recorded {
        checkout.enroll(machine).await?;
    }
    let claim = checkout.partition([checkout.document.backend.as_ref(), ".previews", preview.as_ref()]).claim::<Address, Snapshot>(Scope::everything(), &holder()).await?;
    let mut enrolled = Snapshot::default();
    enrolled.hosts.insert(preview.clone().try_into()?, HOST_KEY.to_owned());
    claim.set(Segment::Machine(preview.clone()).into(), Some(enrolled)).await?;
    claim.release().await?;
    checkout.environment = preview;
    assert_eq!(checkout.is_login_shared("machine:pr-7").await?, is_shared);
    Ok(())
}
