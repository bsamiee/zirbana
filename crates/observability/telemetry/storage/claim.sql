update telemetry_destination set attempted = ?3, available = ?4, claimed = null where (name, signal) = (?1, ?2) and ifnull(available <= ?3, true);

with target as (
    select * from telemetry_destination where (name, signal) = (?1, ?2) and changes() = 1
), pending as (
    select own.batch, max(other.outcome is 'relayed' or target.endpoint is not null and (other.outcome is 'accepted' or peer.name is not null and peer.endpoint is null)) as is_copy,
           max(other.outcome is null and peer.endpoint is not null and (peer.claimed is own.batch and peer.available > ?3
               or peer.failure is null and (peer.position < target.position or target.failure is not null))) as is_awaited
    from target cross join telemetry_delivery as own on (own.destination, own.signal) = (?1, ?2) and own.outcome is null cross join telemetry_delivery as other using (batch)
        left join telemetry_destination as peer on (peer.name, peer.signal) = (other.destination, other.signal)
    group by own.batch having is_copy or not is_awaited order by own.batch limit 1
), next as (
    select batch, is_copy, false as is_history from pending
    union all
    select * from (select batch, true, true from telemetry_history where (destination, signal) = (?1, ?2) and exists (select 1 from target) order by batch desc limit 1)
    limit 1
)
select sequence, identity, recorded, iif(is_copy, received), is_history, payload from next cross join telemetry_batch on sequence = batch
