select jsonb_build_object(
    'origin', (select origin from jobs.installation),
    'incoming', coalesce((select jsonb_object_agg(origin, position) from jobs.inbox_position), '{}'),
    'pruned', coalesce((select jsonb_object_agg(h.origin, to_jsonb(h)->'pruned') from jobs.inbox_position h where to_jsonb(h)->'pruned' is not null), '{}'),
    'receipts', coalesce((
        select jsonb_object_agg(origin, queues) from (
            select origin, jsonb_object_agg(queue, position) as queues from (
                select origin, queue, max(position) as position from (
                    select origin, queue, outbox_position as position from jobs.inbox
                    union all select h.origin, p.queue, p.position::bigint from jobs.inbox_position h
                        cross join lateral jsonb_each_text(to_jsonb(h)->'pruned') p(queue, position)
                ) receipts group by origin, queue
            ) latest group by origin
        ) incoming
    ), '{}'),
    'outgoing', coalesce((
        select jsonb_object_agg(q.name, jsonb_build_object(
            'destination', coalesce(q.remote_database, q.remote_app),
            'sent', greatest(q.pruned_through, (select max(o.position) from jobs.outbox o where o.queue = q.name)),
            'pending', (select min(o.position) from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null),
            'accepted', greatest((select max(o.accepted_position) from jobs.outbox o where o.queue = q.name), (to_jsonb(q)->>'pruned_accepted_position')::bigint, 0),
            'pruned', greatest(q.pruned_through, q.receipts_pruned_through),
            'pruned_accepted', (to_jsonb(q)->>'pruned_accepted_position')::bigint
        )) from jobs.queue q where q.remote_app <> ''
    ), '{}')
)
