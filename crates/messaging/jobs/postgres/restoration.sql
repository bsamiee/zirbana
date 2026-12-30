with received as (
    select r.origin, r.queue, range_agg(int8range(r.outbox_position, r.outbox_position, '[]')) as positions from jobs.inbox r group by r.origin, r.queue
), sent as (
    select o.queue, range_agg(int8range(o.position, o.position, '[]')) as positions, min(o.position) filter (where o.acknowledged_at is null and o.conflicted_at is null) as pending
    from jobs.outbox o group by o.queue
)
select json_build_object(
    'origin', i.origin,
    'stored', coalesce((select json_object_agg(q.name, array(select jsonb_object_keys(q.former))) from jobs.queue q where q.stored), '{}'),
    'frozen', array(select q.name from jobs.queue q where not q.stored and q.receiver = q.moving order by q.name),
    'incoming', coalesce((select json_object_agg(h.origin, coalesce((
            select json_object_agg(k.queue, json_build_object('accepted', coalesce((h.accepted->>k.queue)::bigint, 0), 'pruned', coalesce((h.pruned->>k.queue)::bigint, 0),
                                                              'positions', array(select array[lower(s), upper(s) - 1] from received r cross join lateral unnest(r.positions) s where (r.origin, r.queue) = (h.origin, k.queue) order by lower(s))))
            from (select jsonb_object_keys(h.accepted || h.pruned) as queue union select r.queue from received r where r.origin = h.origin) k), '{}')) from jobs.inbox_position h), '{}'),
    'outgoing', coalesce((select json_object_agg(q.name, json_build_object(
            'receiver', case when q.receiver = i.origin then q.moving else q.receiver end, 'pruned', greatest(q.pruned_through, q.receipts_pruned_through), 'pruned_accepted', q.pruned_accepted_position, 'pending', s.pending,
            'positions', array(select array[lower(p), upper(p) - 1] from unnest(s.positions) p order by lower(p))))
        from jobs.queue q left join sent s on s.queue = q.name where not q.stored), '{}'))
from jobs.installation i
