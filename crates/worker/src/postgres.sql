-- The work schema of zirbana-worker, version 1, in every PostgreSQL database of an app naming a queue or a stream and in each stream's
-- database: one job table per database holding every queue homed there, an outbox for each queue or stream homed elsewhere, the receipts and
-- high-water of admission, schedule slots, the operations, waits, and events of durable steps, and a stream's intake, head, log, and readers.
-- Functions are plpgsql and sql over tables, with `uuidv7()` and `md5()` of the core server, and no extension.
--
-- Errors: ZW001 a delivery that no longer holds its lease, ZW002 a name this database does not know, ZW003 a stream sent a key, a delay, or an
-- event, ZW004 a replay meeting a step other than its next recorded one, ZW005 a lease of a queue homed in another database.

create schema zirbana;

create table zirbana.self (
    one            boolean primary key default true check (one),
    version        int not null,
    origin         uuid not null default uuidv7(), -- this database as a source in every home's receipts
    restore_window interval not null default '0'   -- the oldest point a restore of this database accepts, the engine's to set
);
insert into zirbana.self (version) values (1);

-- Each queue and stream this database names: homed here, or a sender's outbox row; a stream homed here is this database's own log.
create table zirbana.queue (
    name        text primary key,
    home        boolean not null,
    stream      boolean not null default false,
    receiver    text,                                  -- the app whose database is the home, where this one is not
    retention   interval not null default '7 days',    -- finished and dead work, or a stream's entries, kept this long
    home_window interval not null default '0'          -- the home's restore window, which an acknowledged outbox row outlives
);

create table zirbana.job (
    id          uuid primary key,
    queue       text not null references zirbana.queue on update cascade on delete cascade,
    message     json not null,
    headers     jsonb not null default '{}',
    key         text,
    state       text not null default 'waiting' check (state in ('waiting', 'done', 'dead')),
    attempt     int not null default 0,                -- leases not ended by a suspension
    delivery    uuid,                                  -- the token of the lease that holds it
    lease_until timestamptz,
    replayed    int not null default 0,                -- operations this delivery has replayed or recorded
    visible_at  timestamptz not null,
    enqueued_at timestamptz not null,
    finished_at timestamptz
);
create index job_ready on zirbana.job (queue, visible_at) where state = 'waiting';
create unique index job_key on zirbana.job (queue, key) where state = 'waiting' and key is not null;
create index job_finished on zirbana.job (finished_at) where state <> 'waiting';

create table zirbana.outbox (
    position   bigint generated always as identity,
    id         uuid primary key,
    queue      text not null references zirbana.queue on update cascade,
    message    json not null,
    headers    jsonb not null default '{}',
    key        text,
    event      text,                                    -- the name an emission carries, none for a send
    visible_at timestamptz not null,
    sent_at    timestamptz not null default clock_timestamp(),
    digest     text not null,
    acked_at   timestamptz,
    accepted   bigint                                   -- the home's acceptance number its acknowledgment carried
);
create index outbox_open on zirbana.outbox (position) where acked_at is null;

create sequence zirbana.accepted;
create table zirbana.high (one boolean primary key default true check (one), accepted bigint not null default 0);
insert into zirbana.high default values;
create table zirbana.received (
    id          uuid primary key,
    origin      uuid not null,
    digest      text not null,
    job         uuid,
    disposition text not null check (disposition in ('job', 'merged', 'event')), -- how its first admission went
    accepted    bigint not null
);
create index received_origin on zirbana.received (origin);

create table zirbana.slot (queue text not null references zirbana.queue on update cascade on delete cascade, at timestamptz not null, primary key (queue, at));

create table zirbana.op (
    job     uuid not null references zirbana.job on delete cascade,
    ordinal int not null,
    kind    text not null check (kind in ('step', 'sleep', 'wait')),
    name    text not null,
    outcome jsonb,
    primary key (job, ordinal)
);
create table zirbana.wait (job uuid not null references zirbana.job on delete cascade, queue text not null, name text not null, deadline timestamptz not null, primary key (job, name));
create index wait_name on zirbana.wait (queue, name);
create table zirbana.event (queue text not null, name text not null, payload jsonb not null, at timestamptz not null default clock_timestamp(), primary key (queue, name));

create table zirbana.intake (id uuid primary key, stream text not null references zirbana.queue on delete cascade, payload json not null, headers jsonb not null default '{}', at timestamptz not null);
create table zirbana.head (
    stream     text primary key references zirbana.queue on delete cascade,
    number     int generated always as identity unique, -- names the stream's partitions, whatever its name holds
    next       bigint not null default 0,
    width      bigint not null default 200000,
    allocation bigint,                                 -- bytes its partitions keep, the engine's to set at apply
    dropped    bigint not null default 0               -- entries no group read when their partition went
);
create table zirbana.log (stream text not null, position bigint not null, at timestamptz not null, payload json not null, headers jsonb not null, primary key (stream, position))
    partition by range (stream, position);
create table zirbana.reader (stream text not null references zirbana.queue on delete cascade, grp text not null, position bigint not null, token uuid, until timestamptz, primary key (stream, grp));

-- Rows of the engine's, or of `install` in a program with no backend: a queue or stream homed here, its head where it is a stream.
create function zirbana.home(name text, stream boolean, retention interval) returns void language sql as $$
    insert into zirbana.queue (name, home, stream, retention) values (name, true, stream, retention)
        on conflict on constraint queue_pkey do update set home = true, stream = excluded.stream, retention = excluded.retention;
    insert into zirbana.head (stream) select name where stream on conflict do nothing;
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

-- An operation's identity: inside a handler's transaction, once `complete` or `step` named its job, the n-th send under that step is
-- md5(<job>/<step>/<n>) as a uuid, which a rerun after a rollback or a restore repeats, and a `uuidv7()` elsewhere.
create function zirbana.opid() returns uuid language plpgsql as $$
declare
    job text := nullif(current_setting('zirbana.job', true), '');
    sent int;
begin
    if job is null then
        return uuidv7();
    end if;
    sent := coalesce(nullif(current_setting('zirbana.n', true), ''), '0')::int + 1;
    perform set_config('zirbana.n', sent::text, true);
    return md5(job || '/' || current_setting('zirbana.step', true) || '/' || sent)::uuid;
end $$;

create function zirbana.key(job uuid, name text) returns uuid language sql immutable as $$ select md5(job::text || '/key:' || name)::uuid $$;

-- A job of a queue homed here, a key held by a waiting job merging into that job, whose id it returns.
create function zirbana.enqueue(made uuid, homed text, body json, carried jsonb, keyed text, visible timestamptz, sent timestamptz) returns uuid language plpgsql as $$
declare
    got uuid;
begin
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

-- `send` and `emit` run as the schema's owner, so a sender role granted the schema's usage alone sends and emits and reads no table (decision
-- 283), each name they reach written whole under a search path of the catalog alone.
create function zirbana.send(name text, message json, key text default null, delay interval default null, headers jsonb default '{}') returns uuid
    language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named zirbana.queue := zirbana.known(send.name);
    made uuid := zirbana.opid();
begin
    if named.stream and (send.key is not null or send.delay is not null) then
        raise exception 'stream % takes no key and no delay', send.name using errcode = 'ZW003';
    end if;
    if not named.home then
        insert into zirbana.outbox (id, queue, message, headers, key, visible_at, digest)
            values (made, send.name, send.message, send.headers, send.key, clock_timestamp() + coalesce(send.delay, '0'), md5(concat_ws('/', send.message, send.key, send.headers)))
            on conflict do nothing;
        return made;
    end if;
    if named.stream then
        insert into zirbana.intake (id, stream, payload, headers, at) values (made, send.name, send.message, send.headers, clock_timestamp()) on conflict do nothing;
        return made;
    end if;
    return zirbana.enqueue(made, send.name, send.message, send.headers, send.key, clock_timestamp() + coalesce(send.delay, '0'), clock_timestamp());
end $$;

-- The newest slot of a schedule at or before now, enqueued once: the slot row, the removal of that queue's slots older than a day before it,
-- and the job of its instant as an RFC 3339 UTC string where the slot row was taken, in one statement (decision 304).
create function zirbana.schedule(name text, due timestamptz) returns uuid language sql as $$
    with taken as (insert into zirbana.slot (queue, at) values (name, due) on conflict do nothing returning at),
         gone as (delete from zirbana.slot s where s.queue = name and s.at < due - interval '1 day')
    select zirbana.enqueue(uuidv7(), name, to_json(to_char(at at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')), '{}', null, clock_timestamp(), clock_timestamp()) from taken
$$;

-- A lease of the next visible job: a new delivery token and its deadline, read past every job whose read passes `attempts`, which goes to its
-- dead place with header `dead` naming `attempts` (decision 390).
create function zirbana.lease(name text, attempts int, lease interval)
    returns table (id text, delivery text, attempt int, enqueued_at timestamptz, headers jsonb, message text) language plpgsql as $$
#variable_conflict use_column
declare
    named zirbana.queue := zirbana.known(lease.name);
    got zirbana.job;
begin
    if not named.home or named.stream then
        raise exception 'queue % is homed in the database of app %', lease.name, named.receiver using errcode = 'ZW005';
    end if;
    loop
        update zirbana.job j
            set attempt = j.attempt + 1, delivery = uuidv7(), lease_until = clock_timestamp() + lease.lease, visible_at = clock_timestamp() + lease.lease, replayed = 0
            where j.id = (select w.id from zirbana.job w where w.queue = lease.name and w.state = 'waiting' and w.visible_at <= clock_timestamp()
                          order by w.visible_at limit 1 for update skip locked)
            returning j.* into got;
        if not found then
            return;
        end if;
        if got.attempt <= attempts then
            return query select got.id::text, got.delivery::text, got.attempt, got.enqueued_at, got.headers, got.message::text;
            return;
        end if;
        update zirbana.job j set state = 'dead', finished_at = clock_timestamp(), delivery = null, lease_until = null, headers = j.headers || '{"dead": "attempts"}'
            where j.id = got.id;
    end loop;
end $$;

-- The job's row, locked, unless its delivery no longer holds it before `clock_timestamp()`; it names the job and the step for the sends after it.
create function zirbana.hold(job uuid, delivery uuid, step text) returns zirbana.job language plpgsql as $$
declare
    got zirbana.job;
begin
    select * into got from zirbana.job j where j.id = hold.job for update;
    if not found or got.state <> 'waiting' or got.delivery is distinct from hold.delivery or got.lease_until <= clock_timestamp() then
        raise exception 'delivery % of job % no longer holds its lease', hold.delivery, hold.job using errcode = 'ZW001';
    end if;
    perform set_config('zirbana.job', hold.job::text, true), set_config('zirbana.step', step, true), set_config('zirbana.n', '0', true);
    return got;
end $$;

create function zirbana.complete(id uuid, delivery uuid) returns void language plpgsql as $$
begin
    perform zirbana.hold(complete.id, complete.delivery, '');
    update zirbana.job j set state = 'done', finished_at = clock_timestamp(), delivery = null, lease_until = null where j.id = complete.id;
end $$;

create function zirbana.renew(id uuid, delivery uuid, lease interval) returns void language plpgsql as $$
begin
    perform zirbana.hold(renew.id, renew.delivery, '');
    update zirbana.job j set lease_until = clock_timestamp() + renew.lease, visible_at = clock_timestamp() + renew.lease where j.id = renew.id;
end $$;

-- A failure the core decided: visible again after `retry`, or in the dead place under `dead`, its cause.
create function zirbana.fail(id uuid, delivery uuid, retry interval, dead text) returns void language plpgsql as $$
begin
    perform zirbana.hold(fail.id, fail.delivery, '');
    update zirbana.job j
        set state = case when fail.dead is null then 'waiting' else 'dead' end,
            visible_at = clock_timestamp() + coalesce(fail.retry, '0'),
            finished_at = case when fail.dead is null then null else clock_timestamp() end,
            headers = case when fail.dead is null then j.headers else j.headers || jsonb_build_object('dead', fail.dead) end,
            delivery = null, lease_until = null
        where j.id = fail.id;
end $$;

-- The recorded operation this delivery meets next, none past the recorded ones, refused where its kind or name differs (decision 565).
create function zirbana.recorded(got zirbana.job, kind text, name text) returns zirbana.op language plpgsql stable as $$
declare
    found_op zirbana.op;
begin
    select * into found_op from zirbana.op o where o.job = got.id and o.ordinal = got.replayed + 1;
    if found and (found_op.kind <> recorded.kind or found_op.name <> recorded.name) then
        raise exception 'job % meets % %, where its run recorded % %', got.id, recorded.kind, recorded.name, found_op.kind, found_op.name using errcode = 'ZW004';
    end if;
    return found_op;
end $$;

-- A step's first result, kept and returned to every replay; with no result it reads the recorded one alone, none where the step is new.
create function zirbana.step(id uuid, delivery uuid, name text, result jsonb) returns jsonb language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(step.id, step.delivery, step.name);
    met zirbana.op := zirbana.recorded(got, 'step', step.name);
begin
    if met.job is null and step.result is null then
        return null;
    end if;
    if met.job is null then
        insert into zirbana.op (job, ordinal, kind, name, outcome) values (step.id, got.replayed + 1, 'step', step.name, step.result);
    end if;
    update zirbana.job j set replayed = got.replayed + 1 where j.id = step.id;
    return coalesce(met.outcome, step.result);
end $$;

-- A suspension: no delivery holds the job until `until`, and the lease it took gives back its attempt.
create function zirbana.suspend(job uuid, due timestamptz) returns void language sql as $$
    update zirbana.job j set visible_at = due, delivery = null, lease_until = null, attempt = j.attempt - 1 where j.id = suspend.job
$$;

-- A sleep keeps the deadline its first call recorded: true once it passed, else the job suspends until it; it takes a duration alone, as
-- `ctx.sleep(d)` does, so its replay meets it by its kind under the name `sleep`.
create function zirbana.sleep(id uuid, delivery uuid, duration interval) returns boolean language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(sleep.id, sleep.delivery, 'sleep');
    met zirbana.op := zirbana.recorded(got, 'sleep', 'sleep');
    due timestamptz := coalesce((met.outcome->>'until')::timestamptz, clock_timestamp() + sleep.duration);
begin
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

-- A wait on an event of its own queue: the event emitted at or before its deadline, else a timeout once the deadline passed, recorded once;
-- none while neither holds, the job suspended until the deadline. A wait and an emission of one queue and name take one lock. A wait states its
-- timeout, refused as null where it states none, since a wait with no deadline never ends.
create function zirbana.wait(id uuid, delivery uuid, name text, timeout interval) returns jsonb language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(wait.id, wait.delivery, wait.name);
    met zirbana.op := zirbana.recorded(got, 'wait', wait.name);
    deadline timestamptz;
    emitted zirbana.event;
    outcome jsonb;
begin
    if wait.timeout is null then
        raise exception 'wait % of job % states no timeout', wait.name, wait.id using errcode = 'null_value_not_allowed';
    end if;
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

-- An event of a queue homed here, its first emission per name kept, waking each run that waits on it.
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

-- An emission takes the send's path to its queue's home: an event there, else an outbox row the mover admits as one.
create function zirbana.emit(queue text, name text, payload json) returns int language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named zirbana.queue := zirbana.known(emit.queue);
begin
    if named.stream then
        raise exception 'stream % takes no event', emit.queue using errcode = 'ZW003';
    end if;
    if named.home then
        return zirbana.emitted(emit.queue, emit.name, emit.payload::jsonb);
    end if;
    insert into zirbana.outbox (id, queue, message, event, visible_at, digest)
        values (zirbana.opid(), emit.queue, emit.payload, emit.name, clock_timestamp(), md5(concat_ws('/', emit.payload, emit.name)));
    return 0;
end $$;

-- A home's queues and streams and its high-water, which a source reads to take the rows homed there and to reopen them after a restore.
create function zirbana.homed() returns json language sql stable as $$
    select json_build_object('queues', coalesce((select json_agg(name) from zirbana.queue where home), '[]'), 'accepted', (select accepted from zirbana.high))
$$;

-- Source side of a transfer: unacknowledged rows homed where `homed` names, read with no lock held, this database's origin beside them.
create function zirbana.take(homed json, bound int) returns json language sql stable as $$
    select json_build_object('origin', (select origin from zirbana.self), 'rows', coalesce(json_agg(t order by t.position), '[]'))
    from (select position, id, queue, message, headers, key, event, visible_at, sent_at, digest from zirbana.outbox
          where acked_at is null and queue in (select json_array_elements_text(homed->'queues')) order by position limit bound) t
$$;

-- Home side: each receipt inserted first, a job, a merge, an event, or a log entry made only for an id admitted now, and the high-water raised in
-- the same transaction; an id admitted before answers `duplicate`, or `conflict` where its digest differs, with its first acceptance number.
create function zirbana.admit(taken json) returns json language plpgsql as $$
declare
    source uuid := (taken->>'origin')::uuid;
    entry json;
    numbered bigint;
    got uuid;
    holder uuid;
    said text;
    homed zirbana.queue;
    answered json[] := '{}';
begin
    for entry in select * from json_array_elements(taken->'rows') loop
        numbered := nextval('zirbana.accepted');
        insert into zirbana.received (id, origin, digest, disposition, accepted) values ((entry->>'id')::uuid, source, entry->>'digest', 'job', numbered)
            on conflict do nothing returning id into got;
        if got is null then
            select r.accepted, case when r.digest = entry->>'digest' then 'duplicate' else 'conflict' end into numbered, said from zirbana.received r where r.id = (entry->>'id')::uuid;
        else
            homed := zirbana.known(entry->>'queue');
            holder := null;
            if entry->>'event' is not null then
                perform zirbana.emitted(homed.name, entry->>'event', (entry->'message')::jsonb);
                said := 'event';
            elsif homed.stream then
                insert into zirbana.intake (id, stream, payload, headers, at) values (got, homed.name, entry->'message', (entry->'headers')::jsonb, (entry->>'sent_at')::timestamptz);
                said := 'job';
            else
                holder := zirbana.enqueue(got, homed.name, entry->'message', (entry->'headers')::jsonb, entry->>'key', (entry->>'visible_at')::timestamptz, (entry->>'sent_at')::timestamptz);
                said := case when holder = got then 'job' else 'merged' end;
            end if;
            update zirbana.received r set job = holder, disposition = said where r.id = got;
            update zirbana.high h set accepted = greatest(h.accepted, numbered);
        end if;
        answered := answered || json_build_object('id', entry->>'id', 'accepted', numbered, 'disposition', said);
    end loop;
    return array_to_json(answered);
end $$;

create function zirbana.ack(answers json) returns int language sql as $$
    with acked as (update zirbana.outbox o set acked_at = clock_timestamp(), accepted = (a->>'accepted')::bigint from json_array_elements(answers) a
                   where o.id = (a->>'id')::uuid and o.acked_at is null returning 1)
    select count(*)::int from acked
$$;

-- Receipts a home holds of one source, the ids of them that source reports settled (acknowledged earlier than its own restore window, or gone),
-- and their removal.
create function zirbana.receipts(source uuid) returns uuid[] language sql stable as $$ select coalesce(array_agg(id), '{}') from zirbana.received where origin = source $$;
create function zirbana.settled(ids uuid[]) returns uuid[] language sql stable as $$
    select coalesce(array_agg(i), '{}') from unnest(ids) i
    where not exists (select from zirbana.outbox o where o.id = i and (o.acked_at is null or o.acked_at >= clock_timestamp() - (select restore_window from zirbana.self)))
$$;
create function zirbana.retire(ids uuid[]) returns int language sql as $$
    with gone as (delete from zirbana.received where id = any(ids) returning 1) select count(*)::int from gone
$$;

-- After a home's restore, each source's reopening of the rows it acknowledged with an acceptance number past the restored high-water.
create function zirbana.reopen(homed json) returns int language sql as $$
    with reopened as (update zirbana.outbox o set acked_at = null, accepted = null
                      where o.queue in (select json_array_elements_text(homed->'queues')) and o.accepted > (homed->>'accepted')::bigint returning 1)
    select count(*)::int from reopened
$$;

-- A stream homed here: entries of its intake given positions under its head row's lock, its partitions attached ahead of the head.
create function zirbana.ahead(stream text) returns void language plpgsql as $$
declare
    head zirbana.head;
    low bigint;
    part text;
begin
    select * into head from zirbana.head h where h.stream = ahead.stream;
    for i in 0..2 loop
        low := (head.next / head.width + i) * head.width;
        part := format('log_%s_%s', head.number, low / head.width);
        if to_regclass('zirbana.' || part) is null then
            execute format('create table zirbana.%I (like zirbana.log including defaults including constraints)', part);
            execute format('alter table zirbana.log attach partition zirbana.%I for values from (%L, %s) to (%L, %s)', part, ahead.stream, low, ahead.stream, low + head.width);
        end if;
    end loop;
end $$;

create function zirbana.moved(stream text, bound int) returns int language plpgsql as $$
declare
    head zirbana.head;
    given int;
begin
    select * into head from zirbana.head h where h.stream = moved.stream for update;
    with taken as (delete from zirbana.intake i where i.id in (select t.id from zirbana.intake t where t.stream = moved.stream order by t.at, t.id limit bound for update skip locked)
                   returning i.id, i.at, i.payload, i.headers),
         ordered as (select t.at, t.payload, t.headers, row_number() over (order by t.at, t.id) - 1 as offset_ from taken t)
    insert into zirbana.log (stream, position, at, payload, headers) select moved.stream, head.next + o.offset_, o.at, o.payload, o.headers from ordered o;
    get diagnostics given = row_count;
    update zirbana.head h set next = h.next + given where h.stream = moved.stream;
    return given;
end $$;

-- Partitions to drop, oldest first: each whose newest entry passes its stream's retention, then the oldest while the stream's partitions pass its
-- allocation, never the one its head writes into; each as the statement that detaches it.
create function zirbana.doomed() returns table (stream text, part text, detach text) language sql stable as $$
    with parts as (
        select h.stream, c.relname::text as part, (regexp_match(c.relname, '_(\d+)$'))[1]::bigint * h.width as low, h.width, h.next, h.allocation, q.retention,
               pg_total_relation_size(c.oid) as bytes
        from zirbana.head h join zirbana.queue q on q.name = h.stream
        join pg_inherits i on i.inhparent = 'zirbana.log'::regclass join pg_class c on c.oid = i.inhrelid
        where c.relname::text like 'log\_' || h.number || '\_%'
    ), ranked as (
        select p.*, sum(bytes) over (partition by stream order by low desc) as newer_bytes from parts p
    )
    select r.stream, r.part, format('alter table zirbana.log detach partition zirbana.%I concurrently', r.part)
    from ranked r
    where r.low + r.width <= r.next
      and ((select max(l.at) from zirbana.log l where l.stream = r.stream and l.position >= r.low and l.position < r.low + r.width) < clock_timestamp() - r.retention
           or r.newer_bytes > r.allocation)
    order by r.stream, r.low
$$;

-- A detached partition dropped, the entries of it no group of its stream read counted in the stream's `dropped`.
create function zirbana.dropped(stream text, part text) returns bigint language plpgsql as $$
declare
    unread bigint;
begin
    execute format('select count(*) from zirbana.%I where position >= coalesce((select min(position) from zirbana.reader where stream = %L), 0)', part, stream) into unread;
    update zirbana.head h set dropped = h.dropped + unread where h.stream = dropped.stream;
    execute format('drop table zirbana.%I', part);
    return unread;
end $$;

-- A group's lease of its stream: its row made at the first kept entry or at the head as `from_start` says, and a new token where none holds it.
create function zirbana.claim(stream text, grp text, from_start boolean, lease interval) returns uuid language plpgsql as $$
declare
    taken uuid := uuidv7();
begin
    perform zirbana.known(claim.stream);
    insert into zirbana.reader (stream, grp, position)
        select claim.stream, claim.grp, case when from_start then coalesce((select min(l.position) from zirbana.log l where l.stream = claim.stream), h.next) else h.next end
        from zirbana.head h where h.stream = claim.stream
        on conflict do nothing;
    update zirbana.reader r set token = taken, until = clock_timestamp() + claim.lease
        where r.stream = claim.stream and r.grp = claim.grp and (r.token is null or r.until <= clock_timestamp());
    return case when found then taken end;
end $$;

-- Entries past a group's kept position under its token, which the read renews.
create function zirbana.entries(stream text, grp text, token uuid, bound int, lease interval)
    returns table ("position" bigint, at timestamptz, headers jsonb, payload text) language plpgsql as $$
#variable_conflict use_column
declare
    held zirbana.reader;
begin
    select * into held from zirbana.reader r where r.stream = entries.stream and r.grp = entries.grp for update;
    if not found or held.token is distinct from entries.token or held.until <= clock_timestamp() then
        raise exception 'token % of group % no longer holds stream %', entries.token, entries.grp, entries.stream using errcode = 'ZW001';
    end if;
    update zirbana.reader r set until = clock_timestamp() + entries.lease where r.stream = entries.stream and r.grp = entries.grp;
    return query select l.position, l.at, l.headers, l.payload::text from zirbana.log l
        where l.stream = entries.stream and l.position >= held.position order by l.position limit bound;
end $$;

create function zirbana.advance(stream text, grp text, token uuid, past bigint) returns void language plpgsql as $$
begin
    update zirbana.reader r set position = greatest(r.position, past + 1)
        where r.stream = advance.stream and r.grp = advance.grp and r.token = advance.token and r.until > clock_timestamp();
    if not found then
        raise exception 'token % of group % no longer holds stream %', advance.token, advance.grp, advance.stream using errcode = 'ZW001';
    end if;
end $$;

-- Retention, once a minute by the mover, in batches of `bound`: finished and dead jobs past their queue's retention with their operations and
-- waits, events past it that no run waits on, and acknowledged outbox rows past the larger of both restore windows and a day.
create function zirbana.swept(bound int) returns int language plpgsql as $$
declare
    jobs int;
    events int;
    acked int;
begin
    delete from zirbana.job where id in (select j.id from zirbana.job j join zirbana.queue q on q.name = j.queue
                                         where j.state <> 'waiting' and j.finished_at < clock_timestamp() - q.retention limit bound);
    get diagnostics jobs = row_count;
    delete from zirbana.event e using zirbana.queue q
        where q.name = e.queue and e.at < clock_timestamp() - q.retention and not exists (select from zirbana.wait w where w.queue = e.queue and w.name = e.name);
    get diagnostics events = row_count;
    delete from zirbana.outbox where position in (
        select o.position from zirbana.outbox o join zirbana.queue q on q.name = o.queue
        where o.acked_at < clock_timestamp() - greatest((select restore_window from zirbana.self), q.home_window, interval '1 day') limit bound);
    get diagnostics acked = row_count;
    return jobs + events + acked;
end $$;
