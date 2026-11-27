create schema zirbana;

-- --- [TYPES] ---------------------------------------------------------------------------

create type zirbana.state as enum ('waiting', 'done', 'dead');
create type zirbana.kind as enum ('step', 'sleep', 'wait');
create type zirbana.disposition as enum ('job', 'merged', 'event');
create domain zirbana.headers as jsonb check (jsonb_typeof(value) = 'object' and not value @? '$.* ? (@.type() != "string")');

-- --- [MODELS] --------------------------------------------------------------------------

-- --- [DATABASE]

create table zirbana.self (
    one            boolean primary key default true check (one),
    version        int not null,
    origin         uuid not null default uuidv7(),
    restore_window interval not null default '0',
    lifted         timestamptz,
    writing        text[]
);

create table zirbana.queue (
    name        text primary key,
    home        boolean not null,
    stream      boolean not null default false,
    receiver    text,
    retention   interval not null default '7 days',
    home_window interval not null default '0',
    floor       timestamptz not null default '-infinity',
    senders     text[] not null default '{}',
    check (home = (receiver is null)),
    check (home or senders = '{}')
);

-- --- [JOBS]

create table zirbana.job (
    id          uuid primary key,
    queue       text not null references zirbana.queue on update cascade on delete cascade,
    message     json not null,
    headers     zirbana.headers not null default '{}',
    key         text,
    state       zirbana.state not null default 'waiting',
    attempt     int not null default 0,
    delivery    uuid,
    lease_until timestamptz,
    replayed    int not null default 0,
    visible_at  timestamptz not null,
    enqueued_at timestamptz not null,
    finished_at timestamptz
);

create table zirbana.slot (
    queue text not null references zirbana.queue on update cascade on delete cascade,
    at    timestamptz not null,
    primary key (queue, at)
);

-- --- [TRANSFERS]

create table zirbana.outbox (
    position   bigint generated always as identity,
    id         uuid primary key,
    queue      text not null references zirbana.queue on update cascade,
    message    json not null,
    headers    zirbana.headers not null default '{}',
    key        text,
    event      text,
    visible_at timestamptz not null,
    sent_at    timestamptz not null default clock_timestamp(),
    digest     text not null,
    acked_at   timestamptz,
    accepted   bigint
);

create table zirbana.high (
    one      boolean primary key default true check (one),
    accepted bigint not null default 0
);

create table zirbana.received (
    id          uuid primary key,
    origin      uuid not null,
    digest      text not null,
    job         uuid,
    disposition zirbana.disposition not null,
    accepted    bigint not null
);

-- --- [STEPS]

create table zirbana.op (
    job     uuid not null references zirbana.job on delete cascade,
    ordinal int not null,
    kind    zirbana.kind not null,
    name    text not null,
    outcome jsonb,
    primary key (job, ordinal)
);

create table zirbana.wait (
    job      uuid not null references zirbana.job on delete cascade,
    queue    text not null,
    name     text not null,
    deadline timestamptz not null,
    primary key (job, name)
);

create table zirbana.event (
    queue   text not null,
    name    text not null,
    payload jsonb not null,
    at      timestamptz not null default clock_timestamp(),
    primary key (queue, name)
);

-- --- [STREAMS]

create table zirbana.intake (
    id      uuid primary key,
    stream  text not null references zirbana.queue on delete cascade,
    payload json not null,
    headers zirbana.headers not null default '{}',
    at      timestamptz not null
);

create table zirbana.head (
    stream     text primary key references zirbana.queue on delete cascade,
    number     int generated always as identity unique,
    next       bigint not null default 0,
    width      bigint not null default 200000,
    allocation bigint,
    dropped    bigint not null default 0
);

create table zirbana.log (
    stream   text not null,
    position bigint not null,
    id       uuid not null,
    at       timestamptz not null,
    payload  json not null,
    headers  zirbana.headers not null,
    primary key (stream, position)
) partition by range (stream, position);

create table zirbana.reader (
    stream   text not null references zirbana.queue on delete cascade,
    grp      text not null,
    position bigint not null,
    token    uuid,
    until    timestamptz,
    primary key (stream, grp)
);

-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [DATABASE]

create function zirbana.home(name text, stream boolean, retention interval, senders text[]) returns void language sql as $$
    insert into zirbana.queue (name, home, stream, retention, senders) values (home.name, true, home.stream, home.retention, home.senders)
        on conflict (name) do update set home = true, receiver = null, stream = excluded.stream, retention = excluded.retention, senders = excluded.senders;
    insert into zirbana.head (stream) select home.name where home.stream on conflict do nothing;
$$;

create function zirbana.known(name text) returns zirbana.queue language plpgsql stable as $$
declare
    named zirbana.queue;
begin
    select * into named from zirbana.queue q where q.name = known.name;
    if not found then
        raise exception 'queue or stream % is not known in this database', known.name using errcode = 'ZW002';
    end if;
    return named;
end $$;

create function zirbana.admitted(name text) returns zirbana.queue language plpgsql stable as $$
declare
    named zirbana.queue := zirbana.known(admitted.name);
begin
    if not (session_user = any(named.senders) or has_table_privilege(session_user, 'zirbana.job', 'INSERT')) then
        raise exception 'role % sends to no % %', session_user, case when named.stream then 'stream' else 'queue' end, admitted.name using errcode = '42501';
    end if;
    return named;
end $$;

create function zirbana.here(name text, stream boolean) returns zirbana.queue language plpgsql stable as $$
declare
    named zirbana.queue := zirbana.known(here.name);
begin
    if not named.home then
        raise exception '% % is homed in the database of app %', case when named.stream then 'stream' else 'queue' end, here.name, named.receiver
            using errcode = 'ZW005';
    end if;
    if named.stream <> here.stream then
        raise exception '%', case when named.stream then format('%s is a stream, which groups read and no lease takes', here.name)
                                  else format('%s is a queue, which leases take and no group reads', here.name) end
            using errcode = 'ZW005';
    end if;
    return named;
end $$;

create function zirbana.horizon(home_window interval) returns interval language sql stable as $$
    select greatest(s.restore_window, horizon.home_window, interval '1 day') from zirbana.self s
$$;

-- --- [JOBS]

create function zirbana.opid() returns uuid language plpgsql as $$
declare
    job text := nullif(current_setting('zirbana.job', true), '');
    sent int;
begin
    if job is null then
        return uuidv7();
    end if;
    sent := current_setting('zirbana.sent', true)::int + 1;
    perform set_config('zirbana.sent', sent::text, true);
    return md5(concat_ws('/', job, current_setting('zirbana.op', true), sent))::uuid;
end $$;

create function zirbana.mark(job uuid, op int) returns void language sql as $$
    select set_config('zirbana.job', mark.job::text, true), set_config('zirbana.op', mark.op::text, true), set_config('zirbana.sent', '0', true)
$$;

create function zirbana.key(job uuid, name text) returns uuid language sql immutable as $$
    select md5(key.job::text || '/key:' || key.name)::uuid
$$;

create function zirbana.enqueue(made uuid, homed text, body json, carried jsonb, keyed text, visible timestamptz, sent timestamptz) returns uuid language plpgsql as $$
declare
    got uuid;
begin
    lock table zirbana.job in row exclusive mode;
    visible := greatest(visible, clock_timestamp());
    loop
        insert into zirbana.job (id, queue, message, headers, key, visible_at, enqueued_at) values (made, homed, body, carried, keyed, visible, sent)
            on conflict do nothing returning id into got;
        if got is not null then
            return got;
        end if;
        perform from zirbana.job j where j.id = made;
        if found then
            return made;
        end if;
        select j.id into got from zirbana.job j where j.queue = homed and j.key = keyed and j.state = 'waiting';
        if got is not null then
            return got;
        end if;
    end loop;
end $$;

create function zirbana.send(name text, message json, key text default null, delay interval default null, headers jsonb default '{}') returns uuid
    language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named zirbana.queue := zirbana.admitted(send.name);
    made uuid := zirbana.opid();
    visible timestamptz := clock_timestamp() + coalesce(send.delay, '0');
begin
    if named.stream and (send.key is not null or send.delay is not null) then
        raise exception 'stream % takes no key and no delay', send.name using errcode = 'ZW003';
    end if;
    if not named.home then
        insert into zirbana.outbox (id, queue, message, headers, key, visible_at, digest)
            values (made, send.name, send.message, send.headers, send.key, visible, md5(send.message::text))
            on conflict do nothing;
        return made;
    end if;
    if named.stream then
        insert into zirbana.intake (id, stream, payload, headers, at) values (made, send.name, send.message, send.headers, clock_timestamp()) on conflict do nothing;
        return made;
    end if;
    return zirbana.enqueue(made, send.name, send.message, send.headers, send.key, visible, clock_timestamp());
end $$;

create function zirbana.schedule(name text, due timestamptz) returns uuid language sql as $$
    with homed as (select q.name from zirbana.here(schedule.name, false) q),
         taken as (insert into zirbana.slot (queue, at) select h.name, schedule.due from homed h on conflict do nothing returning queue, at),
         gone as (delete from zirbana.slot s where s.queue = schedule.name and s.at < schedule.due - interval '1 day')
    select zirbana.enqueue(uuidv7(), t.queue, to_json(to_char(t.at at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')), '{}', null, clock_timestamp(), clock_timestamp())
    from taken t
$$;

create function zirbana.hold(job uuid, delivery uuid) returns zirbana.job language plpgsql as $$
declare
    got zirbana.job;
begin
    lock table zirbana.job in row exclusive mode;
    select * into got from zirbana.job j where j.id = hold.job for update;
    if not found or got.state <> 'waiting' or got.delivery is distinct from hold.delivery or got.lease_until <= clock_timestamp() then
        raise exception 'delivery % of job % no longer holds its lease', hold.delivery, hold.job using errcode = 'ZW001';
    end if;
    return got;
end $$;

create function zirbana.lease(name text, attempts int, lease interval)
    returns table (id text, delivery text, attempt int, enqueued_at timestamptz, headers jsonb, message text) language plpgsql as $$
#variable_conflict use_column
declare
    named zirbana.queue := zirbana.here(lease.name, false);
    got zirbana.job;
begin
    loop
        update zirbana.job j
            set attempt = j.attempt + 1, delivery = uuidv7(), lease_until = clock_timestamp() + lease.lease, visible_at = clock_timestamp() + lease.lease, replayed = 0
            where j.id = (select w.id from zirbana.job w
                          where w.queue = lease.name and w.state = 'waiting' and w.visible_at >= named.floor and w.visible_at <= clock_timestamp()
                          order by w.visible_at limit 1 for update skip locked)
            returning j.* into got;
        if not found then
            return;
        end if;
        if got.attempt <= lease.attempts then
            return query select got.id::text, got.delivery::text, got.attempt, got.enqueued_at, got.headers::jsonb, got.message::text;
            return;
        end if;
        update zirbana.job j set state = 'dead', finished_at = clock_timestamp(), delivery = null, lease_until = null, headers = j.headers || '{"dead": "attempts"}'
            where j.id = got.id;
    end loop;
end $$;

create function zirbana.complete(id uuid, delivery uuid) returns void language plpgsql as $$
begin
    perform zirbana.hold(complete.id, complete.delivery);
    perform zirbana.mark(complete.id, 0);
    update zirbana.job j set state = 'done', finished_at = clock_timestamp(), delivery = null, lease_until = null where j.id = complete.id;
end $$;

create function zirbana.renew(id uuid, delivery uuid, lease interval) returns void language plpgsql as $$
begin
    perform zirbana.hold(renew.id, renew.delivery);
    update zirbana.job j set lease_until = clock_timestamp() + renew.lease, visible_at = clock_timestamp() + renew.lease where j.id = renew.id;
end $$;

create function zirbana.fail(id uuid, delivery uuid, retry interval, dead text) returns void language plpgsql as $$
begin
    perform zirbana.hold(fail.id, fail.delivery);
    update zirbana.job j
        set state = (case when fail.dead is null then 'waiting' else 'dead' end)::zirbana.state,
            visible_at = clock_timestamp() + coalesce(fail.retry, '0'),
            finished_at = case when fail.dead is null then null else clock_timestamp() end,
            headers = case when fail.dead is null then j.headers else j.headers || jsonb_build_object('dead', fail.dead) end,
            delivery = null, lease_until = null
        where j.id = fail.id;
end $$;

create function zirbana.lift() returns boolean language plpgsql as $$
declare
    taken timestamptz := clock_timestamp();
    writers text[] := array(select l.virtualtransaction from pg_locks l
                            where l.locktype = 'relation' and l.database = (select d.oid from pg_database d where d.datname = current_database())
                              and l.relation = 'zirbana.job'::regclass and l.mode = 'RowExclusiveLock');
    held zirbana.self;
begin
    select * into held from zirbana.self for update;
    if held.lifted is not null and exists (select from pg_locks l where l.virtualtransaction = any(held.writing)) then
        return false;
    end if;
    if held.lifted is not null then
        update zirbana.queue q
            set floor = greatest(q.floor, least(held.lifted, coalesce(
                (select min(j.visible_at) from zirbana.job j where j.queue = q.name and j.state = 'waiting' and j.visible_at >= q.floor), held.lifted)))
            where q.home and not q.stream;
    end if;
    update zirbana.self set lifted = taken, writing = writers;
    return held.lifted is not null;
end $$;

-- --- [STEPS]

create function zirbana.recorded(got zirbana.job, kind zirbana.kind, name text) returns zirbana.op language plpgsql stable as $$
declare
    met zirbana.op;
begin
    select * into met from zirbana.op o where o.job = got.id and o.ordinal = got.replayed + 1;
    if found and (met.kind <> recorded.kind or met.name <> recorded.name) then
        raise exception 'job % meets % %, where its run recorded % %', got.id, recorded.kind, recorded.name, met.kind, met.name using errcode = 'ZW004';
    end if;
    return met;
end $$;

create function zirbana.suspend(job uuid, due timestamptz) returns void language sql as $$
    update zirbana.job j set visible_at = suspend.due, delivery = null, lease_until = null, attempt = j.attempt - 1 where j.id = suspend.job
$$;

create function zirbana.step(id uuid, delivery uuid, name text, result jsonb) returns jsonb language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(step.id, step.delivery);
    met zirbana.op := zirbana.recorded(got, 'step', step.name);
begin
    perform zirbana.mark(step.id, got.replayed + 1);
    if met.job is null and step.result is null then
        return null;
    end if;
    if met.job is null then
        insert into zirbana.op (job, ordinal, kind, name, outcome) values (step.id, got.replayed + 1, 'step', step.name, step.result);
    end if;
    update zirbana.job j set replayed = got.replayed + 1 where j.id = step.id;
    return coalesce(met.outcome, step.result);
end $$;

create function zirbana.sleep(id uuid, delivery uuid, duration interval) returns boolean language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(sleep.id, sleep.delivery);
    met zirbana.op := zirbana.recorded(got, 'sleep', 'sleep');
    due timestamptz := coalesce((met.outcome->>'until')::timestamptz, clock_timestamp() + sleep.duration);
begin
    perform zirbana.mark(sleep.id, got.replayed + 1);
    if met.job is null then
        insert into zirbana.op (job, ordinal, kind, name, outcome) values (sleep.id, got.replayed + 1, 'sleep', 'sleep', jsonb_build_object('until', due));
    end if;
    if due <= clock_timestamp() then
        update zirbana.job j set replayed = got.replayed + 1 where j.id = sleep.id;
        return true;
    end if;
    perform zirbana.suspend(sleep.id, due);
    return false;
end $$;

create function zirbana.wait(id uuid, delivery uuid, name text, timeout interval) returns jsonb language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(wait.id, wait.delivery);
    met zirbana.op := zirbana.recorded(got, 'wait', wait.name);
    deadline timestamptz;
    emitted zirbana.event;
    outcome jsonb;
begin
    if wait.timeout is null then
        raise exception 'wait % of job % states no timeout', wait.name, wait.id using errcode = 'null_value_not_allowed';
    end if;
    perform zirbana.mark(wait.id, got.replayed + 1);
    if met.job is not null then
        update zirbana.job j set replayed = got.replayed + 1 where j.id = wait.id;
        return met.outcome;
    end if;
    perform pg_advisory_xact_lock(hashtextextended(got.queue || ':' || wait.name, 0));
    insert into zirbana.wait (job, queue, name, deadline) values (wait.id, got.queue, wait.name, clock_timestamp() + wait.timeout) on conflict do nothing;
    select w.deadline into deadline from zirbana.wait w where w.job = wait.id and w.name = wait.name;
    select * into emitted from zirbana.event e where e.queue = got.queue and e.name = wait.name;
    outcome := case when emitted.name is not null and emitted.at <= deadline then jsonb_build_object('event', emitted.payload)
                    when deadline <= clock_timestamp() then '{"timeout": true}' end;
    if outcome is null then
        perform zirbana.suspend(wait.id, deadline);
        return null;
    end if;
    insert into zirbana.op (job, ordinal, kind, name, outcome) values (wait.id, got.replayed + 1, 'wait', wait.name, outcome);
    delete from zirbana.wait w where w.job = wait.id and w.name = wait.name;
    update zirbana.job j set replayed = got.replayed + 1 where j.id = wait.id;
    return outcome;
end $$;

create function zirbana.emitted(queue text, name text, payload jsonb) returns int language plpgsql as $$
declare
    woken int;
begin
    perform pg_advisory_xact_lock(hashtextextended(emitted.queue || ':' || emitted.name, 0));
    insert into zirbana.event (queue, name, payload) values (emitted.queue, emitted.name, emitted.payload) on conflict do nothing;
    update zirbana.job j set visible_at = clock_timestamp() from zirbana.wait w
        where w.queue = emitted.queue and w.name = emitted.name and j.id = w.job and j.state = 'waiting' and j.delivery is null;
    get diagnostics woken = row_count;
    return woken;
end $$;

create function zirbana.emit(queue text, name text, payload json) returns int language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named zirbana.queue := zirbana.admitted(emit.queue);
begin
    if named.stream then
        raise exception 'stream % takes no event', emit.queue using errcode = 'ZW003';
    end if;
    if named.home then
        return zirbana.emitted(emit.queue, emit.name, emit.payload::jsonb);
    end if;
    insert into zirbana.outbox (id, queue, message, event, visible_at, digest)
        values (zirbana.opid(), emit.queue, emit.payload, emit.name, clock_timestamp(), md5(emit.payload::text))
        on conflict do nothing;
    return 0;
end $$;

-- --- [TRANSFERS]

create function zirbana.homed() returns json language sql stable as $$
    select json_build_object('queues', coalesce((select json_agg(q.name) from zirbana.queue q where q.home), '[]'), 'accepted', (select h.accepted from zirbana.high h))
$$;

create function zirbana.take(homed json) returns json language plpgsql as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    spent bigint := 0;
    taken json[] := '{}';
    until timestamptz := clock_timestamp() + zirbana.horizon((select min(q.home_window) from zirbana.queue q
                                                              where q.name in (select json_array_elements_text(take.homed->'queues'))));
    sent record;
    built json;
begin
    for sent in select o.position, o.id, o.queue, q.stream, o.message, o.headers, o.key, o.event, o.visible_at, o.sent_at, o.digest
                from zirbana.outbox o join zirbana.queue q on q.name = o.queue
                where o.acked_at is null and o.queue in (select json_array_elements_text(take.homed->'queues'))
                order by o.position loop
        built := json_build_object('id', sent.id, 'queue', sent.queue, 'stream', sent.stream, 'message', sent.message, 'headers', sent.headers::jsonb, 'key', sent.key,
                                   'event', sent.event, 'visible_at', sent.visible_at, 'sent_at', sent.sent_at, 'digest', sent.digest);
        exit when spent > 0 and spent + octet_length(built::text) > budget;
        taken := taken || built;
        spent := spent + octet_length(built::text);
    end loop;
    return json_build_object('origin', (select s.origin from zirbana.self s), 'until', until, 'rows', array_to_json(taken));
end $$;

create function zirbana.admit(taken json) returns json language plpgsql as $$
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
                                                      'disposition', case when met.digest = entry->>'digest' then 'duplicate' else 'conflict' end);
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
                                      (entry->>'visible_at')::timestamptz, (entry->>'sent_at')::timestamptz);
            said := case when holder = (entry->>'id')::uuid then 'job' else 'merged' end;
        end if;
        insert into zirbana.received (id, origin, digest, job, disposition, accepted)
            values ((entry->>'id')::uuid, source, entry->>'digest', holder, said::zirbana.disposition, reached);
        answered := answered || json_build_object('id', entry->>'id', 'accepted', reached, 'disposition', said);
    end loop;
    update zirbana.high h set accepted = reached where h.accepted < reached;
    return array_to_json(answered);
end $$;

create function zirbana.ack(answers json) returns int language sql as $$
    with acked as (update zirbana.outbox o set acked_at = clock_timestamp(), accepted = (a->>'accepted')::bigint from json_array_elements(ack.answers) a
                   where o.id = (a->>'id')::uuid and o.acked_at is null returning 1)
    select count(*)::int from acked
$$;

create function zirbana.receipts(source uuid, after uuid) returns uuid[] language plpgsql stable as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    spent bigint := 0;
    held uuid[] := '{}';
    receipt record;
begin
    for receipt in select r.id, pg_column_size(r.*) as size from zirbana.received r
                   where r.origin = receipts.source and r.id >= coalesce(receipts.after, '00000000-0000-0000-0000-000000000000'::uuid)
                     and r.id is distinct from receipts.after
                   order by r.id loop
        exit when spent > 0 and spent + receipt.size > budget;
        held := held || receipt.id;
        spent := spent + receipt.size;
    end loop;
    return held;
end $$;

create function zirbana.settled(ids uuid[]) returns uuid[] language sql as $$
    select coalesce(array_agg(i), '{}') from unnest(settled.ids) i
    where not exists (select from zirbana.outbox o join zirbana.queue q on q.name = o.queue
                      where o.id = i and (o.acked_at is null or o.acked_at >= clock_timestamp() - zirbana.horizon(q.home_window)))
$$;

create function zirbana.retire(ids uuid[]) returns int language sql as $$
    with gone as (delete from zirbana.received r where r.id = any(retire.ids) returning 1) select count(*)::int from gone
$$;

create function zirbana.reopen(homed json) returns int language sql as $$
    with reopened as (update zirbana.outbox o set acked_at = null, accepted = null
                      where o.queue in (select json_array_elements_text(reopen.homed->'queues')) and o.accepted > (reopen.homed->>'accepted')::bigint returning 1)
    select count(*)::int from reopened
$$;

-- --- [STREAMS]

create function zirbana.moved(stream text) returns int language plpgsql as $$
declare
    head zirbana.head;
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    spent bigint := 0;
    taken uuid[] := '{}';
    part text;
    entry record;
    given int;
begin
    perform zirbana.here(moved.stream, true);
    select * into head from zirbana.head h where h.stream = moved.stream for update;
    for i in 0..2 loop
        part := format('log_%s_%s', head.number, head.next / head.width + i);
        continue when to_regclass('zirbana.' || part) is not null;
        execute format('create table zirbana.%I (like zirbana.log including defaults including constraints)', part);
        execute format('alter table zirbana.log attach partition zirbana.%I for values from (%L, %s) to (%L, %s)',
                       part, moved.stream, (head.next / head.width + i) * head.width, moved.stream, (head.next / head.width + i + 1) * head.width);
    end loop;
    for entry in select i.id, pg_column_size(i.*) as size from zirbana.intake i where i.stream = moved.stream order by i.at, i.id loop
        exit when cardinality(taken) = (head.next / head.width + 3) * head.width - head.next or (spent > 0 and spent + entry.size > budget);
        taken := taken || entry.id;
        spent := spent + entry.size;
    end loop;
    with gone as (delete from zirbana.intake i where i.id = any(taken) returning i.id, i.at, i.payload, i.headers)
    insert into zirbana.log (stream, position, id, at, payload, headers)
        select moved.stream, head.next + row_number() over (order by g.at, g.id) - 1, g.id, g.at, g.payload, g.headers from gone g;
    get diagnostics given = row_count;
    update zirbana.head h set next = h.next + given where h.stream = moved.stream;
    return given;
end $$;

create function zirbana.claim(stream text, grp text, from_start boolean, lease interval) returns uuid language plpgsql as $$
declare
    taken uuid := uuidv7();
begin
    perform zirbana.here(claim.stream, true);
    insert into zirbana.reader (stream, grp, position)
        select claim.stream, claim.grp, case when claim.from_start then coalesce((select min(l.position) from zirbana.log l where l.stream = claim.stream), h.next) else h.next end
        from zirbana.head h where h.stream = claim.stream
        on conflict do nothing;
    update zirbana.reader r set token = taken, until = clock_timestamp() + claim.lease
        where r.stream = claim.stream and r.grp = claim.grp and (r.token is null or r.until <= clock_timestamp());
    return case when found then taken end;
end $$;

create function zirbana.entries(stream text, grp text, token uuid, bound int, lease interval)
    returns table ("position" bigint, id uuid, at timestamptz, headers jsonb, payload text) language plpgsql as $$
#variable_conflict use_column
declare
    held zirbana.reader;
begin
    select * into held from zirbana.reader r where r.stream = entries.stream and r.grp = entries.grp for update;
    if not found or held.token is distinct from entries.token or held.until <= clock_timestamp() then
        raise exception 'token % of group % no longer holds stream %', entries.token, entries.grp, entries.stream using errcode = 'ZW001';
    end if;
    update zirbana.reader r set until = clock_timestamp() + entries.lease where r.stream = entries.stream and r.grp = entries.grp;
    return query select l.position, md5(l.id::text || '/' || entries.grp)::uuid, l.at, l.headers::jsonb, l.payload::text from zirbana.log l
        where l.stream = entries.stream and l.position >= held.position order by l.position limit entries.bound;
end $$;

create function zirbana.advance(stream text, grp text, token uuid, past bigint) returns void language plpgsql as $$
begin
    update zirbana.reader r set position = greatest(r.position, advance.past + 1)
        where r.stream = advance.stream and r.grp = advance.grp and r.token = advance.token and r.until > clock_timestamp();
    if not found then
        raise exception 'token % of group % no longer holds stream %', advance.token, advance.grp, advance.stream using errcode = 'ZW001';
    end if;
end $$;

-- --- [RETENTION]

create function zirbana.doomed() returns table (stream text, part text, detach text) language sql as $$
    with parts as (
        select h.stream, c.relname::text as part, (regexp_match(c.relname, '_(\d+)$'))[1]::bigint * h.width as low, h.width, h.next, h.allocation, q.retention,
               i.inhrelid is null as detached, coalesce(i.inhdetachpending, false) as pending, pg_total_relation_size(c.oid) as bytes
        from zirbana.head h join zirbana.queue q on q.name = h.stream
        join pg_class c on c.relnamespace = 'zirbana'::regnamespace and c.relkind = 'r' and c.relname like 'log\_' || h.number || '\_%'
        left join pg_inherits i on i.inhrelid = c.oid and i.inhparent = 'zirbana.log'::regclass
    ), ranked as (
        select p.*, sum(p.bytes) over (partition by p.stream order by p.low desc) as newer_bytes from parts p
    )
    select r.stream, r.part,
           case when r.detached then null
                when r.pending then format('alter table zirbana.log detach partition zirbana.%I finalize', r.part)
                else format('alter table zirbana.log detach partition zirbana.%I concurrently', r.part) end
    from ranked r
    where r.detached or r.pending
       or (r.low + r.width <= r.next
           and ((select l.at from zirbana.log l where l.stream = r.stream and l.position >= r.low and l.position < r.low + r.width order by l.position desc limit 1)
                    < clock_timestamp() - r.retention
                or r.newer_bytes > r.allocation))
    order by r.stream, r.low
$$;

create function zirbana.dropped(stream text, part text) returns bigint language plpgsql as $$
declare
    unread bigint;
begin
    if not exists (select from zirbana.head h where h.stream = dropped.stream and dropped.part like 'log\_' || h.number || '\_%') then
        raise exception '% is no log table of stream %', dropped.part, dropped.stream using errcode = 'undefined_table';
    end if;
    execute format('select count(*) from zirbana.%I where position >= coalesce((select min(r.position) from zirbana.reader r where r.stream = %L), 0)',
                   dropped.part, dropped.stream) into unread;
    update zirbana.head h set dropped = h.dropped + unread where h.stream = dropped.stream;
    execute format('drop table zirbana.%I', dropped.part);
    return unread;
end $$;

create function zirbana.swept() returns int language plpgsql as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    spent bigint := 0;
    jobs uuid[] := '{}';
    sends uuid[] := '{}';
    queues text[] := '{}';
    names text[] := '{}';
    finished record;
    acked record;
    emission record;
    logged record;
    entry record;
    reach bigint;
    removed int;
    unread int;
    total int := 0;
begin
    for finished in select j.id, pg_column_size(j.*) as size from zirbana.job j join zirbana.queue q on q.name = j.queue
                    where j.state <> 'waiting' and j.finished_at < clock_timestamp() - q.retention order by j.finished_at loop
        exit when spent > 0 and spent + finished.size > budget;
        jobs := jobs || finished.id;
        spent := spent + finished.size;
    end loop;
    delete from zirbana.job j where j.id = any(jobs);
    get diagnostics removed = row_count;
    total := total + removed;
    spent := 0;
    for emission in select e.queue, e.name, pg_column_size(e.*) as size from zirbana.event e join zirbana.queue q on q.name = e.queue
                    where e.at < clock_timestamp() - q.retention and not exists (select from zirbana.wait w where w.queue = e.queue and w.name = e.name)
                    order by e.at loop
        exit when spent > 0 and spent + emission.size > budget;
        queues := queues || emission.queue;
        names := names || emission.name;
        spent := spent + emission.size;
    end loop;
    delete from zirbana.event e using unnest(queues, names) d (queue, name) where e.queue = d.queue and e.name = d.name;
    get diagnostics removed = row_count;
    total := total + removed;
    spent := 0;
    for acked in select o.id, pg_column_size(o.*) as size from zirbana.outbox o join zirbana.queue q on q.name = o.queue
                 where o.acked_at < clock_timestamp() - zirbana.horizon(q.home_window) order by o.acked_at loop
        exit when spent > 0 and spent + acked.size > budget;
        sends := sends || acked.id;
        spent := spent + acked.size;
    end loop;
    delete from zirbana.outbox o where o.id = any(sends);
    get diagnostics removed = row_count;
    total := total + removed;
    for logged in select h.stream, h.next, h.next / h.width * h.width as low, q.retention from zirbana.head h join zirbana.queue q on q.name = h.stream
                  where q.home order by h.stream for update of h loop
        spent := 0;
        reach := null;
        for entry in select l.position, l.at, pg_column_size(l.*) as size from zirbana.log l
                     where l.stream = logged.stream and l.position >= logged.low and l.position < logged.next order by l.position loop
            exit when entry.at >= clock_timestamp() - logged.retention or (spent > 0 and spent + entry.size > budget);
            reach := entry.position;
            spent := spent + entry.size;
        end loop;
        with gone as (delete from zirbana.log l where l.stream = logged.stream and l.position >= logged.low and l.position <= reach returning l.position)
        select count(*), count(*) filter (where g.position >= coalesce((select min(r.position) from zirbana.reader r where r.stream = logged.stream), 0))
            into removed, unread from gone g;
        update zirbana.head h set dropped = h.dropped + unread where h.stream = logged.stream and unread > 0;
        total := total + removed;
    end loop;
    return total;
end $$;

-- --- [COMPOSITION] ---------------------------------------------------------------------

-- --- [INDEXES]

create index job_ready on zirbana.job (queue, visible_at) where state = 'waiting';
create unique index job_key on zirbana.job (queue, key) where state = 'waiting' and key is not null;
create index job_finished on zirbana.job (finished_at) where state <> 'waiting';
create index outbox_open on zirbana.outbox (position) where acked_at is null;
create index outbox_acked on zirbana.outbox (acked_at) where acked_at is not null;
create index received_origin on zirbana.received (origin, id);
create index wait_name on zirbana.wait (queue, name);
create index event_at on zirbana.event (at);
create index intake_order on zirbana.intake (stream, at, id);

-- --- [ROWS]

insert into zirbana.self (version) values (current_setting('zirbana.version')::int);
insert into zirbana.high default values;
