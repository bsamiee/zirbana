create or replace function jobs.record_recoverable_since(since timestamptz) returns void language sql as $$
    with changed as (update jobs.installation i set recoverable_since = record_recoverable_since.since where i.recoverable_since is distinct from record_recoverable_since.since returning i.one)
    select jobs.notify_workers('') from changed
$$;

create or replace function jobs.relay_lock(destination text) returns bigint language sql immutable as $$
    select hashtextextended(jsonb_build_array('jobs.relay', relay_lock.destination)::text, 0)
$$;

create or replace function jobs.elect_relay(destination text) returns boolean language sql as $$
    select set_config('tcp_keepalives_idle', '10', false), set_config('tcp_keepalives_interval', '5', false), set_config('tcp_keepalives_count', '4', false);
    select pg_try_advisory_lock(jobs.relay_lock(elect_relay.destination))
$$;

create or replace function jobs.resign_relay(destination text) returns boolean language sql as $$
    select pg_advisory_unlock(jobs.relay_lock(resign_relay.destination))
$$;

create or replace function jobs.is_relayed(destination text) returns boolean language sql stable as $$
    select exists (select from pg_catalog.pg_locks l join pg_catalog.pg_database d on d.oid = l.database and d.datname = current_database()
                   where l.locktype = 'advisory' and l.granted and l.objsubid = 1 and (l.classid::bigint << 32) | l.objid::bigint = jobs.relay_lock(is_relayed.destination))
$$;

create or replace function jobs.destinations() returns table (destination text, sending text[]) language sql stable as $$
    select q.destination, array_agg(q.name order by q.name) filter (where not q.retired or waiting.is_present)
    from jobs.queue q cross join lateral (select exists (select from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null) as is_present) waiting
    where not q.stored and q.moving is null and q.destination is not null
      and (not q.retired or q.pruned_through > q.receipts_pruned_through or exists (select from jobs.outbox o where o.queue = q.name))
    group by q.destination
$$;

create or replace function jobs.routes(destination text) returns json language sql stable as $$
    select json_build_object('sender', i.origin, 'opened_at', clock_timestamp(), 'queues', coalesce(
        (select json_object_agg(q.name, json_build_object('route', q.route, 'receiver', q.receiver, 'is_stream', q.stream))
         from jobs.queue q where not q.stored and q.moving is null and q.destination = routes.destination), '{}'))
    from jobs.installation i
$$;

create or replace function jobs.receiver(routes json) returns json language plpgsql stable as $$
begin
    if pg_is_in_recovery() then
        raise exception 'this database is a standby and accepts no messages' using errcode = '25006';
    end if;
    return (
        with asked as (
            select r.key as queue, r.value->>'route' as route, q, q.stream = (r.value->>'is_stream')::boolean as is_same_kind,
                   r.value->>'receiver' <> i.origin::text and (q.former ? (r.value->>'receiver')) is not true as is_foreign
            from jobs.installation i cross join json_each(receiver.routes->'queues') r left join jobs.queue q on q.name = r.key
        ), answered as (
            select a.queue, a.route, a.q, case
                when a.is_foreign then 'foreign'
                when a.is_same_kind and (a.q).stored then 'served'
                when a.is_same_kind and (a.q).moving is null and (a.q).destination is not null and (a.q).receiver <> (receiver.routes->>'sender')::uuid then 'moved'
                else 'missing' end as answer from asked a
        ), numbered as (
            select max(n.position) as position from (
                select (select max(r.outbox_position) from jobs.inbox r where r.origin = (receiver.routes->>'sender')::uuid and r.queue = q.name) as position from jobs.queue q where q.stored
                union all select p.value::bigint from jobs.inbox_position h cross join lateral jsonb_each_text(h.pruned) p where h.origin = (receiver.routes->>'sender')::uuid) n
        )
        select json_build_object(
            'origin', i.origin, 'opened_at', receiver.routes->'opened_at', 'recoverable_for', clock_timestamp() - i.recoverable_since, 'numbered', n.position,
            'routes', coalesce((select json_object_agg(a.queue, json_build_object('route', a.route, 'retention', (a.q).retention, 'accepted', coalesce((h.accepted->>a.queue)::bigint, 0)))
                                from answered a left join jobs.inbox_position h on h.origin = (receiver.routes->>'sender')::uuid where a.answer = 'served'), '{}'),
            'moved', coalesce((select json_object_agg(a.queue, json_build_object('route', a.route, 'destination', (a.q).destination, 'receiver', (a.q).receiver)) from answered a where a.answer = 'moved'), '{}'),
            'missing', array(select a.queue from answered a where a.answer = 'missing' order by a.queue),
            'foreign', array(select a.queue from answered a where a.answer = 'foreign' order by a.queue))
        from jobs.installation i cross join numbered n);
end $$;

create or replace function jobs.number_beyond(seen bigint) returns void language sql security definer set search_path = pg_catalog, pg_temp as $$
    select setval(s.relation, number_beyond.seen + 1000000) from (select pg_get_serial_sequence('jobs.outbox', 'position')::regclass as relation) s
        where number_beyond.seen > coalesce(pg_sequence_last_value(s.relation), 0)
$$;

create or replace function jobs.open_routes(receiver json, most int default 10000) returns boolean language plpgsql as $$
declare
    routes constant text[] := array(
        select q.name from (select * from json_each(open_routes.receiver->'routes') union all select * from json_each(open_routes.receiver->'moved')) r
            join jobs.queue q on q.name = r.key and q.route = (r.value->>'route')::uuid order by q.name for no key update of q);
    reopened bigint;
begin
    perform jobs.prepare_write(), jobs.number_beyond((open_routes.receiver->>'numbered')::bigint);
    update jobs.queue q set destination = m.value->>'destination', receiver = (m.value->>'receiver')::uuid, retention = null, recoverable_since = null, route = default
        from json_each(open_routes.receiver->'moved') m where q.name = m.key and q.name = any(routes);
    perform jobs.notify_workers('') where found;
    update jobs.queue q set receiver = (open_routes.receiver->>'origin')::uuid, retention = (r.value->>'retention')::interval,
                            recoverable_since = (open_routes.receiver->>'opened_at')::timestamptz - (open_routes.receiver->>'recoverable_for')::interval
        from json_each(open_routes.receiver->'routes') r where q.name = r.key and q.name = any(routes);
    with lost as (
        select o.id from json_each(open_routes.receiver->'routes') r cross join lateral (
            select o.id from jobs.outbox o where o.queue = r.key and o.accepted_position > (r.value->>'accepted')::bigint and o.acknowledged_at is not null limit most) o
        where r.key = any(routes) limit most)
    update jobs.outbox o set acknowledged_at = null, accepted_position = null from lost l where o.id = l.id;
    get diagnostics reopened = row_count;
    return reopened < most;
end $$;

create or replace function jobs.settle_messages(routes text[], answers json) returns text[] language sql as $$
    update jobs.queue q set receipts_pruned_through = p.value::bigint from json_each_text(settle_messages.answers->'pruned') p where q.name = p.key and q.name = any(settle_messages.routes);
    update jobs.outbox o set position = default from json_to_recordset(settle_messages.answers->'receipts') r (id uuid, is_taken boolean)
        where r.is_taken and o.id = r.id and o.queue = any(settle_messages.routes) and o.acknowledged_at is null and o.conflicted_at is null;
    with settled as (
        update jobs.outbox o set accepted_position = r.position, refusal = r.refusal,
                                 acknowledged_at = case when r.refusal is null then clock_timestamp() end, conflicted_at = case when r.refusal is not null then clock_timestamp() end
            from json_to_recordset(settle_messages.answers->'receipts') r (id uuid, position bigint, refusal text, is_taken boolean)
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
    for pending in select o.id, o.queue, q.stream, o.message, o.headers, o.key, o.key_retention, o.signal, o.delay, o.deadline, greatest(clock_timestamp() - o.sent_at, '0') as transit, o.sent_at,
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
    routes constant text[] := array(
        select q.name from json_each(next_batch.receiver->'routes') r join jobs.queue q on q.name = r.key and q.route = (r.value->>'route')::uuid and q.receiver = (next_batch.receiver->>'origin')::uuid
        order by q.name for no key update of q);
    messages json[];
    pruned json;
begin
    perform jobs.prepare_write();
    conflicts := jobs.settle_messages(routes, next_batch.answers);
    messages := jobs.pending_messages(routes);
    pruned := jobs.pruned_positions(routes, next_batch.answers is null);
    select json_build_object('origin', i.origin, 'receiver', next_batch.receiver->'origin', 'at', clock_timestamp(), 'messages', array_to_json(messages), 'pruned', coalesce(pruned, '{}')) into batch
        from jobs.installation i where cardinality(messages) > 0 or pruned is not null;
end $$;

create or replace function jobs.prune_receipts(source uuid, queues text[], pruned json, at timestamptz) returns json language sql as $$
    with sender as (select p.key as queue, p.value::bigint as position from json_each_text(prune_receipts.pruned) p where p.key = any(prune_receipts.queues)),
         gone as (delete from jobs.inbox r using sender s cross join lateral (
                      select i.id from jobs.inbox i where i.queue = s.queue and i.origin = prune_receipts.source and i.outbox_position <= s.position order by i.outbox_position limit 1000) d
                  where r.id = d.id and r.origin = prune_receipts.source returning r.queue, r.outbox_position),
         reached as (select s.queue, coalesce((select max(g.outbox_position) from gone g where g.queue = s.queue having count(*) >= 1000), s.position) as position from sender s),
         recorded as (update jobs.inbox_position h
                      set pruned = h.pruned || (select jsonb_object_agg(r.queue, greatest(r.position, (h.pruned->>r.queue)::bigint)) from reached r),
                          reported_at = h.reported_at || (select coalesce(jsonb_object_agg(r.queue, greatest((h.reported_at->>r.queue)::timestamptz, prune_receipts.at)), '{}')
                                                          from reached r where r.position > coalesce((h.pruned->>r.queue)::bigint, 0))
                      where h.origin = prune_receipts.source and exists (select from reached))
    select json_object_agg(r.queue, r.position) from reached r
$$;

create or replace function jobs.accept_queue(named jobs.queue, source uuid, reached bigint, messages json[]) returns json[] language plpgsql as $$
declare
    half constant int := cardinality(messages) / 2;
    sender constant jobs.inbox_position := (select h from jobs.inbox_position h where h.origin = source);
    pruned constant bigint := sender.pruned->>named.name;
    reported constant timestamptz := sender.reported_at->>named.name;
    receipts json[];
begin
    with entry as (
        select r.*, coalesce(r.message, 'null') as body, m.turn, receipt.digest is null as is_new,
               exists (select from jobs.inbox t where t.origin = source and t.queue = named.name and t.outbox_position = r.position and t.id <> r.id)
                   or coalesce(receipt.digest is null and r.position <= pruned and r.sent_at > reported, false) as is_taken,
               case when receipt.digest <> decode(r.digest, 'hex') then 'a receipt for this ID holds other content'
                    when receipt.digest is null and r.position <= pruned and (r.sent_at > reported) is not true then format('receipt history was pruned through position %s', pruned) end as refusal
        from unnest(messages) with ordinality m (sent, turn)
            cross join lateral json_to_record(m.sent) r (id uuid, message json, headers jsonb, key text, key_retention interval, signal text, delay interval, deadline interval, transit interval, sent_at timestamptz, digest text, position bigint)
            left join lateral (select i.digest from jobs.inbox i where i.id = r.id order by i.origin = source desc limit 1) receipt on true
    ), delivered as (
        select case when e.signal is null then jobs.enqueue(named, e.id, e.body, e.headers, e.key, e.key_retention, e.delay, e.deadline, e.sent_at, e.transit)::text
                    else jobs.deliver_signal(named.name, e.signal, e.body::jsonb, e.transit)::text end
            from entry e where e.is_new and not e.is_taken and e.refusal is null order by e.signal, e.key, e.turn
    ), received as (
        insert into jobs.inbox as i (id, origin, queue, outbox_position, digest)
            select e.id, source, named.name, e.position, decode(e.digest, 'hex') from entry e where not e.is_taken and e.refusal is null
            on conflict (id, origin) do update set outbox_position = greatest(i.outbox_position, excluded.outbox_position)
    )
    select array_agg(json_build_object('id', e.id, 'position', reached, 'refusal', e.refusal, 'is_taken', e.is_taken and e.refusal is null)) into receipts
        from entry e cross join (select count(*) from delivered) d;
    return receipts;
exception when data_exception or check_violation or program_limit_exceeded then
    return case half when 0 then array[json_build_object('id', messages[1]->'id', 'refusal', sqlerrm)]
                     else jobs.accept_queue(named, source, reached, messages[:half]) || jobs.accept_queue(named, source, reached, messages[half + 1:]) end;
end $$;

create or replace function jobs.accept_messages(batch json) returns json language plpgsql set lock_timeout = '1s' as $$
declare
    source constant uuid := batch->>'origin';
    clock constant bigint := extract(epoch from clock_timestamp()) * 1000000;
    asked constant text[] := array(select m.sent->>'queue' from json_array_elements(batch->'messages') m (sent) union select p.key from json_each(batch->'pruned') p);
    held text[];
    reached bigint;
    pruned json;
    receipts json[] := '{}';
    is_busy boolean;
    part record;
begin
    perform jobs.prepare_write();
    held := array(select q.name from jobs.queue q where q.name = any(asked) and q.stored order by q.name for key share skip locked);
    is_busy := exists (select from jobs.queue q where q.name = any(asked) and q.stored and q.name <> all(held));
    insert into jobs.inbox_position as h (origin, position) values (source, clock) on conflict (origin) do update set position = greatest(h.position + 1, excluded.position) returning h.position into reached;
    if (select i.origin from jobs.installation i) <> (batch->>'receiver')::uuid then
        raise exception 'these messages are for database %, which is not this one', batch->>'receiver' using errcode = 'JB005';
    end if;
    pruned := jobs.prune_receipts(source, held, batch->'pruned', (batch->>'at')::timestamptz);
    for part in select q as queue, s.messages from jobs.queue q join (
            select m.sent->>'queue' as name, (m.sent->>'stream')::boolean as stream, array_agg(m.sent order by m.turn) as messages
            from json_array_elements(batch->'messages') with ordinality m (sent, turn) group by 1, 2) s on (s.name, s.stream) = (q.name, q.stream)
        where q.name = any(held) order by q.name loop
        begin
            receipts := receipts || jobs.accept_queue(part.queue, source, reached, part.messages);
            update jobs.inbox_position h set accepted = h.accepted || jsonb_build_object((part.queue).name, reached) where h.origin = source;
            perform jobs.notify_workers((part.queue).name);
        exception when lock_not_available then
            is_busy := true;
        end;
    end loop;
    return json_build_object('receipts', array_to_json(receipts), 'pruned', coalesce(pruned, '{}'), 'is_busy', is_busy);
end $$;

create or replace function jobs.deliver_waiting(named jobs.queue) returns void language plpgsql as $$
declare
    own constant uuid := (select i.origin from jobs.installation i);
    messages json[];
begin
    perform jobs.number_beyond(greatest((select max(r.outbox_position) from jobs.inbox r where r.origin = own and r.queue = named.name), (select h.pruned->>named.name from jobs.inbox_position h where h.origin = own)::bigint));
    messages := jobs.pending_messages(array[named.name]);
    while cardinality(messages) > 0 loop
        perform jobs.settle_messages(array[named.name], json_build_object('receipts', array_to_json(jobs.accept_queue(named, own, 0, messages))));
        messages := jobs.pending_messages(array[named.name]);
    end loop;
    delete from jobs.outbox o where o.queue = named.name and o.conflicted_at is null;
    delete from jobs.inbox r where r.queue = named.name and r.origin = own;
    update jobs.inbox_position h set accepted = h.accepted - named.name, pruned = h.pruned - named.name, reported_at = h.reported_at - named.name where h.origin = own;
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

create or replace function jobs.forget_destination(name text) returns void language plpgsql as $$
declare
    named constant jobs.queue := jobs.require_queue(forget_destination.name, (select q from jobs.queue q where q.name = forget_destination.name for update));
begin
    case
        when named.stored then
            raise exception 'queue or stream % is stored in this database', named.name using errcode = 'JB005';
        when named.moving is not null then
            raise exception 'queue or stream % moves to another database', named.name using errcode = '55006';
        else
            delete from jobs.outbox o where o.queue = named.name and o.acknowledged_at is not null;
            update jobs.outbox o set accepted_position = null where o.queue = named.name and o.accepted_position is not null;
            update jobs.queue q set destination = null, receiver = null, recoverable_since = null, route = default,
                                    pruned_through = default, receipts_pruned_through = default, pruned_accepted_position = default where q.name = named.name;
            perform jobs.notify_workers('');
    end case;
end $$;
