with positions as (
    select origin, queue, outbox_position as position, false as acknowledged from jobs.inbox
    union all
    select null, queue, position, false from jobs.outbox
    union all
    select null, queue, position, true from jobs.outbox where acknowledged_at is not null and accepted_position is not null
), numbered as (
    select origin, queue, acknowledged, position, position - dense_rank() over (partition by origin, queue, acknowledged order by position) as run
    from positions
), spans as (
    select origin, queue, acknowledged, min(position) as first, max(position) as last from numbered group by origin, queue, acknowledged, run
), retained as (
    select origin, queue, acknowledged, max(last) as position, jsonb_agg(jsonb_build_array(first, last) order by first) as ranges
    from spans group by origin, queue, acknowledged
)
select jsonb_build_object(
    'origin', (select origin from jobs.installation),
    'incoming', coalesce((select jsonb_object_agg(origin, position) from jobs.inbox_position), '{}'),
    'pruned', coalesce((select jsonb_object_agg(h.origin, to_jsonb(h)->'pruned') from jobs.inbox_position h where to_jsonb(h)->'pruned' is not null), '{}'),
    'retained', coalesce((
        select jsonb_object_agg(origin, queues) from (
            select origin, jsonb_object_agg(queue, ranges) as queues from retained where origin is not null group by origin
        ) incoming
    ), '{}'),
    'receipts', coalesce((
        select jsonb_object_agg(origin, queues) from (
            select origin, jsonb_object_agg(queue, position) as queues from (
                select origin, queue, max(position) as position from (
                    select origin, queue, position from retained where origin is not null
                    union all select h.origin, p.queue, p.position::bigint from jobs.inbox_position h
                        cross join lateral jsonb_each_text(to_jsonb(h)->'pruned') p(queue, position)
                ) receipts group by origin, queue
            ) latest group by origin
        ) incoming
    ), '{}'),
    'outgoing', coalesce((
        select jsonb_object_agg(q.name, jsonb_build_object(
            'destination', coalesce(q.remote_database, q.remote_app),
            'retained', coalesce(sent.ranges, '[]'),
            'acknowledged', coalesce(acknowledged.ranges, '[]'),
            'sent', greatest(q.pruned_through, sent.position),
            'pending', (select min(o.position) from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null),
            'accepted', greatest((select max(o.accepted_position) from jobs.outbox o where o.queue = q.name), (to_jsonb(q)->>'pruned_accepted_position')::bigint, 0),
            'pruned', greatest(q.pruned_through, q.receipts_pruned_through),
            'pruned_accepted', (to_jsonb(q)->>'pruned_accepted_position')::bigint
        )) from jobs.queue q
        left join retained sent on sent.queue = q.name and sent.origin is null and not sent.acknowledged
        left join retained acknowledged on acknowledged.queue = q.name and acknowledged.acknowledged
        where q.remote_app <> ''
    ), '{}')
)
