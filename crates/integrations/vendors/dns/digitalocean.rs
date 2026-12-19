use rsdo::types::DomainsListRecordsType;
use zirbana_document::ZoneId;

use crate::digitalocean::{account, catalog};
use crate::dns::{Authority, LookupError, Observation, Visibility, observed};
use crate::{Provider, sdk};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(zone: &ZoneId, token: &str) -> Result<Observation, LookupError> {
    let client = account(token)?;
    let domain = zone.domain.as_ref();
    let rows = catalog(async |page, limit| {
        let list = client.domains_list_records(domain, Some(domain), Some(page), Some(limit), Some(DomainsListRecordsType::Ns));
        let result = list.await.map_err(sdk(Provider::Digitalocean, "list domain nameservers"))?.into_inner();
        let next = result.links.and_then(|links| links.pages).and_then(|pages| pages.subtype_0).and_then(|pagination| pagination.next);
        Ok((result.domain_records, next))
    })
    .await?;
    let names = rows.into_iter().filter_map(|record| {
        let name = record.name?;
        (name == "@" || name.trim_end_matches('.').eq_ignore_ascii_case(domain)).then_some(record.data?)
    });
    Ok(observed(zone, Authority::Digitalocean, Some(Visibility::Public), names))
}
