use async_trait::async_trait;
use aws_sdk_ec2::types::{self, DomainType, ResourceType};
use uuid::Uuid;
use zirbana_accounts::aws::ec2::{Regional, made, owner_tags};
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::{Guarantees, Idempotency, Kind, Observation, Operation, Ownership, ProviderError, Refusal, Scope, Submission};

use super::{Address, AddressFamily, Request, require_interface};
use crate::attachments::{Attachment, Change};
use crate::machines::aws::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Account> for Address {
    type Native = Regional<types::Address>;

    const ENDPOINT: &'static str = "allocation-id";
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::None };

    fn observe(_: &Account, native: Regional<types::Address>, (): &()) -> Result<Observation<Self>, ProviderError> {
        let ip = native.public_ip().or_else(|| native.carrier_ip()).map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the Elastic IP"))?;
        let interface = native.network_interface_id().filter(|interface| !interface.is_empty());
        let attached =
            interface.map(|interface| Attachment { machine: native.instance_id().filter(|machine| !machine.is_empty()).unwrap_or(interface).to_owned(), interface: Some(interface.to_owned()), .. });
        Ok(Observation { revision: native.association_id.clone(), ..native.observation(ip.is_some().into(), Self { ip, attached: attached.into_iter().collect(), .. })? })
    }

    fn check(_: &Account, request: &Request<'_>) -> Result<(), ProviderError> {
        (request.family == AddressFamily::Ipv4).ok_or_else(|| PROVIDER.refuse("an Elastic IP", Refusal::Unsupported("it is an IPv4 address")))
    }

    async fn create(account: &Account, _: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let call = account.writer(account.location()).allocate_address().domain(DomainType::Vpc).set_network_border_group(account.border_group().await?);
        made(call.tag_specifications(owner_tags(ResourceType::ElasticIp, owner)).send().await.map_err(write_error)?.allocation_id, owner)
    }

    async fn apply(account: &Account, address: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let client = account.writer(&address.location);
        match change {
            Change::Attach { to, .. } => {
                let call = client.associate_address().allocation_id(&address.identity.id).network_interface_id(require_interface(to, PROVIDER)?);
                call.allow_reassociation(!address.observed.attached.is_empty()).send().await.map(drop).map_err(write_error)
            }
            Change::Detach(_) | Change::Release(_) => client.disassociate_address().set_association_id(address.revision.clone()).send().await.map(drop).map_err(write_error),
        }
        .map(Operation::from)
    }
}
