create or replace function jobs.record_recoverable_since(since timestamptz) returns void language sql as $$
    with changed as (update jobs.installation i set recoverable_since = record_recoverable_since.since where i.recoverable_since is distinct from record_recoverable_since.since returning i.one)
    select jobs.notify_workers('') from changed
$$;

create or replace function jobs.elect_relay(destination text) returns boolean language sql as $$
    select set_config('tcp_keepalives_idle', '10', false), set_config('tcp_keepalives_interval', '5', false), set_config('tcp_keepalives_count', '4', false);
    select pg_try_advisory_lock(jobs.lock_id('relay', elect_relay.destination))
$$;

create or replace function jobs.destinations() returns table (destination text, sending text[]) language sql stable as $$
    select q.destination, array_agg(q.name order by q.name) filter (where not q.retired or waiting.is_present)
    from jobs.queue q cross join lateral (select exists (select from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null) as is_present) waiting
    where not q.stored and q.moving is null and q.destination is not null
      and (not q.retired or q.pruned_through > q.receipts_pruned_through or exists (select from jobs.outbox o where o.queue = q.name))
    group by q.destination
$$;

create or replace function jobs.answer_route(asked jobs.route, source uuid) returns jobs.route language sql stable as $$
    select asked.queue, asked.route, case a.answer when 'moved' then q.receiver else i.origin end, asked.is_stream, a.answer, case a.answer when 'moved' then q.destination end,
           q.retention, i.recoverable_since, coalesce(h.accepted, 0), coalesce(h.pruned, 0)
    from jobs.installation i left join jobs.queue q on q.name = asked.queue left join jobs.inbox_position h on (h.origin, h.queue) = (answer_route.source, asked.queue) cross join lateral (select case
        when asked.receiver <> i.origin and (q.former ? asked.receiver::text) is not true then 'foreign'
        when q.stream = asked.is_stream and q.stored then 'served'
        when q.stream = asked.is_stream and q.moving is null and q.destination is not null and q.receiver <> answer_route.source then 'moved'
        else 'missing' end::jobs.route_answer as answer) a
$$;

create or replace function jobs.number_beyond(seen bigint) returns void language sql security definer set search_path = pg_catalog, pg_temp as $$
    select setval(s.relation, number_beyond.seen + 1000000) from (select pg_get_serial_sequence('jobs.outbox', 'position')::regclass as relation) s
        where number_beyond.seen > coalesce(pg_sequence_last_value(s.relation), 0)
$$;

create or replace function jobs.settle_messages(routes text[], receipts json) returns text[] language sql as $$
    update jobs.outbox o set position = default from json_to_recordset(settle_messages.receipts) r (id uuid, is_taken boolean)
        where r.is_taken and o.id = r.id and o.queue = any(settle_messages.routes) and o.acknowledged_at is null and o.conflicted_at is null;
    with settled as (
        update jobs.outbox o set accepted_position = r.position, refusal = r.refusal,
                                 acknowledged_at = case when r.refusal is null then clock_timestamp() end, conflicted_at = case when r.refusal is not null then clock_timestamp() end
            from json_to_recordset(settle_messages.receipts) r (id uuid, position bigint, refusal text, is_taken boolean)
            where r.is_taken is not true and o.id = r.id and o.queue = any(settle_messages.routes) and o.acknowledged_at is null and o.conflicted_at is null returning o.queue, o.refusal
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
    for pending in select o.id, o.queue, o.message, o.headers, o.key, o.key_retention, o.signal, o.delay, o.deadline, greatest(clock_timestamp() - o.sent_at, '0') as transit, o.sent_at,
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

create or replace function jobs.next_batch(destination text, reply json, out conflicts text[], out batch json) language plpgsql set plan_cache_mode = force_generic_plan as $$
declare
    most constant int := 10000;
    answered constant jobs.route[] := array(select a from json_populate_recordset(null::jobs.route, next_batch.reply->'routes') a join jobs.queue q on (q.name, q.route) = (a.queue, a.route) order by q.name for no key update of q);
    served constant text[] := array(select a.queue from unnest(answered) a where a.answer = 'served');
    messages json[];
    reopened bigint;
    quiet text[];
begin
    perform jobs.prepare_write(), jobs.number_beyond((next_batch.reply->>'seen')::bigint);
    update jobs.queue q set destination = coalesce(a.destination, q.destination), receiver = a.receiver, retention = a.retention, recoverable_since = a.recoverable_since,
                            receipts_pruned_through = a.pruned, route = case a.answer when 'moved' then uuidv7() else q.route end
        from unnest(answered) a where q.name = a.queue and (a.answer = 'moved' or a.answer = 'served'
            and (q.receiver, q.retention, q.recoverable_since, q.receipts_pruned_through) is distinct from (a.receiver, a.retention, a.recoverable_since, a.pruned));
    perform jobs.notify_workers('') from unnest(answered) a where a.answer = 'moved';
    conflicts := jobs.settle_messages(served, next_batch.reply->'receipts');
    with lost as (select o.id from unnest(answered) a cross join lateral (
                      select o.id from jobs.outbox o where o.queue = a.queue and o.accepted_position > a.accepted and o.conflicted_at is null order by o.accepted_position desc limit most) o where a.answer = 'served' limit most)
    update jobs.outbox o set acknowledged_at = null, accepted_position = null from lost l where o.id = l.id;
    get diagnostics reopened = row_count;
    if reopened = most then
        perform jobs.notify_relay('');
        return;
    end if;
    messages := jobs.pending_messages(served);
    quiet := array(select q.name from jobs.queue q where q.name = any(served) and q.pruned_through > q.receipts_pruned_through and current_setting('transaction_isolation') = 'read committed' for update skip locked);
    select json_build_object('origin', i.origin, 'at', clock_timestamp(), 'messages', array_to_json(messages), 'routes', r.routes) into batch from jobs.installation i cross join (
        select json_agg(json_build_object('queue', q.name, 'route', q.route, 'receiver', q.receiver, 'is_stream', q.stream, 'pruned', p.position)) as routes, bool_or(a.queue is null or p.position is not null) as is_open
        from jobs.queue q left join unnest(answered) a on a.queue = q.name left join lateral (
            select nullif(greatest(least(q.pruned_through, (select min(o.position) - 1 from jobs.outbox o where o.queue = q.name and o.conflicted_at is null)), q.receipts_pruned_through), q.receipts_pruned_through) as position
            where q.name = any(quiet)) p on true where not q.stored and q.moving is null and q.destination = next_batch.destination) r where cardinality(messages) > 0 or r.is_open;
end $$;

create or replace function jobs.accept_queue(named jobs.queue, sender jobs.inbox_position, messages json[]) returns json[] language plpgsql as $$
declare
    half constant int := cardinality(messages) / 2;
    receipts json[];
begin
    with entry as (
        select r.*, coalesce(r.message, 'null') as body, m.turn, receipt.digest is null as is_new,
               exists (select from jobs.inbox t where t.origin = sender.origin and t.queue = named.name and t.outbox_position = r.position and t.id <> r.id)
                   or coalesce(receipt.digest is null and r.position <= sender.pruned and r.sent_at > sender.reported_at, false) as is_taken,
               case when receipt.digest <> decode(r.digest, 'hex') then 'a receipt for this ID holds other content'
                    when receipt.digest is null and r.position <= sender.pruned and (r.sent_at > sender.reported_at) is not true then format('receipt history was pruned through position %s', sender.pruned) end as refusal
        from unnest(messages) with ordinality m (sent, turn)
            cross join lateral json_to_record(m.sent) r (id uuid, message json, headers jsonb, key text, key_retention interval, signal text, delay interval, deadline interval, transit interval, sent_at timestamptz, digest text, position bigint)
            left join lateral (select i.digest from jobs.inbox i where i.id = r.id order by i.origin = sender.origin desc limit 1) receipt on true
    ), delivered as (
        select case when e.signal is null then jobs.enqueue(named, e.id, e.body, e.headers, e.key, e.key_retention, e.delay, e.deadline, e.sent_at, e.transit)::text
                    else jobs.deliver_signal(named.name, e.signal, e.body::jsonb, e.transit)::text end
            from entry e where e.is_new and not e.is_taken and e.refusal is null order by e.signal, e.key, e.turn
    ), received as (
        insert into jobs.inbox as i (id, origin, queue, outbox_position, digest)
            select e.id, sender.origin, named.name, e.position, decode(e.digest, 'hex') from entry e where not e.is_taken and e.refusal is null
            on conflict (id, origin) do update set outbox_position = greatest(i.outbox_position, excluded.outbox_position)
    )
    select array_agg(json_build_object('id', e.id, 'position', sender.accepted, 'refusal', e.refusal, 'is_taken', e.is_taken and e.refusal is null)) into receipts
        from entry e cross join (select count(*) from delivered) d;
    return receipts;
exception when data_exception or check_violation or program_limit_exceeded then
    return case half when 0 then array[json_build_object('id', messages[1]->'id', 'refusal', sqlerrm)]
                     else jobs.accept_queue(named, sender, messages[:half]) || jobs.accept_queue(named, sender, messages[half + 1:]) end;
end $$;

create or replace function jobs.accept_messages(batch json) returns json language plpgsql set lock_timeout = '1s' as $$
declare
    source constant uuid := batch->>'origin';
    clock constant bigint := jobs.microseconds(clock_timestamp() - timestamptz 'epoch');
    routes constant jobs.route[] := array(select r from json_populate_recordset(null::jobs.route, batch->'routes') r order by r.queue);
    receipts json[] := '{}';
    is_busy boolean := false;
    named jobs.queue;
    sender jobs.inbox_position;
    part record;
begin
    perform jobs.prepare_write();
    insert into jobs.inbox_position (origin, queue) select source, r.queue from unnest(routes) r where (jobs.answer_route(r, source)).answer = 'served' on conflict do nothing;
    for part in select r as route, r.pruned, m.messages from unnest(routes) r left join (
            select m.sent->>'queue' as queue, array_agg(m.sent order by m.turn) as messages from json_array_elements(batch->'messages') with ordinality m (sent, turn) group by 1) m on m.queue = r.queue
        where r.pruned is not null or m.messages is not null order by r.queue loop
        begin
            select q.* into named from jobs.queue q where q.name = (part.route).queue and (jobs.answer_route(part.route, source)).answer = 'served' for key share nowait;
            continue when not found;
            with gone as (delete from jobs.inbox r where r.origin = source and r.id = any(array(
                              select i.id from jobs.inbox i where i.origin = source and i.queue = named.name and i.outbox_position <= part.pruned order by i.outbox_position limit 1000)) returning r.outbox_position),
                 reached as (select case when count(*) < 1000 then part.pruned else max(g.outbox_position) end as position from gone g)
            update jobs.inbox_position h set accepted = greatest(h.accepted + 1, clock), seen = greatest(h.seen, part.pruned, (select max((m->>'position')::bigint) from unnest(part.messages) m)),
                                             pruned = greatest(h.pruned, r.position), reported_at = case when r.position > h.pruned then (batch->>'at')::timestamptz else h.reported_at end
                from reached r where (h.origin, h.queue) = (source, named.name) returning h.* into sender;
            continue when not found;
            receipts := receipts || jobs.accept_queue(named, sender, part.messages);
            perform jobs.notify_workers(named.name);
        exception when lock_not_available then
            is_busy := true;
        end;
    end loop;
    return json_build_object('receipts', array_to_json(receipts), 'is_busy', is_busy, 'seen', (select max(h.seen) from jobs.inbox_position h where h.origin = source),
                             'routes', (select json_agg(jobs.answer_route(r, source)) from unnest(routes) r));
end $$;

create or replace function jobs.deliver_waiting(named jobs.queue) returns void language plpgsql as $$
declare
    own jobs.inbox_position;
    messages json[];
begin
    insert into jobs.inbox_position as h (origin, queue) select i.origin, named.name from jobs.installation i on conflict (origin, queue) do select returning h.* into own;
    perform jobs.number_beyond(own.seen);
    messages := jobs.pending_messages(array[named.name]);
    while cardinality(messages) > 0 loop
        perform jobs.settle_messages(array[named.name], array_to_json(jobs.accept_queue(named, own, messages)));
        messages := jobs.pending_messages(array[named.name]);
    end loop;
    delete from jobs.outbox o where o.queue = named.name and o.conflicted_at is null;
    delete from jobs.inbox r where r.queue = named.name and r.origin = own.origin;
    delete from jobs.inbox_position h where (h.origin, h.queue) = (own.origin, named.name);
    update jobs.queue q set pruned_through = default, receipts_pruned_through = default, pruned_accepted_position = default where q.name = named.name;
    perform jobs.notify_workers(named.name);
end $$;

create or replace function jobs.resolve_conflict(queue text, id uuid, resolution jobs.conflict_resolution) returns boolean language plpgsql as $$
#variable_conflict use_column
declare
    named constant jobs.queue := jobs.require_queue(resolve_conflict.queue, (select q from jobs.queue q where q.name = resolve_conflict.queue for no key update));
begin
    perform jobs.prepare_write();
    merge into jobs.outbox o using (select uuidv7() as id) n on o.queue = resolve_conflict.queue and o.id = resolve_conflict.id and o.conflicted_at is not null
        when matched and resolve_conflict.resolution = 'discard' then update set acknowledged_at = clock_timestamp(), accepted_position = null, conflicted_at = null, refusal = null
        when matched then update set position = default, id = n.id, accepted_position = null, conflicted_at = null, refusal = null,
                                     digest = jobs.digest(o.queue, n.id, o.signal, o.key, o.delay, o.message, o.headers, o.key_retention, o.deadline);
    if not found then
        return false;
    end if;
    perform jobs.deliver_waiting(named) where named.stored;
    perform jobs.notify_relay(named.name) where not named.stored;
    return true;
end $$;

create or replace function jobs.conflicts(queue text, most int, after_at timestamptz default null, after_id uuid default null) returns setof json language sql stable as $$
    select row_to_json(c) from jobs.find_queue(conflicts.queue) q cross join lateral (
        select o.id, o.queue, o.signal, o.key, o.sent_at, o.conflicted_at, o.refusal, o.message as payload from jobs.outbox o
        where o.queue = q.name and o.conflicted_at is not null
          and (conflicts.after_at is null or (o.conflicted_at, o.id) > (conflicts.after_at, conflicts.after_id))
        order by o.conflicted_at, o.id limit conflicts.most
    ) c order by c.conflicted_at, c.id
$$;

create or replace function jobs.redirect(name text, destination text, receiver uuid, former uuid[]) returns boolean language plpgsql as $$
declare
    named constant jobs.queue := jobs.require_queue(redirect.name, (select q from jobs.queue q where q.name = redirect.name for no key update));
begin
    if named.stored or named.moving is not null or (named.receiver = any(redirect.former || redirect.receiver)) is not true then
        raise exception 'queue or stream % sends to % (%), which did not hand it over to % (%)', named.name, coalesce(named.destination, 'no known database'), named.receiver, redirect.destination, redirect.receiver
            using errcode = 'JB005';
    end if;
    update jobs.queue q set destination = redirect.destination, receiver = redirect.receiver, retention = null, recoverable_since = null, route = default
        where q.name = named.name and (q.destination, q.receiver) is distinct from (redirect.destination, redirect.receiver);
    perform jobs.notify_workers('') where found;
    return found;
end $$;
