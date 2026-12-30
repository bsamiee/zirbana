use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{self, AvailabilityZone, DomainType, ResourceType};
use futures::future::OptionFuture;
use uuid::Uuid;
use zirbana_accounts::aws::ec2::{Regional, made, owner_tags};
use zirbana_accounts::aws::{Account, read_error, write_error};
use zirbana_accounts::{Guarantees, Idempotency, Kind, Observation, Operation, Ownership, ProviderError, Refusal, Scope, Submission};

use super::{Address, AddressFamily, Capabilities, Change, Request, require_interface};
use crate::attachments::Attachment;
use crate::machines::aws::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Account> for Address {
    type Native = Regional<types::Address>;

    const ENDPOINT: &'static str = "allocation-id";
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::None };

    fn capabilities() -> Capabilities { Capabilities { moves_directly: true } }

    async fn observe(_: &Account, native: Regional<types::Address>) -> Result<Observation<Self>, ProviderError> {
        let ip = native.public_ip().or_else(|| native.carrier_ip()).map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the Elastic IP"))?;
        let interface = native.network_interface_id().filter(|interface| !interface.is_empty());
        let assigned =
            interface.map(|interface| Attachment { machine: native.instance_id().filter(|machine| !machine.is_empty()).unwrap_or(interface).to_owned(), interface: Some(interface.to_owned()), .. });
        Ok(Observation { revision: native.association_id.clone(), ..native.observation(ip.is_some(), Self { ip, assigned: assigned.into_iter().collect(), .. })? })
    }

    async fn create(account: &Account, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (request.family == AddressFamily::Ipv4).ok_or_else(|| PROVIDER.refuse("an Elastic IP", Refusal::Unsupported("it is an IPv4 address")))?;
        let zone = account.zone_reference(account.location().zone.as_deref());
        let placed = account.location().zone.is_some().then(|| {
            let zones = Client::new(account.config()).describe_availability_zones();
            zones.set_zone_names(zone.name.map(|name| vec![name])).set_zone_ids(zone.id.map(|id| vec![id])).send()
        });
        let zones = OptionFuture::from(placed).await.transpose().map_err(read_error("read the zone of the Elastic IP"))?;
        let border = zones.as_ref().and_then(|zones| zones.availability_zones().first()).and_then(AvailabilityZone::network_border_group);
        let call = account.writer(account.location()).allocate_address().domain(DomainType::Vpc).set_network_border_group(border.map(str::to_owned));
        let call = call.tag_specifications(owner_tags(ResourceType::ElasticIp, owner));
        made(call.send().await.map_err(write_error("reserve the Elastic IP"))?.allocation_id, owner)
    }

    async fn apply(account: &Account, address: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let client = account.writer(&address.location);
        match change {
            Change::Assign(place) | Change::Move { to: place, .. } => {
                let call = client.associate_address().allocation_id(&address.identity.id).network_interface_id(require_interface(place, PROVIDER)?);
                call.allow_reassociation(matches!(change, Change::Move { .. })).send().await.map(|_| None).map_err(write_error("associate the Elastic IP"))
            }
            Change::Unassign(_) => client.disassociate_address().set_association_id(address.revision.clone()).send().await.map(|_| None).map_err(write_error("disassociate the Elastic IP")),
        }
    }
}
