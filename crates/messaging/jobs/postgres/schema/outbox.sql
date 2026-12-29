create or replace function jobs.receiver(routes json, out missing text[], out receiver json) language sql stable as $$
    with route as (
        select r.key as queue, r.value->>'id' as id, q.name is not null as is_stored
        from json_each(receiver.routes) r left join jobs.queue q on q.name = r.key and q.stream = (r.value->>'is_stream')::boolean and q.remote_app is null
    )
    select (select array_agg(r.queue) from route r where not r.is_stored),
           json_build_object('forked_at', i.forked_at, 'routes', coalesce((select json_object_agg(r.queue, r.id) from route r where r.is_stored), '{}'),
                             'positions', coalesce((select json_object_agg(h.origin, h.position) from jobs.inbox_position h), '{}'))
    from jobs.installation i
$$;

create or replace function jobs.reopen_messages(routes text[], receiver json) returns void language sql as $$
    update jobs.outbox o set acknowledged_at = null, accepted_position = null, retention = null from jobs.installation i
        where o.queue = any(reopen_messages.routes) and o.acknowledged_at > (reopen_messages.receiver->>'forked_at')::timestamptz
          and o.accepted_position > coalesce((reopen_messages.receiver->'positions'->>i.origin::text)::bigint, 0)
$$;

create or replace function jobs.settle_messages(routes text[], answers json) returns text[] language sql as $$
    update jobs.queue q set receipts_pruned_through = p.value::bigint from json_each_text(settle_messages.answers->'pruned') p where q.name = p.key and q.name = any(settle_messages.routes);
    with settled as (
        update jobs.outbox o set accepted_position = r.position, retention = r.retention, refusal = r.refusal,
                                 acknowledged_at = case when r.refusal is null then clock_timestamp() end, conflicted_at = case when r.refusal is not null then clock_timestamp() end
            from json_to_recordset(settle_messages.answers->'receipts') r (id uuid, position bigint, retention interval, refusal text)
            where o.id = r.id and o.queue = any(settle_messages.routes) and o.acknowledged_at is null and o.conflicted_at is null returning o.queue, o.refusal
    )
    select coalesce(array_agg(distinct concat_ws(': ', s.queue, s.refusal)) filter (where s.refusal is not null), '{}') from settled s
$$;

create or replace function jobs.pending_messages(routes text[]) returns json[] language plpgsql as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    taken json[] := '{}';
    pending record;
    message json;
begin
    for pending in select o.id, o.queue, q.stream, o.message, o.headers, o.key, o.key_retention, o.signal, o.delay - least(o.delay, greatest(clock_timestamp() - o.sent_at, '0')) as delay, o.sent_at,
                          encode(o.digest, 'hex') as digest, o.position
                   from jobs.queue q cross join lateral (
                       select m.*, row_number() over (order by m.position) as turn from (
                           select * from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null order by o.position limit 1000) m
                   ) o where q.name = any(pending_messages.routes) order by o.turn, o.position loop
        message := row_to_json(pending);
        budget := budget - octet_length(message::text) - 1;
        exit when budget < 0 and cardinality(taken) > 0;
        taken := taken || message;
    end loop;
    return taken;
end $$;

create or replace function jobs.pruned_positions(routes text[], opens boolean) returns json language plpgsql as $$
declare
    quiet constant text[] := array(select q.name from jobs.queue q where q.name = any(pruned_positions.routes) and q.pruned_through > q.receipts_pruned_through
                                       and current_setting('transaction_isolation') = 'read committed' for update skip locked);
begin
    return (select json_object_agg(q.name, greatest(p.position, q.receipts_pruned_through)) from jobs.queue q left join lateral (
                select least(q.pruned_through, (select min(o.position) - 1 from jobs.outbox o where o.queue = q.name and o.conflicted_at is null)) as position where q.name = any(quiet)) p on true
            where q.name = any(pruned_positions.routes) and (pruned_positions.opens or p.position > q.receipts_pruned_through));
end $$;

create or replace function jobs.next_batch(receiver json, answers json, out conflicts text[], out batch json) language plpgsql as $$
declare
    opens constant boolean := next_batch.answers is null;
    routes text[];
    messages json[];
    pruned json;
begin
    perform jobs.prepare_write();
    routes := array(select q.name from json_each_text(next_batch.receiver->'routes') r join jobs.queue q on q.name = r.key and q.route = r.value::uuid order by q.name for no key update of q);
    perform jobs.reopen_messages(routes, next_batch.receiver) where opens;
    conflicts := jobs.settle_messages(routes, next_batch.answers);
    messages := jobs.pending_messages(routes);
    pruned := jobs.pruned_positions(routes, opens);
    select json_build_object('origin', i.origin, 'messages', array_to_json(messages), 'pruned', coalesce(pruned, '{}')) into batch
        from jobs.installation i where cardinality(messages) > 0 or pruned is not null;
end $$;

create or replace function jobs.prune_receipts(source uuid, pruned json) returns json language sql as $$
    with sender as (select p.key as queue, p.value::bigint as position from json_each_text(prune_receipts.pruned) p),
         gone as (delete from jobs.inbox r using sender s cross join lateral (
                      select i.id from jobs.inbox i where i.queue = s.queue and i.origin = prune_receipts.source and i.outbox_position <= s.position order by i.outbox_position limit 1000) d
                  where r.id = d.id and r.origin = prune_receipts.source returning r.queue, r.outbox_position),
         reached as (select s.queue, coalesce((select max(g.outbox_position) from gone g where g.queue = s.queue having count(*) >= 1000), s.position) as position from sender s),
         recorded as (update jobs.inbox_position h set pruned = h.pruned || (select jsonb_object_agg(r.queue, greatest(r.position, (h.pruned->>r.queue)::bigint)) from reached r)
                      where h.origin = prune_receipts.source and exists (select from reached))
    select json_object_agg(r.queue, r.position) from reached r
$$;

create or replace function jobs.accept_queue(named jobs.queue, source uuid, reached bigint, messages json[]) returns json[] language plpgsql as $$
declare
    half constant int := cardinality(messages) / 2;
    pruned constant bigint := (select (h.pruned->>named.name)::bigint from jobs.inbox_position h where h.origin = source);
    receipts json[];
begin
    with entry as (
        select r.*, coalesce(r.message, 'null') as body, m.turn, receipt.digest is null as is_new,
               case when receipt.digest <> decode(r.digest, 'hex') then 'a receipt for this ID holds other content'
                    when receipt.digest is null and r.position <= pruned then format('receipt history was pruned through position %s', pruned) end as refusal
        from unnest(messages) with ordinality m (sent, turn)
            cross join lateral json_to_record(m.sent) r (id uuid, message json, headers jsonb, key text, key_retention interval, signal text, delay interval, sent_at timestamptz, digest text, position bigint)
            left join lateral (select i.digest from jobs.inbox i where i.id = r.id order by i.origin = source desc limit 1) receipt on true
    ), delivered as (
        select case when e.signal is null then jobs.enqueue(named, e.id, e.body, e.headers, e.key, e.key_retention, e.delay, e.sent_at)::text else jobs.deliver_signal(named.name, e.signal, e.body::jsonb)::text end
            from entry e where e.is_new and e.refusal is null order by e.key, e.turn
    ), received as (
        insert into jobs.inbox as i (id, origin, queue, outbox_position, digest) select e.id, source, named.name, e.position, decode(e.digest, 'hex') from entry e where e.refusal is null
            on conflict (id, origin) do update set outbox_position = greatest(i.outbox_position, excluded.outbox_position)
    )
    select array_agg(json_build_object('id', e.id, 'position', reached, 'retention', named.retention, 'refusal', e.refusal)) into receipts from entry e cross join (select count(*) from delivered) d;
    return receipts;
exception when data_exception or check_violation or program_limit_exceeded then
    return case half when 0 then array[json_build_object('id', messages[1]->'id', 'refusal', sqlerrm)]
                     else jobs.accept_queue(named, source, reached, messages[:half]) || jobs.accept_queue(named, source, reached, messages[half + 1:]) end;
end $$;

create or replace function jobs.accept_messages(batch json) returns json language plpgsql set lock_timeout = '1s' as $$
declare
    source constant uuid := batch->>'origin';
    reached bigint;
    pruned json;
    receipts json[] := '{}';
    part record;
begin
    perform jobs.prepare_write();
    insert into jobs.inbox_position as h (origin, position) values (source, (json_array_length(batch->'messages') > 0)::int)
        on conflict (origin) do update set position = h.position + excluded.position returning h.position into reached;
    pruned := jobs.prune_receipts(source, batch->'pruned');
    for part in select m.sent->>'queue' as queue, (m.sent->>'stream')::boolean as stream, array_agg(m.sent order by m.turn) as messages
        from json_array_elements(batch->'messages') with ordinality m (sent, turn) group by 1, 2 order by 1, 2 loop
        begin
            receipts := receipts || (select jobs.accept_queue(stored.queue, source, reached, part.messages)
                                     from (select q as queue from jobs.queue q where q.name = part.queue and q.stream = part.stream and q.remote_app is null for key share) stored);
            perform jobs.notify_workers(part.queue);
        exception when lock_not_available then
            null;
        end;
    end loop;
    return case when pruned is not null or cardinality(receipts) > 0 then json_build_object('receipts', array_to_json(receipts), 'pruned', coalesce(pruned, '{}')) end;
end $$;

create or replace function jobs.resolve_conflict(queue text, id uuid, resolution jobs.conflict_resolution) returns boolean language sql as $$
    select jobs.sending_queue(resolve_conflict.queue);
    update jobs.outbox o set position = default where resolve_conflict.resolution = 'requeue' and o.queue = resolve_conflict.queue
        and o.id = resolve_conflict.id and o.conflicted_at is not null;
    with resolved as (
        update jobs.outbox o set id = n.id, digest = case resolve_conflict.resolution when 'discard' then o.digest
                                                      else jobs.digest(o.queue, n.id, o.signal, o.key, o.delay, o.message, o.headers, o.key_retention) end,
                                 acknowledged_at = case resolve_conflict.resolution when 'discard' then clock_timestamp() end,
                                 conflicted_at = null, accepted_position = null, retention = null, refusal = null
        from (select case resolve_conflict.resolution when 'discard' then resolve_conflict.id else uuidv7() end as id) n
        where o.queue = resolve_conflict.queue and o.id = resolve_conflict.id and o.conflicted_at is not null returning jobs.notify_relay(o.queue))
    select exists (select from resolved)
$$;

create or replace function jobs.conflicts(queue text, most int, after_at timestamptz default null, after_id uuid default null) returns setof json language sql stable as $$
    select row_to_json(c) from jobs.find_queue(conflicts.queue) q cross join lateral (
        select o.id, o.queue, o.signal, o.key, o.sent_at, o.conflicted_at, o.refusal, o.message as payload from jobs.outbox o
        where o.queue = q.name and o.conflicted_at is not null
          and (conflicts.after_at is null or (o.conflicted_at, o.id) > (conflicts.after_at, conflicts.after_id))
        order by o.conflicted_at, o.id limit conflicts.most
    ) c order by c.conflicted_at, c.id
$$;
