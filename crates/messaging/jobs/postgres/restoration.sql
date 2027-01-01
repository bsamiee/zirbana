with received as (
    select r.origin, r.queue, range_agg(int8range(r.outbox_position, r.outbox_position, '[]')) as positions from jobs.inbox r group by r.origin, r.queue
), sent as (
    select o.queue, range_agg(int8range(o.position, o.position, '[]')) as positions from jobs.outbox o group by o.queue
)
select json_object(
    'origin': i.origin,
    'stored': coalesce((select json_objectagg(q.name: json_array(select jsonb_object_keys(q.former))) from jobs.queue q where q.stored), '{}'),
    'frozen': json_array(select q.name from jobs.queue q where q.stage = 'frozen' order by q.name),
    'incoming': coalesce((select json_objectagg(s.origin: s.queues) from (
            select p.origin, json_objectagg(p.queue: json_object('accepted': p.accepted, 'pruned': p.pruned,
                                                               'positions': json_array(select json_array(lower(n), upper(n) - 1) from unnest(r.positions) n))) as queues
            from jobs.inbox_position p left join received r using (origin, queue) group by p.origin) s), '{}'),
    'outgoing': coalesce((select json_objectagg(q.name: json_object(
            'receiver': case when not q.stored then q.peer end, 'pruned': greatest(q.pruned_through, q.receipts_pruned_through), 'pruned_accepted': q.pruned_accepted_position,
            'pending': (select min(o.position) from jobs.outbox o where o.queue = q.name and o.settled_at is null),
            'positions': json_array(select json_array(lower(n), upper(n) - 1) from unnest(s.positions) n)))
        from jobs.queue q left join sent s on s.queue = q.name where not q.stored or s.queue is not null), '{}'))
from jobs.installation i
