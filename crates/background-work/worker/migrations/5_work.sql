-- --- [TYPES] ---------------------------------------------------------------------------

create type zirbana.state as enum ('waiting', 'done', 'dead');
create type zirbana.cause as enum ('failed', 'attempts', 'diverged');
create type zirbana.status as enum ('applied', 'busy', 'lost');
create type zirbana.kind as enum ('step', 'sleep', 'wait');
create type zirbana.phase as enum ('pending', 'completed');
create type zirbana.disposition as enum ('job', 'merged', 'event');
create domain zirbana.headers as jsonb check (jsonb_typeof(value) = 'object' and not value @? '$.* ? (@.type() != "string")');

-- --- [MODELS] --------------------------------------------------------------------------

-- --- [DATABASE]

create table zirbana.self (
    one            boolean primary key default true check (one),
    origin         uuid not null default uuidv7(),
    restore_window interval not null default '0',
    lifted         timestamptz,
    writing        text[]
);

create table zirbana.queue (
    name        text primary key,
    stream      boolean not null default false,
    receiver    text,
    retention   interval not null default '7 days',
    home_window interval not null default '0',
    floor       timestamptz not null default '-infinity',
    senders     text[] not null default '{}',
    mark        bigint not null default 0,
    fired       timestamptz,
    check (receiver is null or senders = '{}')
);

-- --- [JOBS]

create table zirbana.job (
    id            uuid primary key,
    queue         text not null,
    message       json not null,
    headers       zirbana.headers not null default '{}',
    key           text,
    state         zirbana.state not null default 'waiting',
    attempt       int not null default 0 check (attempt >= 0),
    delivery      uuid,
    lease_until   timestamptz,
    lease_version text,
    run_version   text,
    replayed      int not null default 0,
    visible_at    timestamptz not null,
    enqueued_at   timestamptz not null,
    finished_at   timestamptz,
    check ((delivery is null) = (lease_until is null)),
    check (state = 'waiting' or delivery is null),
    check ((state = 'waiting') = (finished_at is null))
);

create table zirbana.code_version (
    queue   text not null,
    version text not null,
    first   timestamptz not null,
    primary key (queue, version)
);

-- --- [TRANSFERS]

create table zirbana.outbox (
    position   bigint generated always as identity,
    id         uuid primary key,
    queue      text not null,
    message    json not null,
    headers    zirbana.headers not null default '{}',
    key        text,
    event      text,
    delay      interval,
    sent_at    timestamptz not null default clock_timestamp(),
    digest     bytea not null,
    acked_at   timestamptz,
    accepted   bigint,
    parked_at  timestamptz,
    check (acked_at is null or parked_at is null)
);

create table zirbana.high (
    one      boolean primary key default true check (one),
    accepted bigint not null default 0
);

create table zirbana.received (
    id          uuid primary key,
    origin      uuid not null,
    queue       text not null,
    sequence    bigint not null,
    digest      bytea not null,
    job         uuid,
    disposition zirbana.disposition not null,
    accepted    bigint not null
);

-- --- [STEPS]

create table zirbana.op (
    job      uuid not null references zirbana.job on delete cascade,
    ordinal  int not null,
    kind     zirbana.kind not null,
    name     text not null,
    phase    zirbana.phase not null,
    deadline timestamptz,
    outcome  jsonb,
    primary key (job, ordinal),
    check ((phase = 'completed') = (outcome is not null)),
    check (kind = 'step' or deadline is not null)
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
    stream  text not null,
    payload json not null,
    headers zirbana.headers not null default '{}',
    at      timestamptz not null
);

create table zirbana.head (
    stream     text primary key,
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

create table zirbana.partition (
    stream   text not null,
    low      bigint not null,
    relation regclass not null,
    primary key (stream, low)
);

create table zirbana.reader (
    stream     text not null,
    "group"    text not null,
    position   bigint not null,
    reach      bigint,
    token      uuid,
    until      timestamptz,
    attempt    int not null default 0 check (attempt >= 0),
    dropped    bigint not null default 0,
    primary key (stream, "group"),
    check ((token is null) = (until is null))
);

-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [DATABASE]

create function zirbana.home(name text, stream boolean, retention interval, senders text[]) returns void language sql as $$
    insert into zirbana.queue (name, stream, retention, senders) values (home.name, home.stream, home.retention, home.senders)
        on conflict (name) do update set receiver = null, stream = excluded.stream, retention = excluded.retention, senders = excluded.senders;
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
    if named.receiver is not null then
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

create function zirbana.version() returns bigint language sql stable security definer set search_path = pg_catalog, pg_temp as $$
    select max(m.version) from zirbana.migrations m where m.success
$$;

create function zirbana.visible(delay interval) returns timestamptz language sql as $$
    select greatest(clock_timestamp(), s.lifted) + coalesce(visible.delay, '0') from zirbana.self s
$$;

create function zirbana.digest(queue text, id uuid, event text, key text, delay interval, message json, headers jsonb) returns bytea language sql immutable as $$
    select sha256(convert_to(jsonb_build_array(digest.queue, digest.id, digest.event, digest.key, digest.delay, digest.message::jsonb, digest.headers)::text, 'UTF8'))
$$;

-- --- [JOBS]

create function zirbana.operation_id() returns uuid language plpgsql as $$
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
    select set_config('zirbana.sent', case when current_setting('zirbana.job', true) = mark.job::text and current_setting('zirbana.op', true) = mark.op::text
                                           then current_setting('zirbana.sent', true) else '0' end, true),
           set_config('zirbana.job', mark.job::text, true), set_config('zirbana.op', mark.op::text, true)
$$;

create function zirbana.key(job uuid, name text) returns uuid language sql immutable as $$
    select md5(key.job::text || '/key:' || key.name)::uuid
$$;

create function zirbana.enqueue(made uuid, homed text, body json, carried jsonb, keyed text, delay interval, sent timestamptz) returns uuid language plpgsql as $$
declare
    got uuid;
begin
    lock table zirbana.job in row exclusive mode;
    loop
        insert into zirbana.job (id, queue, message, headers, key, visible_at, enqueued_at) values (made, homed, body, carried, keyed, zirbana.visible(delay), sent)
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
    made uuid := zirbana.operation_id();
begin
    if named.stream and (send.key is not null or send.delay is not null) then
        raise exception 'stream % takes no key and no delay', send.name using errcode = 'ZW003';
    end if;
    if named.receiver is not null then
        insert into zirbana.outbox (id, queue, message, headers, key, delay, digest)
            values (made, send.name, send.message, send.headers, send.key, send.delay, zirbana.digest(send.name, made, null, send.key, send.delay, send.message, send.headers))
            on conflict do nothing;
        return made;
    end if;
    if named.stream then
        insert into zirbana.intake (id, stream, payload, headers, at) values (made, send.name, send.message, send.headers, clock_timestamp()) on conflict do nothing;
        return made;
    end if;
    return zirbana.enqueue(made, send.name, send.message, send.headers, send.key, send.delay, clock_timestamp());
end $$;

create function zirbana.schedule(name text, due timestamptz) returns uuid language sql as $$
    with homed as (select q.name from zirbana.here(schedule.name, false) q),
         raised as (update zirbana.queue q set fired = schedule.due from homed h
                    where q.name = h.name and (q.fired is null or q.fired < schedule.due) returning q.name, q.fired)
    select zirbana.enqueue(uuidv7(), r.name, to_json(to_char(r.fired at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')), '{}', null, null, clock_timestamp())
    from raised r
$$;

create function zirbana.hold(job uuid, delivery uuid) returns zirbana.job language plpgsql as $$
declare
    got zirbana.job;
begin
    lock table zirbana.job in row exclusive mode;
    select * into got from zirbana.job j where j.id = hold.job for update;
    if (found and got.delivery is not distinct from hold.delivery and got.lease_until > clock_timestamp()) is not true then
        raise exception 'delivery % of job % no longer holds its lease', hold.delivery, hold.job using errcode = 'ZW001';
    end if;
    return got;
end $$;

create function zirbana.bury(id uuid, cause zirbana.cause) returns void language sql as $$
    update zirbana.job j set state = 'dead', finished_at = clock_timestamp(), delivery = null, lease_until = null, headers = j.headers || jsonb_build_object('dead', bury.cause)
        where j.id = bury.id
$$;

create function zirbana.lease(name text, attempts int, wanted int, lease interval, version text)
    returns table (id text, delivery text, attempt int, enqueued_at timestamptz, headers jsonb, message json) language plpgsql as $$
#variable_conflict use_column
declare
    named zirbana.queue := zirbana.here(lease.name, false);
    latest boolean := lease.version is not null and not exists (
        select from zirbana.code_version c where c.queue = lease.name and c.version <> lease.version
            and c.first > coalesce((select o.first from zirbana.code_version o where o.queue = lease.name and o.version = lease.version), 'infinity'));
    owed int := lease.wanted;
    taken record;
    held uuid[] := '{}';
    seen timestamptz[] := '{}';
begin
    while owed > 0 loop
        for taken in update zirbana.job j
            set attempt = j.attempt + 1, delivery = uuidv7(), lease_until = clock_timestamp() + lease.lease, visible_at = zirbana.visible(lease.lease),
                replayed = 0, lease_version = lease.version, run_version = case when j.run_version is not null then lease.version end
            from (select w.id, w.visible_at from zirbana.job w
                  where w.queue = lease.name and w.state = 'waiting' and w.visible_at >= named.floor and w.visible_at <= clock_timestamp()
                    and (w.run_version is null or w.run_version = lease.version or latest)
                  order by w.visible_at, w.id limit owed for update skip locked) w
            where j.id = w.id
            returning j.id, j.attempt, w.visible_at as was loop
            if taken.attempt <= lease.attempts then
                owed := owed - 1;
                held := held || taken.id;
                seen := seen || taken.was;
            else
                perform zirbana.bury(taken.id, 'attempts');
            end if;
        end loop;
        exit when not found;
    end loop;
    if lease.version is not null and cardinality(held) > 0 then
        insert into zirbana.code_version (queue, version, first) values (lease.name, lease.version, clock_timestamp()) on conflict do nothing;
    end if;
    return query select j.id::text, j.delivery::text, j.attempt, j.enqueued_at, j.headers::jsonb, j.message
        from unnest(held, seen) h (id, was) join zirbana.job j on j.id = h.id order by h.was, h.id;
end $$;

create function zirbana.renew(ids uuid[], deliveries uuid[], lease interval) returns setof zirbana.status language plpgsql as $$
begin
    lock table zirbana.job in row exclusive mode;
    return query
    with asked as (select a.id, a.delivery, a.n from unnest(renew.ids, renew.deliveries) with ordinality a (id, delivery, n)),
         free as (select j.id, j.delivery from zirbana.job j join asked a on a.id = j.id and a.delivery = j.delivery
                  where j.lease_until > clock_timestamp() for update of j skip locked),
         moved as (update zirbana.job j set lease_until = clock_timestamp() + renew.lease, visible_at = zirbana.visible(renew.lease)
                   from free f where j.id = f.id returning j.id, f.delivery)
    select case when m.id is not null then 'applied'::zirbana.status
                when exists (select from zirbana.job j where j.id = a.id and j.delivery = a.delivery and j.lease_until > clock_timestamp()) then 'busy'
                else 'lost' end
    from asked a left join moved m on m.id = a.id and m.delivery = a.delivery order by a.n;
end $$;

create function zirbana.settle(ids uuid[], deliveries uuid[], nexts text[], delays interval[]) returns setof zirbana.status language plpgsql as $$
begin
    lock table zirbana.job in row exclusive mode;
    return query
    with asked as (select a.id, a.delivery, a.next, a.delay, a.n from unnest(settle.ids, settle.deliveries, settle.nexts, settle.delays) with ordinality a (id, delivery, next, delay, n)),
         free as (select j.id, j.delivery, j.replayed, (select count(*) from zirbana.op o where o.job = j.id) as recorded from zirbana.job j
                  join asked a on a.id = j.id and a.delivery = j.delivery where j.lease_until > clock_timestamp() for update of j skip locked),
         decided as (select f.id, f.delivery, a.delay, case when a.next = 'done' and f.replayed < f.recorded then 'diverged' else a.next end as next
                     from free f join asked a on a.id = f.id and a.delivery = f.delivery),
         ended as (update zirbana.job j
                   set state = case d.next when 'done' then 'done' when 'retry' then 'waiting' else 'dead' end::zirbana.state,
                       finished_at = case when d.next = 'retry' then null else clock_timestamp() end,
                       visible_at = case when d.next = 'retry' then zirbana.visible(d.delay) else j.visible_at end,
                       headers = case when d.next in ('done', 'retry') then j.headers else j.headers || jsonb_build_object('dead', d.next) end,
                       delivery = null, lease_until = null
                   from decided d where j.id = d.id returning j.id, d.delivery)
    select case when e.id is not null then 'applied'::zirbana.status
                when exists (select from zirbana.job j where j.id = a.id and j.delivery = a.delivery and j.lease_until > clock_timestamp()) then 'busy'
                else 'lost' end
    from asked a left join ended e on e.id = a.id and e.delivery = a.delivery order by a.n;
end $$;

create function zirbana.complete(id uuid, delivery uuid) returns void language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(complete.id, complete.delivery);
    recorded int := (select count(*) from zirbana.op o where o.job = complete.id);
begin
    if got.replayed < recorded then
        raise exception 'job % completes having replayed % of its % recorded operations', complete.id, got.replayed, recorded using errcode = 'ZW004';
    end if;
    perform zirbana.mark(complete.id, 0);
    update zirbana.job j set state = 'done', finished_at = clock_timestamp(), delivery = null, lease_until = null where j.id = complete.id;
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
            where q.receiver is null and not q.stream;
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

create function zirbana.journal(got zirbana.job, kind zirbana.kind, name text, deadline timestamptz, outcome jsonb) returns void language sql as $$
    insert into zirbana.op (job, ordinal, kind, name, phase, deadline, outcome)
        values (journal.got.id, journal.got.replayed + 1, journal.kind, journal.name, case when journal.outcome is null then 'pending' else 'completed' end::zirbana.phase,
                journal.deadline, journal.outcome)
        on conflict (job, ordinal) do update set phase = excluded.phase, outcome = excluded.outcome;
    update zirbana.job j set run_version = j.lease_version where j.id = journal.got.id and j.run_version is null;
    update zirbana.job j set replayed = j.replayed + 1 where j.id = journal.got.id and journal.outcome is not null;
$$;

create function zirbana.suspend(job uuid, due timestamptz) returns void language sql as $$
    update zirbana.job j set visible_at = greatest(suspend.due, zirbana.visible(null)), delivery = null, lease_until = null, attempt = j.attempt - 1 where j.id = suspend.job
$$;

create function zirbana.step(id uuid, delivery uuid, name text, result jsonb) returns jsonb language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(step.id, step.delivery);
    met zirbana.op := zirbana.recorded(got, 'step', step.name);
begin
    perform zirbana.mark(step.id, got.replayed + 1);
    if met.phase = 'completed' then
        update zirbana.job j set replayed = got.replayed + 1 where j.id = step.id;
        return met.outcome;
    end if;
    perform zirbana.journal(got, 'step', step.name, null, step.result);
    return step.result;
end $$;

create function zirbana.sleep(id uuid, delivery uuid, duration interval) returns boolean language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(sleep.id, sleep.delivery);
    met zirbana.op := zirbana.recorded(got, 'sleep', 'sleep');
    due timestamptz := coalesce(met.deadline, clock_timestamp() + sleep.duration);
begin
    perform zirbana.mark(sleep.id, got.replayed + 1);
    if met.phase = 'completed' then
        update zirbana.job j set replayed = got.replayed + 1 where j.id = sleep.id;
        return true;
    end if;
    if due <= clock_timestamp() then
        perform zirbana.journal(got, 'sleep', 'sleep', due, 'true');
        return true;
    end if;
    perform zirbana.journal(got, 'sleep', 'sleep', due, null);
    perform zirbana.suspend(sleep.id, due);
    return false;
end $$;

create function zirbana.wait(id uuid, delivery uuid, name text, timeout interval) returns jsonb language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(wait.id, wait.delivery);
    met zirbana.op;
    due timestamptz;
    emitted zirbana.event;
    outcome jsonb;
begin
    if wait.timeout is null then
        raise exception 'wait % of job % states no timeout', wait.name, wait.id using errcode = 'null_value_not_allowed';
    end if;
    met := zirbana.recorded(got, 'wait', wait.name);
    perform zirbana.mark(wait.id, got.replayed + 1);
    if met.phase = 'completed' then
        update zirbana.job j set replayed = got.replayed + 1 where j.id = wait.id;
        return met.outcome;
    end if;
    perform pg_advisory_xact_lock(hashtextextended(got.queue || ':' || wait.name, 0));
    due := coalesce(met.deadline, clock_timestamp() + wait.timeout);
    select * into emitted from zirbana.event e where e.queue = got.queue and e.name = wait.name;
    outcome := case when emitted.name is not null and emitted.at <= due then jsonb_build_object('event', emitted.payload)
                    when due <= clock_timestamp() then to_jsonb('timeout'::text) end;
    perform zirbana.journal(got, 'wait', wait.name, due, outcome);
    if outcome is null then
        perform zirbana.suspend(wait.id, due);
    end if;
    return outcome;
end $$;

create function zirbana.emitted(queue text, name text, payload jsonb) returns int language plpgsql as $$
declare
    woken int;
begin
    perform pg_advisory_xact_lock(hashtextextended(emitted.queue || ':' || emitted.name, 0));
    insert into zirbana.event (queue, name, payload) values (emitted.queue, emitted.name, emitted.payload) on conflict do nothing;
    update zirbana.job j set visible_at = zirbana.visible(null) from zirbana.op o
        where o.job = j.id and o.kind = 'wait' and o.phase = 'pending' and o.name = emitted.name
          and j.queue = emitted.queue and j.state = 'waiting' and j.delivery is null;
    get diagnostics woken = row_count;
    return woken;
end $$;

create function zirbana.emit(queue text, name text, payload json) returns int language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named zirbana.queue := zirbana.admitted(emit.queue);
    made uuid;
begin
    if named.stream then
        raise exception 'stream % takes no event', emit.queue using errcode = 'ZW003';
    end if;
    if named.receiver is null then
        return zirbana.emitted(emit.queue, emit.name, emit.payload::jsonb);
    end if;
    made := zirbana.operation_id();
    insert into zirbana.outbox (id, queue, message, event, digest)
        values (made, emit.queue, emit.payload, emit.name, zirbana.digest(emit.queue, made, emit.name, null, null, emit.payload, '{}'))
        on conflict do nothing;
    return 0;
end $$;

-- --- [TRANSFERS]

create function zirbana.homed() returns json language sql stable as $$
    select json_build_object('queues', coalesce((select json_agg(q.name) from zirbana.queue q where q.receiver is null), '[]'), 'accepted', (select h.accepted from zirbana.high h))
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
    if exists (select from zirbana.outbox o where o.queue in (select json_array_elements_text(take.homed->'queues')) and o.accepted > (take.homed->>'accepted')::bigint
               and o.parked_at is null) then
        return json_build_object('origin', (select s.origin from zirbana.self s), 'until', until, 'rows', '[]'::json);
    end if;
    for sent in select o.position, o.id, o.queue, q.stream, o.message, o.headers, o.key, o.event, o.delay, o.sent_at, o.digest
                from zirbana.outbox o join zirbana.queue q on q.name = o.queue
                where o.acked_at is null and o.parked_at is null and o.queue in (select json_array_elements_text(take.homed->'queues'))
                order by o.position loop
        built := json_build_object('id', sent.id, 'queue', sent.queue, 'stream', sent.stream, 'message', sent.message, 'headers', sent.headers::jsonb, 'key', sent.key,
                                   'event', sent.event, 'delay', sent.delay, 'sent_at', sent.sent_at, 'digest', encode(sent.digest, 'hex'), 'sequence', sent.position);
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

create function zirbana.ack(answers json) returns int language sql as $$
    with acked as (update zirbana.outbox o
                   set acked_at = case when a->>'disposition' = 'conflict' then null else clock_timestamp() end,
                       parked_at = case when a->>'disposition' = 'conflict' then clock_timestamp() end,
                       accepted = (a->>'accepted')::bigint
                   from json_array_elements(ack.answers) a
                   where o.id = (a->>'id')::uuid and o.acked_at is null and o.parked_at is null returning 1)
    select count(*)::int from acked
$$;

create function zirbana.marks() returns json language sql stable as $$
    select coalesce(json_object_agg(q.name, q.mark), '{}') from zirbana.queue q where q.receiver is not null
$$;

create function zirbana.retire(origin uuid, marks json) returns int language plpgsql as $$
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

create function zirbana.reopen(homed json) returns int language sql as $$
    with reopened as (update zirbana.outbox o set acked_at = null, accepted = null
                      where o.queue in (select json_array_elements_text(reopen.homed->'queues')) and o.accepted > (reopen.homed->>'accepted')::bigint
                        and o.parked_at is null returning 1)
    select count(*)::int from reopened
$$;

-- --- [STREAMS]

create function zirbana.append(stream text) returns int language plpgsql as $$
declare
    head zirbana.head;
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    spent bigint := 0;
    taken uuid[] := '{}';
    bound bigint;
    part text;
    entry record;
    given int;
begin
    perform zirbana.here(append.stream, true);
    select * into head from zirbana.head h where h.stream = append.stream for update;
    for i in 0..2 loop
        bound := (head.next / head.width + i) * head.width;
        continue when exists (select from zirbana.partition p where p.stream = append.stream and p.low = bound);
        part := format('log_%s_%s', head.number, head.next / head.width + i);
        execute format('create table zirbana.%I (like zirbana.log including defaults including constraints)', part);
        execute format('alter table zirbana.log attach partition zirbana.%I for values from (%L, %s) to (%L, %s)', part, append.stream, bound, append.stream, bound + head.width);
        insert into zirbana.partition (stream, low, relation) values (append.stream, bound, format('zirbana.%I', part)::regclass);
    end loop;
    for entry in select i.id, pg_column_size(i.*) as size from zirbana.intake i where i.stream = append.stream order by i.at, i.id loop
        exit when cardinality(taken) = (head.next / head.width + 3) * head.width - head.next or (spent > 0 and spent + entry.size > budget);
        taken := taken || entry.id;
        spent := spent + entry.size;
    end loop;
    with gone as (delete from zirbana.intake i where i.id = any(taken) returning i.id, i.at, i.payload, i.headers)
    insert into zirbana.log (stream, position, id, at, payload, headers)
        select append.stream, head.next + row_number() over (order by g.at, g.id) - 1, g.id, g.at, g.payload, g.headers from gone g;
    get diagnostics given = row_count;
    update zirbana.head h set next = h.next + given where h.stream = append.stream;
    return given;
end $$;

create function zirbana.claim(stream text, "group" text, from_start boolean, lease interval) returns uuid language plpgsql as $$
declare
    taken uuid := uuidv7();
begin
    perform zirbana.here(claim.stream, true);
    insert into zirbana.reader (stream, "group", position)
        select claim.stream, claim."group", case when claim.from_start then coalesce((select min(l.position) from zirbana.log l where l.stream = claim.stream), h.next) else h.next end
        from zirbana.head h where h.stream = claim.stream
        on conflict do nothing;
    update zirbana.reader r set token = taken, until = clock_timestamp() + claim.lease
        where r.stream = claim.stream and r."group" = claim."group" and (r.token is null or r.until <= clock_timestamp());
    return case when found then taken end;
end $$;

create function zirbana.delivery(token uuid, "position" bigint, attempt int) returns uuid language sql immutable as $$
    select md5(concat_ws('/', delivery.token, delivery."position", delivery.attempt))::uuid
$$;

create function zirbana.held(stream text, "group" text, token uuid) returns zirbana.reader language plpgsql as $$
declare
    got zirbana.reader;
begin
    select * into got from zirbana.reader r where r.stream = held.stream and r."group" = held."group" for update;
    if (found and got.token is not distinct from held.token and got.until > clock_timestamp()) is not true then
        raise exception 'token % of group % no longer holds stream %', held.token, held."group", held.stream using errcode = 'ZW001';
    end if;
    return got;
end $$;

create function zirbana.advance(got zirbana.reader, "position" bigint, skipped bigint) returns zirbana.reader language sql as $$
    update zirbana.reader r set position = advance."position", attempt = case when advance."position" <= coalesce(r.reach, -1) then 1 else 0 end, dropped = r.dropped + advance.skipped
        where r.stream = (advance.got).stream and r."group" = (advance.got)."group"
        returning r.*
$$;

create function zirbana.completed(got zirbana.reader, want bigint, done uuid) returns zirbana.reader language plpgsql as $$
begin
    if completed.want is null or completed.want <= got.position then
        return got;
    end if;
    if (completed.done is not distinct from zirbana.delivery(got.token, completed.want - 1, case when completed.want - 1 = got.position then got.attempt else 1 end)
        and completed.want - 1 <= coalesce(got.reach, -1)) is not true then
        raise exception 'delivery % holds no entry below % of group % on stream %', completed.done, completed.want, got."group", got.stream using errcode = 'ZW001';
    end if;
    return zirbana.advance(got, completed.want, 0);
end $$;

create function zirbana.hand(stream text, "group" text, token uuid, want bigint, done uuid, "from" bigint, lease interval, size int)
    returns table ("position" bigint, id uuid, delivery uuid, attempt int, at timestamptz, headers jsonb, payload json) language plpgsql as $$
#variable_conflict use_column
declare
    got zirbana.reader := zirbana.completed(zirbana.held(hand.stream, hand."group", hand.token), hand.want, hand.done);
    low bigint := coalesce((select min(l.position) from zirbana.log l where l.stream = hand.stream and l.position >= got.position),
                           (select h.next from zirbana.head h where h.stream = hand.stream));
    gap bigint := greatest(low - got.position, 0);
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    start bigint;
    bound int;
    taken zirbana.log[];
begin
    perform set_config('synchronous_commit', 'off', true);
    if gap > 0 then
        got := zirbana.advance(got, got.position + gap, gap);
    end if;
    update zirbana.reader r set until = clock_timestamp() + hand.lease where r.stream = hand.stream and r."group" = hand."group" returning * into got;
    start := greatest(coalesce(hand."from", got.position), got.position);
    bound := case when start <= coalesce(got.reach, -1) then 1 else hand.size end;
    select coalesce(array_agg(w.entry order by (w.entry).position), '{}') into taken
        from (select l as entry, sum(pg_column_size(l.*)) over (order by l.position) as spent
              from zirbana.log l where l.stream = hand.stream and l.position >= start order by l.position limit bound) w
        where w.spent <= budget or (w.entry).position = start;
    if cardinality(taken) > 0 and taken[1].position = got.position then
        update zirbana.reader r set attempt = r.attempt + 1 where r.stream = hand.stream and r."group" = hand."group" returning * into got;
    end if;
    update zirbana.reader r set reach = greatest(coalesce(r.reach, -1), coalesce(taken[cardinality(taken)].position, -1))
        where r.stream = hand.stream and r."group" = hand."group";
    return query
    select t.position, md5(t.id::text || '/' || hand."group")::uuid,
           zirbana.delivery(got.token, t.position, case when t.position = got.position then got.attempt else 1 end),
           case when t.position = got.position then got.attempt else 1 end, t.at, t.headers::jsonb, t.payload
    from unnest(taken) t order by t.position;
end $$;

create function zirbana.renew(stream text, "group" text, token uuid, lease interval, want bigint, done uuid) returns zirbana.status language plpgsql as $$
declare
    got zirbana.reader;
begin
    got := zirbana.completed(zirbana.held(renew.stream, renew."group", renew.token), renew.want, renew.done);
    update zirbana.reader r set token = case when renew.lease > '0' then r.token end, until = case when renew.lease > '0' then clock_timestamp() + renew.lease end
        where r.stream = renew.stream and r."group" = renew."group";
    return 'applied';
exception when sqlstate 'ZW001' then
    return 'lost';
end $$;

create function zirbana.park(stream text, "group" text, token uuid, want bigint, done uuid, "position" bigint, delivery uuid, cause zirbana.cause) returns zirbana.status
    language plpgsql as $$
declare
    got zirbana.reader;
    logged zirbana.log;
begin
    got := zirbana.completed(zirbana.held(park.stream, park."group", park.token), park.want, park.done);
    if (got.position = park."position" and park.delivery is not distinct from zirbana.delivery(got.token, got.position, got.attempt)) is not true then
        raise exception 'delivery % holds no entry % of group % on stream %', park.delivery, park."position", park."group", park.stream using errcode = 'ZW001';
    end if;
    select * into logged from zirbana.log l where l.stream = park.stream and l.position = park."position";
    if logged.id is not null then
        insert into zirbana.job (id, queue, message, headers, state, attempt, visible_at, enqueued_at, finished_at)
            values (md5(logged.id::text || '/' || park."group")::uuid, park.stream, logged.payload,
                    logged.headers || jsonb_build_object('dead', park.cause, 'group', park."group", 'position', park."position"::text),
                    'dead', got.attempt, zirbana.visible(null), logged.at, clock_timestamp())
            on conflict do nothing;
    end if;
    perform zirbana.advance(got, got.position + 1, case when logged.id is null then 1 else 0 end);
    return 'applied';
exception when sqlstate 'ZW001' then
    return 'lost';
end $$;

-- --- [RETENTION]

create function zirbana.doomed() returns table (stream text, low bigint, detach text) language sql as $$
    with parts as (
        select p.stream, p.low, p.relation, h.width, h.next, h.allocation, q.retention,
               i.inhrelid is null as detached, coalesce(i.inhdetachpending, false) as pending, pg_total_relation_size(p.relation) as bytes
        from zirbana.partition p join zirbana.head h on h.stream = p.stream join zirbana.queue q on q.name = p.stream
        left join pg_inherits i on i.inhrelid = p.relation and i.inhparent = 'zirbana.log'::regclass
    ), ranked as (
        select p.*, sum(p.bytes) over (partition by p.stream order by p.low desc) as newer_bytes from parts p
    )
    select r.stream, r.low,
           case when r.detached then null
                when r.pending then format('alter table zirbana.log detach partition %s finalize', r.relation)
                else format('alter table zirbana.log detach partition %s concurrently', r.relation) end
    from ranked r
    where r.detached or r.pending
       or (r.low + r.width <= r.next
           and ((select l.at from zirbana.log l where l.stream = r.stream and l.position >= r.low and l.position < r.low + r.width order by l.position desc limit 1)
                    < clock_timestamp() - r.retention
                or r.newer_bytes > r.allocation))
    order by r.stream, r.low
$$;

create function zirbana.dropped(stream text, low bigint) returns bigint language plpgsql as $$
declare
    held zirbana.partition;
    unread bigint;
begin
    delete from zirbana.partition p where p.stream = dropped.stream and p.low = dropped.low returning * into held;
    if not found then
        raise exception 'stream % holds no log table from position %', dropped.stream, dropped.low using errcode = 'undefined_table';
    end if;
    execute format('select count(*) from %s where position >= coalesce((select min(r.position) from zirbana.reader r where r.stream = %L), 0)',
                   held.relation, dropped.stream) into unread;
    update zirbana.head h set dropped = h.dropped + unread where h.stream = dropped.stream;
    execute format('drop table %s', held.relation);
    return unread;
end $$;

create function zirbana.sweep(out jobs int, out events int, out outbox int, out log int) language plpgsql as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    spent bigint := 0;
    finished uuid[] := '{}';
    sends uuid[] := '{}';
    queues text[] := '{}';
    names text[] := '{}';
    cleared text[];
    positions bigint[];
    ended record;
    acked record;
    emission record;
    logged record;
    entry record;
    reach bigint;
    removed int;
    unread int;
begin
    for ended in select j.id, pg_column_size(j.*) as size from zirbana.job j join zirbana.queue q on q.name = j.queue
                 where j.state <> 'waiting' and j.finished_at < clock_timestamp() - q.retention order by j.finished_at loop
        exit when spent > 0 and spent + ended.size > budget;
        finished := finished || ended.id;
        spent := spent + ended.size;
    end loop;
    delete from zirbana.job j where j.id = any(finished);
    get diagnostics jobs = row_count;
    spent := 0;
    for emission in select e.queue, e.name, pg_column_size(e.*) as size from zirbana.event e join zirbana.queue q on q.name = e.queue
                    where e.at < clock_timestamp() - q.retention
                      and not exists (select from zirbana.op o join zirbana.job j on j.id = o.job
                                      where j.queue = e.queue and o.kind = 'wait' and o.phase = 'pending' and o.name = e.name)
                    order by e.at loop
        exit when spent > 0 and spent + emission.size > budget;
        queues := queues || emission.queue;
        names := names || emission.name;
        spent := spent + emission.size;
    end loop;
    delete from zirbana.event e using unnest(queues, names) d (queue, name) where e.queue = d.queue and e.name = d.name;
    get diagnostics events = row_count;
    spent := 0;
    for acked in select o.id, pg_column_size(o.*) as size from zirbana.outbox o join zirbana.queue q on q.name = o.queue
                 where o.acked_at < clock_timestamp() - zirbana.horizon(q.home_window) order by o.acked_at loop
        exit when spent > 0 and spent + acked.size > budget;
        sends := sends || acked.id;
        spent := spent + acked.size;
    end loop;
    with gone as (delete from zirbana.outbox o where o.id = any(sends) returning o.queue, o.position)
    select coalesce(array_agg(g.queue), '{}'), coalesce(array_agg(g.position), '{}') into cleared, positions from gone g;
    outbox := cardinality(positions);
    update zirbana.queue q set mark = greatest(q.mark, least(d.deleted, coalesce((select min(o.position) - 1 from zirbana.outbox o where o.queue = q.name), d.deleted)))
        from (select u.queue, max(u.position) as deleted from unnest(cleared, positions) u (queue, position) group by u.queue) d where q.name = d.queue;
    log := 0;
    for logged in select h.stream, h.next, h.next / h.width * h.width as low, q.retention from zirbana.head h join zirbana.queue q on q.name = h.stream
                  where q.receiver is null order by h.stream for update of h loop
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
        log := log + removed;
    end loop;
end $$;

-- --- [COMPOSITION] ---------------------------------------------------------------------

-- --- [INDEXES]

create index job_ready on zirbana.job (queue, visible_at) where state = 'waiting';
create unique index job_key on zirbana.job (queue, key) where state = 'waiting' and key is not null;
create index job_finished on zirbana.job (finished_at) where state <> 'waiting';
create index outbox_open on zirbana.outbox (position) where acked_at is null and parked_at is null;
create index outbox_acked on zirbana.outbox (acked_at) where acked_at is not null;
create index received_origin on zirbana.received (origin, sequence);
create index op_waiting on zirbana.op (name) where kind = 'wait' and phase = 'pending';
create index event_at on zirbana.event (at);
create index intake_order on zirbana.intake (stream, at, id);

-- --- [GRANTS]

revoke execute on all functions in schema zirbana from public;

-- --- [ROWS]

insert into zirbana.self default values;
insert into zirbana.high default values;
