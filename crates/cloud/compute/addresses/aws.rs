use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{self, DomainType, Filter, ResourceType};
use futures::{TryFutureExt, stream};
use uuid::Uuid;
use zirbana_accounts::aws::{Account, read_error, write_error};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, ProviderError, Refusal, Replay, Submission, Supplier};

use super::{Address, AddressFamily, Change, Request, selected};
use crate::disks::Attachment;
use crate::machines::aws::{PROVIDER, mark, marked, named, once, owner_tags, selection};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Address> for Account {
    fn list(&self) -> Discovery<'_, Address> { addresses(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Address>>, ProviderError> { lookup.select(PROVIDER, addresses(self, Some(selection("allocation-id", lookup)))).await }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        (request.family == AddressFamily::Ipv4).ok_or_else(|| PROVIDER.refuse("an Elastic IP", Refusal::Unsupported("it is an IPv4 address")))?;
        let call = Client::new(self.config()).allocate_address().domain(DomainType::Vpc).tag_specifications(owner_tags(ResourceType::ElasticIp, owner));
        let created = call.customize().config_override(once()).send().await.map_err(write_error("reserve the Elastic IP"))?;
        created.allocation_id().map(|id| Submission::new(id, None)).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the reserved Elastic IP").unconfirmed())
    }

    async fn mark(&self, found: &Observation<Address>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { mark(self, found, owner).await }

    async fn apply(&self, found: &Observation<Address>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let client = Client::new(&self.at(&found.location));
        match change {
            Change::Assign(place) | Change::Move { to: place, .. } => {
                let call = client.associate_address().allocation_id(&found.identity.id).network_interface_id(selected(place, PROVIDER)?);
                call.allow_reassociation(matches!(change, Change::Move { .. })).send().await.map(drop).map_err(write_error("associate the Elastic IP"))
            }
            Change::Unassign(_) => client.disassociate_address().set_association_id(found.revision.clone()).send().await.map(drop).map_err(write_error("disassociate the Elastic IP")),
        }
        .map(|()| None)
    }

    async fn delete(&self, found: &Observation<Address>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let request = Client::new(&self.at(&found.location)).release_address().allocation_id(&found.identity.id);
        request.send().await.map(|_| None).map_err(write_error("release the Elastic IP"))
    }
}

fn addresses(account: &Account, filter: Option<Filter>) -> Discovery<'_, Address> {
    account.discover(move |config| {
        let request = Client::new(&config).describe_addresses().set_filters(filter.clone().map(|filter| vec![filter]));
        let answer = async move { request.send().await }.map_err(read_error("list the Elastic IPs"));
        answer.map_ok(|answer| stream::iter(answer.addresses.into_iter().flatten().map(|address| describe(&address)))).try_flatten_stream()
    })
}

fn describe(native: &types::Address) -> Result<Observation<Address>, ProviderError> {
    let id = native.allocation_id().ok_or_else(|| ProviderError::incomplete(PROVIDER, native.public_ip().unwrap_or("an Elastic IP")))?;
    let ip = native.public_ip().map(str::parse).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the Elastic IP"))?;
    let interface = native.network_interface_id().filter(|interface| !interface.is_empty());
    let assigned = interface.map(|interface| Attachment { machine: native.instance_id().filter(|machine| !machine.is_empty()).unwrap_or(interface).to_owned(), interface: Some(interface.to_owned()) });
    let address = Address { ip, assigned: assigned.into_iter().collect() };
    Ok(Observation { name: named(native.tags()), revision: native.association_id.clone(), ..Observation::new(id, id, marked(native.tags()), ip.is_some(), address) })
}
