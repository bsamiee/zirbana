create or replace function zirbana.operation_id() returns uuid language plpgsql as $$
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

create or replace function zirbana.mark(job uuid, op int) returns void language sql as $$
    select set_config('zirbana.sent', case when current_setting('zirbana.job', true) = mark.job::text and current_setting('zirbana.op', true) = mark.op::text
                                           then current_setting('zirbana.sent', true) else '0' end, true),
           set_config('zirbana.job', mark.job::text, true), set_config('zirbana.op', mark.op::text, true)
$$;

create or replace function zirbana.key(job uuid, name text) returns uuid language sql immutable as $$
    select md5(key.job::text || '/key:' || key.name)::uuid
$$;

create or replace function zirbana.enqueue(made uuid, homed text, body json, carried jsonb, keyed text, delay interval, sent timestamptz) returns uuid language plpgsql as $$
declare
    got uuid;
    prior zirbana.job;
begin
    lock table zirbana.job in row exclusive mode;
    loop
        insert into zirbana.job (id, queue, message, headers, key, visible_at, enqueued_at) values (made, homed, body, carried, keyed, zirbana.visible(delay), sent)
            on conflict do nothing returning id into got;
        if got is not null then
            return got;
        end if;
        select * into prior from zirbana.job j where j.id = made;
        if found then
            if (prior.queue, prior.key, prior.message::jsonb, prior.headers::jsonb - 'dead')
                is distinct from (homed, keyed, body::jsonb, carried - 'dead') then
                raise exception 'job % already holds a different send', made using errcode = 'ZW004';
            end if;
            return made;
        end if;
        select j.id into got from zirbana.job j where j.queue = homed and j.key = keyed and j.state = 'waiting';
        if got is not null then
            return got;
        end if;
    end loop;
end $$;

create or replace function zirbana.send(name text, message json, key text default null, delay interval default null, headers jsonb default '{}') returns uuid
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

create or replace function zirbana.schedule(name text, due timestamptz) returns uuid language sql as $$
    with homed as (select q.name from zirbana.here(schedule.name, false) q),
         raised as (update zirbana.queue q set fired = schedule.due from homed h
                    where q.name = h.name and (q.fired is null or q.fired < schedule.due) returning q.name, q.fired)
    select zirbana.enqueue(uuidv7(), r.name, to_json(to_char(r.fired at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')), '{}', null, null, clock_timestamp())
    from raised r
$$;

create or replace function zirbana.hold(job uuid, delivery uuid) returns zirbana.job language plpgsql as $$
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

create or replace function zirbana.bury(id uuid, cause zirbana.cause) returns void language sql as $$
    update zirbana.job j set state = 'dead', finished_at = clock_timestamp(), delivery = null, lease_until = null, headers = j.headers || jsonb_build_object('dead', bury.cause)
        where j.id = bury.id
$$;

create or replace function zirbana.dead(name text, wanted int)
    returns table (id text, delivery text, attempt int, enqueued_at timestamptz, headers jsonb, message json) language sql as $$
    select j.id::text, ''::text, j.attempt, j.enqueued_at, j.headers::jsonb, j.message
    from zirbana.job j join zirbana.queue q on q.name = j.queue
    where q.name = dead.name and q.receiver is null and j.state = 'dead' and j.finished_at > clock_timestamp() - q.retention
    order by j.finished_at, j.id limit dead.wanted
$$;

create or replace function zirbana.replay(id uuid) returns text language plpgsql as $$
begin
    update zirbana.job j set state = 'waiting', attempt = 0, replayed = 0, finished_at = null,
                            visible_at = zirbana.visible(null), headers = j.headers::jsonb - 'dead'
    from zirbana.queue q
    where j.id = replay.id and q.name = j.queue and q.receiver is null and not q.stream
      and j.state = 'dead' and j.finished_at > clock_timestamp() - q.retention;
    return case when found then 'queued' else 'unavailable' end;
exception when unique_violation then
    return 'key_in_use';
end $$;

create or replace function zirbana.lease(name text, attempts int, wanted int, lease interval, version text)
    returns table (id text, delivery text, attempt int, enqueued_at timestamptz, headers jsonb, message json) language plpgsql as $$
#variable_conflict use_column
declare
    named zirbana.queue := zirbana.here(lease.name, false);
    latest boolean := lease.version is not null and not exists (
        select from zirbana.code_version c where c.queue = lease.name and c.version <> lease.version
            and c.first > coalesce((select o.first from zirbana.code_version o where o.queue = lease.name and o.version = lease.version), 'infinity'));
    owed int := lease.wanted;
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    spent bigint := 0;
    taken record;
    held uuid[] := '{}';
    seen timestamptz[] := '{}';
begin
    while owed > 0 loop
        for taken in update zirbana.job j
            set attempt = j.attempt + 1, delivery = uuidv7(), lease_until = clock_timestamp() + lease.lease, visible_at = zirbana.visible(lease.lease),
                replayed = 0, lease_version = lease.version, run_version = case when j.run_version is not null then lease.version end
            from (select ranked.id, ranked.visible_at, ranked.bytes from (
                      select eligible.*, sum(eligible.bytes) over (order by eligible.visible_at, eligible.id) as total
                      from (select w.id, w.visible_at,
                                   case when w.attempt >= lease.attempts then 0 else octet_length(w.message::text)::bigint + octet_length(w.headers::text)
                                        + 2 * octet_length(w.id::text) + pg_column_size(w.attempt) + pg_column_size(w.enqueued_at) end as bytes
                            from zirbana.job w
                            where w.queue = lease.name and w.state = 'waiting' and w.visible_at >= named.floor and w.visible_at <= clock_timestamp()
                              and (w.delivery is null or w.lease_until <= clock_timestamp())
                              and (w.run_version is null or w.run_version = lease.version or latest)
                            order by w.visible_at, w.id limit owed for update skip locked) eligible
                  ) ranked where spent + ranked.total <= budget or (spent = 0 and ranked.total = ranked.bytes)) w
            where j.id = w.id
            returning j.id, j.attempt, w.visible_at as was, w.bytes loop
            if taken.attempt <= lease.attempts then
                owed := owed - 1;
                spent := spent + taken.bytes;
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

create or replace function zirbana.renew(ids uuid[], deliveries uuid[], lease interval) returns setof zirbana.status language plpgsql as $$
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

create or replace function zirbana.settle(ids uuid[], deliveries uuid[], nexts text[], delays interval[]) returns setof zirbana.status language plpgsql as $$
begin
    lock table zirbana.job in row exclusive mode;
    return query
    with asked as (select a.id, a.delivery, a.next, a.delay, a.n from unnest(settle.ids, settle.deliveries, settle.nexts, settle.delays) with ordinality a (id, delivery, next, delay, n)),
         free as (select j.id, j.delivery, j.lease_until, j.replayed, (select count(*) from zirbana.op o where o.job = j.id) as recorded from zirbana.job j
                  join asked a on a.id = j.id and a.delivery = j.delivery for update of j skip locked),
         decided as (select distinct on (f.id, f.delivery) f.id, f.delivery, a.delay, a.next as requested,
                     case when a.next = 'done' and f.replayed < f.recorded then 'diverged' else a.next end as next
                     from free f join asked a on a.id = f.id and a.delivery = f.delivery
                     where f.lease_until > clock_timestamp() order by f.id, f.delivery, a.n),
         ended as (update zirbana.job j
                   set state = case d.next when 'done' then 'done' when 'retry' then 'waiting' else 'dead' end::zirbana.state,
                       finished_at = case when d.next = 'retry' then null else clock_timestamp() end,
                       visible_at = case when d.next = 'retry' then zirbana.visible(d.delay) else j.visible_at end,
                       headers = case when d.next in ('done', 'retry') then j.headers else j.headers || jsonb_build_object('dead', d.next) end,
                       delivery = null, lease_until = null
                   from decided d where j.id = d.id returning j.id, d.delivery, d.requested, d.delay),
         recorded as (insert into zirbana.settlement (job, delivery, next, delay)
                      select e.id, e.delivery, e.requested, e.delay from ended e
                      on conflict do nothing returning job, delivery, next, delay)
    select case when exists (
                    select from recorded r where r.job = a.id and r.delivery = a.delivery and r.next = a.next and r.delay is not distinct from a.delay
                ) or exists (
                    select from zirbana.settlement r where r.job = a.id and r.delivery = a.delivery and r.next = a.next and r.delay is not distinct from a.delay
                ) then 'applied'::zirbana.status
                when exists (select from zirbana.job j where j.id = a.id and j.delivery = a.delivery and j.lease_until > clock_timestamp())
                  and not exists (select from free f where f.id = a.id and f.delivery = a.delivery) then 'busy'
                else 'lost' end
    from asked a order by a.n;
end $$;

create or replace function zirbana.complete(id uuid, delivery uuid) returns void language plpgsql as $$
declare
    got zirbana.job := zirbana.hold(complete.id, complete.delivery);
    recorded int := (select count(*) from zirbana.op o where o.job = complete.id);
begin
    if got.replayed < recorded then
        raise exception 'job % completes having replayed % of its % recorded operations', complete.id, got.replayed, recorded using errcode = 'ZW004';
    end if;
    perform zirbana.mark(complete.id, 0);
    update zirbana.job j set state = 'done', finished_at = clock_timestamp(), delivery = null, lease_until = null where j.id = complete.id;
    insert into zirbana.settlement (job, delivery, next) values (complete.id, complete.delivery, 'done');
end $$;

create or replace function zirbana.lift() returns boolean language plpgsql as $$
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
