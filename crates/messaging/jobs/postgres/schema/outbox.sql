create or replace function jobs.local_queues() returns json language sql stable as $$
    select json_build_object('queues', coalesce((select json_agg(q.name) from jobs.queue q where q.remote_app is null), '[]'),
                             'positions', coalesce((select json_object_agg(h.origin, h.position) from jobs.inbox_position h), '{}'))
$$;

create or replace function jobs.read_outbox(target json) returns json language plpgsql as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    taken json[] := '{}';
    source uuid := (select s.origin from jobs.installation s);
    reached bigint := coalesce((read_outbox.target->'positions'->>source::text)::bigint, 0);
    until timestamptz := clock_timestamp() + jobs.retention_horizon((select min(q.remote_restore_window) from jobs.queue q
                                                              where q.name in (select json_array_elements_text(read_outbox.target->'queues'))));
    envelope json := json_build_object('origin', source, 'until', until, 'rows', '[]'::json);
    spent bigint := octet_length(envelope::text);
    sent record;
    built json;
    bytes bigint;
begin
    if exists (select from jobs.outbox o where o.queue in (select json_array_elements_text(read_outbox.target->'queues')) and o.accepted_position > reached
               and o.conflicted_at is null) then
        return json_build_object('origin', envelope->'origin', 'until', until, 'regressed', true, 'rows', '[]'::json);
    end if;
    for sent in with routes as (
                    select q.name, q.stream, row_number() over (order by q.name) - 1 as route, count(*) over () as routes
                    from jobs.queue q
                    where q.name in (select json_array_elements_text(read_outbox.target->'queues'))
                      and exists (select from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null)
                ), ready as (
                    select o.*, q.stream, q.route, q.routes, row_number() over (partition by q.name order by o.position) as turn
                    from routes q
                    cross join lateral (
                        select o.position, o.id, o.queue, o.message, o.headers, o.key, o.signal, o.delay, o.sent_at, o.digest
                        from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null
                        order by o.position limit greatest(1, budget / q.routes / pg_column_size('00000000-0000-0000-0000-000000000000'::uuid))
                    ) o
                )
                select r.* from ready r
                order by r.turn, (r.route + r.routes - reached % r.routes) % r.routes loop
        built := json_build_object('id', sent.id, 'queue', sent.queue, 'stream', sent.stream, 'message', sent.message, 'headers', sent.headers::jsonb, 'key', sent.key,
                                   'signal', sent.signal, 'delay', sent.delay, 'sent_at', sent.sent_at, 'digest', encode(sent.digest, 'hex'), 'position', sent.position);
        bytes := octet_length(built::text) + case when cardinality(taken) > 0 then 1 else 0 end;
        exit when cardinality(taken) > 0 and spent + bytes > budget;
        taken := taken || built;
        spent := spent + bytes;
    end loop;
    return json_build_object('origin', envelope->'origin', 'until', until, 'rows', array_to_json(taken));
end $$;

create or replace function jobs.accept_messages(taken json) returns json language plpgsql as $$
declare
    source uuid := (accept_messages.taken->>'origin')::uuid;
    reached bigint;
    entry json;
    sent_id uuid;
    sent_position bigint;
    sent_digest bytea;
    destination jobs.queue;
    met jobs.inbox;
    holder uuid;
    outcome text;
    answered json[] := '{}';
begin
    if (accept_messages.taken->>'until')::timestamptz <= clock_timestamp() then
        return '[]';
    end if;
    lock table jobs.inbox_position in share row exclusive mode;
    insert into jobs.inbox_position (origin) values (source) on conflict do nothing;
    select h.position into reached from jobs.inbox_position h where h.origin = source for update;
    for entry in select * from json_array_elements(accept_messages.taken->'rows') loop
        sent_id := (entry->>'id')::uuid;
        sent_position := (entry->>'position')::bigint;
        sent_digest := decode(entry->>'digest', 'hex');
        select * into met from jobs.inbox r where r.id = sent_id order by (r.origin = source) desc limit 1;
        if met.id is not null and met.digest <> sent_digest then
            answered := answered || json_build_object('id', sent_id, 'position', reached, 'outcome', 'conflict');
            continue;
        elsif met.origin = source then
            update jobs.inbox r set outbox_position = sent_position where r.id = sent_id and r.origin = source and r.outbox_position < sent_position;
            answered := answered || json_build_object('id', sent_id, 'position', met.position, 'outcome', 'duplicate');
            continue;
        end if;
        holder := null;
        reached := reached + 1;
        perform from jobs.queue q where q.name = entry->>'queue' for key share;
        destination := jobs.require_local_queue(entry->>'queue', (entry->>'stream')::boolean);
        if met.id is not null then
            holder := met.job;
            outcome := met.outcome::text;
        elsif entry->>'signal' is not null then
            perform jobs.deliver_signal(destination.name, entry->>'signal', (entry->'message')::jsonb);
            outcome := 'signal';
        elsif destination.stream then
            insert into jobs.stream_buffer (id, stream, key, payload, headers, sent_at)
                values (sent_id, destination.name, entry->>'key', entry->'message', (entry->'headers')::jsonb, (entry->>'sent_at')::timestamptz);
            perform jobs.notify_relay(null);
            outcome := 'job';
        else
            holder := jobs.enqueue(sent_id, destination.name, entry->'message', (entry->'headers')::jsonb, entry->>'key',
                                      (entry->>'delay')::interval, (entry->>'sent_at')::timestamptz);
            outcome := case when holder = sent_id then 'job' else 'merged' end;
        end if;
        insert into jobs.inbox (id, origin, queue, outbox_position, digest, job, outcome, position)
            values (sent_id, source, destination.name, sent_position, sent_digest, holder, outcome::jobs.relay_outcome, reached);
        answered := answered || json_build_object('id', sent_id, 'position', reached, 'outcome', case when met.id is null then outcome else 'duplicate' end);
    end loop;
    update jobs.inbox_position h set position = reached where h.origin = source and h.position < reached;
    return array_to_json(answered);
end $$;

create or replace function jobs.acknowledge(answers json) returns table (delivered bigint, conflicts bigint) language sql as $$
    with answered as (update jobs.outbox o
                      set acknowledged_at = case when a->>'outcome' = 'conflict' then null else clock_timestamp() end,
                          conflicted_at = case when a->>'outcome' = 'conflict' then clock_timestamp() end,
                          accepted_position = (a->>'position')::bigint
                      from json_array_elements(acknowledge.answers) a
                      where o.id = (a->>'id')::uuid and o.acknowledged_at is null and o.conflicted_at is null returning o.conflicted_at)
    select count(*) filter (where conflicted_at is null), count(conflicted_at) from answered
$$;

create or replace function jobs.relayed_positions(target json default null) returns json language sql stable as $$
    select coalesce(json_object_agg(q.name, least(q.pruned_through, held.position - 1)), '{}')
    from jobs.queue q left join lateral (select min(o.position) as position from jobs.outbox o where o.queue = q.name) held on true
    where q.remote_app is not null and (relayed_positions.target is null or q.name in (select json_array_elements_text(relayed_positions.target->'queues')))
$$;

create or replace function jobs.receipts_pruned(positions json) returns void language sql as $$
    update jobs.queue q set receipts_pruned_through = p.value::bigint
    from json_each_text(receipts_pruned.positions) p where p.key = q.name and p.value::bigint > q.receipts_pruned_through
$$;

create or replace function jobs.delete_receipts(origin uuid, relayed json) returns int language plpgsql as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    spent bigint := 0;
    held uuid[] := '{}';
    receipt record;
    gone int;
begin
    perform from jobs.inbox_position h where h.origin = delete_receipts.origin for update;
    for receipt in select r.id, pg_column_size(r.*) as size from jobs.inbox r
                   where r.origin = delete_receipts.origin and r.outbox_position <= (delete_receipts.relayed->>r.queue)::bigint order by r.outbox_position loop
        exit when spent > 0 and spent + receipt.size > budget;
        held := held || receipt.id;
        spent := spent + receipt.size;
    end loop;
    delete from jobs.inbox r where r.origin = delete_receipts.origin and r.id = any(held);
    get diagnostics gone = row_count;
    return gone;
end $$;

create or replace function jobs.requeue_after_restore(target json) returns int language sql as $$
    with reopened as (update jobs.outbox o set acknowledged_at = null, accepted_position = null
                      from jobs.installation s
                      where o.queue in (select json_array_elements_text(requeue_after_restore.target->'queues'))
                        and o.accepted_position > coalesce((requeue_after_restore.target->'positions'->>s.origin::text)::bigint, 0)
                        and o.conflicted_at is null returning 1)
    select count(*)::int from reopened
$$;
