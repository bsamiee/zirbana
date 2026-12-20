create or replace function zirbana.homed() returns json language sql stable as $$
    select json_build_object('queues', coalesce((select json_agg(q.name) from zirbana.queue q where q.receiver is null), '[]'), 'accepted', (select h.accepted from zirbana.high h))
$$;

create or replace function zirbana.take(homed json) returns json language plpgsql as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    taken json[] := '{}';
    until timestamptz := clock_timestamp() + zirbana.horizon((select min(q.home_window) from zirbana.queue q
                                                              where q.name in (select json_array_elements_text(take.homed->'queues'))));
    envelope json := json_build_object('origin', (select s.origin from zirbana.self s), 'until', until, 'rows', '[]'::json);
    spent bigint := octet_length(envelope::text);
    sent record;
    built json;
    bytes bigint;
begin
    if exists (select from zirbana.outbox o where o.queue in (select json_array_elements_text(take.homed->'queues')) and o.accepted > (take.homed->>'accepted')::bigint
               and o.parked_at is null) then
        return json_build_object('origin', envelope->'origin', 'until', until, 'regressed', true, 'rows', '[]'::json);
    end if;
    for sent in with routes as (
                    select q.name, q.stream, row_number() over (order by q.name) - 1 as route, count(*) over () as routes
                    from zirbana.queue q
                    where q.name in (select json_array_elements_text(take.homed->'queues'))
                      and exists (select from zirbana.outbox o where o.queue = q.name and o.acked_at is null and o.parked_at is null)
                ), ready as (
                    select o.*, q.stream, q.route, q.routes, row_number() over (partition by q.name order by o.position) as turn
                    from routes q
                    cross join lateral (
                        select o.position, o.id, o.queue, o.message, o.headers, o.key, o.event, o.delay, o.sent_at, o.digest
                        from zirbana.outbox o where o.queue = q.name and o.acked_at is null and o.parked_at is null
                        order by o.position limit greatest(1, budget / q.routes / pg_column_size('00000000-0000-0000-0000-000000000000'::uuid))
                    ) o
                )
                select r.* from ready r
                order by r.turn, (r.route + r.routes - (take.homed->>'accepted')::bigint % r.routes) % r.routes loop
        built := json_build_object('id', sent.id, 'queue', sent.queue, 'stream', sent.stream, 'message', sent.message, 'headers', sent.headers::jsonb, 'key', sent.key,
                                   'event', sent.event, 'delay', sent.delay, 'sent_at', sent.sent_at, 'digest', encode(sent.digest, 'hex'), 'sequence', sent.position);
        bytes := octet_length(built::text) + case when cardinality(taken) > 0 then 1 else 0 end;
        exit when cardinality(taken) > 0 and spent + bytes > budget;
        taken := taken || built;
        spent := spent + bytes;
    end loop;
    return json_build_object('origin', envelope->'origin', 'until', until, 'rows', array_to_json(taken));
end $$;

create or replace function zirbana.admit(taken json) returns json language plpgsql as $$
declare
    source uuid := (admit.taken->>'origin')::uuid;
    reached bigint;
    entry json;
    homed zirbana.queue;
    met zirbana.received;
    holder uuid;
    said text;
    answered json[] := '{}';
begin
    if (admit.taken->>'until')::timestamptz <= clock_timestamp() then
        return '[]';
    end if;
    select h.accepted into reached from zirbana.high h for update;
    for entry in select * from json_array_elements(admit.taken->'rows') loop
        select * into met from zirbana.received r where r.id = (entry->>'id')::uuid;
        if found then
            answered := answered || json_build_object('id', entry->>'id', 'accepted', met.accepted,
                                                      'disposition', case when met.digest = decode(entry->>'digest', 'hex') then 'duplicate' else 'conflict' end);
            continue;
        end if;
        homed := zirbana.here(entry->>'queue', (entry->>'stream')::boolean);
        holder := null;
        reached := reached + 1;
        if entry->>'event' is not null then
            perform zirbana.emitted(homed.name, entry->>'event', (entry->'message')::jsonb);
            said := 'event';
        elsif homed.stream then
            insert into zirbana.intake (id, stream, payload, headers, at)
                values ((entry->>'id')::uuid, homed.name, entry->'message', (entry->'headers')::jsonb, (entry->>'sent_at')::timestamptz);
            said := 'job';
        else
            holder := zirbana.enqueue((entry->>'id')::uuid, homed.name, entry->'message', (entry->'headers')::jsonb, entry->>'key',
                                      (entry->>'delay')::interval, (entry->>'sent_at')::timestamptz);
            said := case when holder = (entry->>'id')::uuid then 'job' else 'merged' end;
        end if;
        insert into zirbana.received (id, origin, queue, sequence, digest, job, disposition, accepted)
            values ((entry->>'id')::uuid, source, homed.name, (entry->>'sequence')::bigint, decode(entry->>'digest', 'hex'), holder, said::zirbana.disposition, reached);
        answered := answered || json_build_object('id', entry->>'id', 'accepted', reached, 'disposition', said);
    end loop;
    update zirbana.high h set accepted = reached where h.accepted < reached;
    return array_to_json(answered);
end $$;

create or replace function zirbana.ack(answers json) returns int language sql as $$
    with acked as (update zirbana.outbox o
                   set acked_at = case when a->>'disposition' = 'conflict' then null else clock_timestamp() end,
                       parked_at = case when a->>'disposition' = 'conflict' then clock_timestamp() end,
                       accepted = (a->>'accepted')::bigint
                   from json_array_elements(ack.answers) a
                   where o.id = (a->>'id')::uuid and o.acked_at is null and o.parked_at is null returning 1)
    select count(*)::int from acked
$$;

create or replace function zirbana.marks() returns json language sql stable as $$
    select coalesce(json_object_agg(q.name, q.mark), '{}') from zirbana.queue q where q.receiver is not null
$$;

create or replace function zirbana.retire(origin uuid, marks json) returns int language plpgsql as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    spent bigint := 0;
    held uuid[] := '{}';
    receipt record;
    gone int;
begin
    for receipt in select r.id, pg_column_size(r.*) as size from zirbana.received r
                   where r.origin = retire.origin and r.sequence <= (retire.marks->>r.queue)::bigint order by r.sequence loop
        exit when spent > 0 and spent + receipt.size > budget;
        held := held || receipt.id;
        spent := spent + receipt.size;
    end loop;
    delete from zirbana.received r where r.id = any(held);
    get diagnostics gone = row_count;
    return gone;
end $$;

create or replace function zirbana.reopen(homed json) returns int language sql as $$
    with reopened as (update zirbana.outbox o set acked_at = null, accepted = null
                      where o.queue in (select json_array_elements_text(reopen.homed->'queues')) and o.accepted > (reopen.homed->>'accepted')::bigint
                        and o.parked_at is null returning 1)
    select count(*)::int from reopened
$$;
