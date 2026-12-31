create or replace function jobs.prepare_write() returns void language sql as $$
    select set_config('synchronous_commit', 'on', true) where current_setting('synchronous_commit') = 'off';
    select set_config('tcp_keepalives_idle', '10', true), set_config('tcp_keepalives_interval', '5', true), set_config('tcp_keepalives_count', '4', true)
$$;

create or replace function jobs.take_key(queue text, key text, id uuid, reopen boolean default false) returns uuid language sql strict as $$
    delete from jobs.key_claim c where (c.queue, c.key) = (take_key.queue, take_key.key)
        and (c.expires_at <= jobs.now() or take_key.reopen and c.job = take_key.id);
    insert into jobs.key_claim (queue, key, job) values (take_key.queue, take_key.key, take_key.id)
        on conflict (queue, key) do select returning old.job
$$;

create or replace function jobs.visibility(at timestamptz, deadline timestamptz) returns timestamptz language sql as $$
    select greatest(jobs.now(), least(visibility.at, visibility.deadline))
$$;

create or replace function jobs.enqueue(named jobs.queue, id uuid, message json, headers jsonb, key text, key_retention interval, delay interval, deadline interval, sent_at timestamptz,
                                        transit interval default '0') returns uuid language plpgsql as $$
declare
    holder uuid;
begin
    if named.stream then
        insert into jobs.stream_buffer (id, stream, key, payload, headers, sent_at) values (enqueue.id, named.name, enqueue.key, enqueue.message, enqueue.headers, enqueue.sent_at)
            on conflict do nothing;
        return enqueue.id;
    end if;
    holder := jobs.take_key(named.name, enqueue.key, enqueue.id);
    if holder is not null then
        return holder;
    end if;
    insert into jobs.job (id, queue, message, headers, key, key_retention, visible_at, deadline, deadline_after, enqueued_at)
        select enqueue.id, named.name, enqueue.message, enqueue.headers, enqueue.key, enqueue.key_retention,
               jobs.visibility(sent.at + coalesce(enqueue.delay, '0'), sent.at + enqueue.deadline), sent.at + enqueue.deadline, enqueue.deadline, enqueue.sent_at
        from (select jobs.now() - enqueue.transit as at) sent
        on conflict on constraint job_pkey do nothing;
    if not found and enqueue.key is not null then
        delete from jobs.key_claim c where (c.queue, c.key, c.job) = (named.name, enqueue.key, enqueue.id);
    end if;
    return enqueue.id;
end $$;

create or replace function jobs.store(named jobs.queue, message json, key text, delay interval, headers jsonb, key_retention interval, deadline interval) returns uuid language plpgsql as $$
#variable_conflict use_column
declare
    made uuid := uuidv7();
    shortest constant interval := '1 microsecond';
    longest constant interval := '365000 days';
    refusal constant text := case
        when named.stream and coalesce(store.delay, store.deadline, store.key_retention) is not null then format('stream %s takes no delay, deadline or key retention', named.name)
        when store.delay not between interval '0' and longest then format('queue %s takes no delay of %s', named.name, store.delay)
        when store.deadline not between shortest and longest then format('queue %s takes no deadline of %s', named.name, store.deadline)
        when octet_length(store.key) > 1024 then format('a key of %s bytes is longer than the 1024 bytes %s can store', octet_length(store.key), named.name)
        when store.key_retention not between shortest and longest or store.key is null and store.key_retention is not null
            or extract(year from store.key_retention) <> 0 or extract(month from store.key_retention) <> 0
            then format('key retention for %s requires a key and a positive duration of up to 365000 days', named.name)
    end;
begin
    if refusal is not null then
        raise exception '%', refusal using errcode = 'JB003';
    end if;
    if not named.stored then
        insert into jobs.outbox (id, queue, message, headers, key, key_retention, delay, deadline, digest)
            values (made, named.name, store.message, store.headers, store.key, store.key_retention, store.delay, store.deadline,
                    jobs.digest(named.name, made, null, store.key, store.delay, store.message, store.headers, store.key_retention, store.deadline));
        perform jobs.notify_relay(named.name);
        return made;
    end if;
    perform store.message::jsonb;
    made := jobs.enqueue(named, made, store.message, store.headers, store.key, store.key_retention, store.delay, store.deadline, clock_timestamp());
    perform jobs.notify_workers(named.name);
    return made;
end $$;

create or replace function jobs.send(name text, message json, key text default null, delay interval default null, headers jsonb default '{}', key_retention interval default null,
                                     deadline interval default null) returns uuid language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
begin
    return jobs.store(jobs.authorize_send(send.name), send.message, send.key, send.delay, send.headers, send.key_retention, send.deadline);
end $$;

create or replace function jobs.send_batch(batch json) returns setof uuid language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named jobs.queue;
    sent record;
    ids uuid[];
begin
    for sent in select s.* from rows from (json_to_recordset(send_batch.batch) as (queue text, message json, key text, key_retention interval, delay interval, deadline interval, headers jsonb))
                    with ordinality s (queue, message, key, key_retention, delay, deadline, headers, turn)
                    left join jobs.queue q on q.name = s.queue order by s.queue, case when q.stored and not q.stream then s.key end, s.turn loop
        if (named.name = sent.queue) is not true then
            named := jobs.authorize_send(sent.queue);
        end if;
        ids[sent.turn] := jobs.store(named, coalesce(sent.message, 'null'), sent.key, sent.delay, sent.headers, sent.key_retention, sent.deadline);
    end loop;
    return query select unnest(ids);
end $$;

create or replace function jobs.enqueue_scheduled(queue_name text, schedule_name text, due timestamptz default null) returns table (last timestamptz, clock timestamptz)
    language plpgsql set lock_timeout = '1s' as $$
#variable_conflict use_column
declare
    named constant jobs.queue := jobs.open_queue(queue_name, false);
    observed constant timestamptz := clock_timestamp();
begin
    insert into jobs.schedule as s (queue, name, last_scheduled_at)
        select named.name, schedule_name, due from jobs.installation i where due > i.schedules_from and due <= observed + interval '1 minute'
        on conflict (queue, name) do update set last_scheduled_at = excluded.last_scheduled_at where s.last_scheduled_at < excluded.last_scheduled_at;
    perform jobs.enqueue(named, uuidv7(), to_json(to_char(due at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')), jsonb_strip_nulls(jsonb_build_object('schedule', nullif(schedule_name, ''))),
                         null, null, greatest(due - observed, '0'), null, observed) where found and not named.retired;
    perform jobs.notify_workers(queue_name) where found;
    return query select greatest((select s.last_scheduled_at from jobs.schedule s where s.queue = queue_name and s.name = schedule_name), nullif(least(i.schedules_from, observed), '-infinity')), observed
        from jobs.installation i;
end $$;

create or replace function jobs.run_schedules(runs boolean) returns boolean language sql as $$
    with changed as (update jobs.installation i set schedules_from = case when run_schedules.runs then clock_timestamp() else 'infinity' end
                     where (i.schedules_from < 'infinity') <> run_schedules.runs returning i.one)
    select exists (select from changed)
$$;

create or replace function jobs.finish(ids uuid[], outcomes jobs.job_outcome[], reasons text[], is_withdrawn boolean default false) returns uuid[] language plpgsql as $$
declare
    finished uuid[];
begin
    perform jobs.prepare_write();
    with ended as (
        update jobs.job j set outcome = e.outcome, finished_at = clock_timestamp(), has_pending_effects = exists (select from jobs.pending_effects(j.id)),
                              failure = case when is_withdrawn then j.failure else e.reason end, settled = case when is_withdrawn then j.settled else j.delivery end, delivery = null, suspended = false
            from unnest(finish.ids, finish.outcomes, finish.reasons) e (id, outcome, reason)
            where j.id = e.id and j.id = any(finish.ids) and j.finished_at is null and jobs.hold_order(j.queue, j.stream_group, j.ordering_key)
            returning j.id, j.queue, j.stream_group, j.stream_position, j.ordering_key, j.key, j.key_retention
    ), released as (
        merge into jobs.key_claim c using (select * from ended e where e.key is not null order by e.queue, e.key) e on (c.queue, c.key, c.job) = (e.queue, e.key, e.id)
            when matched and e.key_retention is null then delete
            when matched then update set expires_at = (jobs.now() at time zone 'UTC' + e.key_retention) at time zone 'UTC'
    ), told as (
        select jobs.notify_workers(e.queue) from ended e join jobs.consumer_group g on g.stream = e.queue and g.name = e.stream_group join jobs.stream s on s.name = g.stream
            where e.ordering_key is not null or g.position - e.stream_position >= s.partition_size
    )
    select array_agg(e.id) into finished from ended e cross join (select count(*) from told) t;
    update jobs.job j set visible_at = jobs.now() where j.visible_at = 'infinity' and j.id = any(array(
        select (select n.id from jobs.job n where n.queue = e.queue and n.stream_group = e.stream_group and n.ordering_key = e.ordering_key and n.finished_at is null
                order by n.stream_position limit 1) from jobs.job e where e.id = any(finished) and e.ordering_key is not null));
    return finished;
end $$;

create or replace function jobs.grant_lease(leased jobs.job) returns jobs.lease_grant language sql stable as $$
    select leased.id, leased.delivery, leased.attempt, leased.enqueued_at, clock_timestamp() + (leased.deadline - jobs.now()),
           case when leased.deadline is not null then greatest(jobs.microseconds(leased.deadline - jobs.now()), 0) end, leased.headers::jsonb, leased.message, leased.stream_position
$$;

create or replace function jobs.lease(name text, deliveries uuid[], attempts int, lease interval, version text, group_name text default '', from_start boolean default null,
                                      at_position bigint default null, process text default null, release text default null)
    returns setof jobs.lease_grant
    language plpgsql set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off as $$
declare
    slots constant int := cardinality(lease.deliveries);
    named jobs.queue;
    consumer jobs.consumer;
    observed timestamptz;
    due uuid[];
    ended uuid[];
    causes jobs.job_outcome[];
begin
    perform pg_advisory_xact_lock(uuid_hash_extended(lease.deliveries[1], 0));
    if not pg_try_advisory_xact_lock_shared(jobs.lock_id('lease', lease.name)) then
        return;
    end if;
    named := jobs.stored_queue(lease.name, lease.from_start is not null or lease.group_name <> '');
    consumer := jobs.find_consumer(named.name, lease.group_name, lease.version, lease.process, lease.release);
    perform jobs.feed_group(named.name, lease.group_name, consumer, slots, lease.from_start, lease.at_position) where lease.from_start is not null and jobs.takes_new(consumer);
    loop
        observed := jobs.now();
        select array_agg(c.id order by c.turn) filter (where c.cause is null and jobs.fits(c.turn, c.bytes)), array_agg(c.id) filter (where c.cause is not null), array_agg(c.cause) filter (where c.cause is not null)
            into due, ended, causes
            from (select l.id, l.cause, row_number() over ordered as turn, sum(l.bytes) over ordered as bytes
                  from (select w.id, w.visible_at, case when slots > 1 then octet_length(w.message::text) end as bytes,
                               case when w.deadline <= observed then 'expired' when w.attempt >= lease.attempts then 'attempts' end::jobs.job_outcome as cause
                        from jobs.job w
                        where not named.paused and jobs.is_open(named) and w.queue = named.name and w.stream_group = lease.group_name and jobs.is_ready(w, named.visible_from, observed)
                          and (w.deadline <= observed and (w.ordering_key is null or jobs.is_next(w)) or jobs.is_available(w, consumer))
                        order by w.visible_at, w.id limit slots for update skip locked) l
                  window ordered as (partition by l.cause is null order by l.visible_at, l.id)) c;
        perform from jobs.queue q where coalesce(due, ended) is not null and q.name = named.name and jobs.is_open(q) for key share skip locked;
        if not found then
            return;
        end if;
        exit when ended is null or jobs.finish(ended, causes, null, true) is null or clock_timestamp() > statement_timestamp() + lease.lease / 2;
    end loop;
    return query
    with claimed as (
        update jobs.job j set attempt = j.attempt + 1, delivery = c.delivery, visible_at = jobs.now() + lease.lease, lease_version = lease.version, routed = false, suspended = false
        from unnest(due, lease.deliveries) with ordinality c (id, delivery, turn) where j.id = c.id and j.id = any(due) returning j as leased, c.turn
    )
    select g.* from claimed c cross join lateral jobs.grant_lease(c.leased) g order by g."position", c.turn;
end $$;

create or replace function jobs.recover_lease(name text, deliveries uuid[], lease interval, group_name text default '') returns setof jobs.lease_grant
    language sql set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off as $$
    select pg_advisory_xact_lock(uuid_hash_extended(recover_lease.deliveries[1], 0));
    with renewed as (
        update jobs.job j set visible_at = jobs.now() + recover_lease.lease
        where j.queue = recover_lease.name and j.stream_group = recover_lease.group_name and j.delivery = any(recover_lease.deliveries) returning j as leased
    )
    select g.* from renewed r cross join lateral jobs.grant_lease(r.leased) g order by g."position", array_position(recover_lease.deliveries, g.delivery)
$$;

create or replace function jobs.next_visible(name text, version text, group_name text default '', process text default null, release text default null) returns bigint
    language sql stable set plan_cache_mode = force_generic_plan set enable_seqscan = off as $$
    select jobs.microseconds(least(
        (select jobs.unread_since(g) from jobs.consumer_group g where jobs.takes_new(c) and g.stream = q.name and g.name = next_visible.group_name),
        (select w.visible_at from jobs.job w where w.queue = q.name and w.stream_group = next_visible.group_name and w.finished_at is null and w.visible_at >= q.visible_from and w.visible_at < 'infinity'
             and jobs.is_available(w, c) order by w.visible_at limit 1),
        (select min(o.ends_at) from (
            select max((l.worker).present_until) as ends_at from jobs.live_workers(q.name, next_visible.group_name) l
            where (l.worker).version <> coalesce(c.version, '') or c.is_leaving and not l.is_leaving group by (l.worker).version) o)
    ) - jobs.now())
    from jobs.queue q cross join lateral jobs.find_consumer(q.name, next_visible.group_name, next_visible.version, next_visible.process, next_visible.release) c
    where q.name = next_visible.name and not q.paused and jobs.is_open(q)
$$;

create or replace function jobs.update_deliveries(changes json, lease interval) returns setof jobs.lease_status
    language sql set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off as $$
    with asked as (
        select c.id, c.delivery, c.turn, c.change as asked, c.reason, case c.change when 'renew' then update_deliveries.lease else coalesce(c.delay, '0') end as delay,
               j.id is not null as is_held, j.id is not null and c.cause is null and c.change <> 'done' as stays,
               case when c.change = 'done' and jobs.unread_steps(j.id, j.delivery, null) then 'diverged'
                    when c.cause = 'attempts' and j.deadline <= jobs.now() then 'expired' else coalesce(c.cause, c.change) end as change
        from rows from (json_to_recordset(update_deliveries.changes) as (id uuid, delivery uuid, change text, cause text, delay interval, reason text))
                with ordinality c (id, delivery, change, cause, delay, reason, turn)
            left join lateral (select j.id, j.delivery, j.deadline from jobs.job j where j.id = c.id and j.delivery = c.delivery for update skip locked) j on true
    ), kept as (
        update jobs.job j set visible_at = case a.change when 'renew' then jobs.now() + a.delay else jobs.visibility(jobs.now() + a.delay, j.deadline) end,
                              deadline = case a.change when 'expire' then least(j.deadline, jobs.now()) else j.deadline end,
                              attempt = j.attempt - (a.change in ('release', 'expire'))::int, failure = case a.change when 'retry' then a.reason else j.failure end,
                              settled = case a.change when 'renew' then j.settled else j.delivery end, delivery = case a.change when 'renew' then j.delivery end
        from asked a where j.id = a.id and a.stays returning j.queue, j.delivery
    ), told as (
        select jobs.prepare_write(), jobs.notify_workers(k.queue) from (select distinct queue from kept where delivery is null) k
    ), finished as materialized (
        select jobs.finish(array_agg(a.id), array_agg(a.change::jobs.job_outcome), array_agg(a.reason)) as ids from asked a where a.is_held and not a.stays having count(*) > 0
    )
    select case when a.stays then 'applied'
                when a.is_held and a.id = any(f.ids) then case when a.asked = 'done' and a.change = 'diverged' then 'diverged' else 'applied' end
                when a.is_held or j.delivery = a.delivery then 'busy'
                when j.settled = a.delivery and (a.asked = 'renew' or (a.asked = 'done') = (j.outcome is not distinct from 'done')) then 'applied'
                when j.settled = a.delivery and a.asked = 'done' and j.outcome = 'diverged' then 'diverged'
                else 'lost' end::jobs.lease_status
    from asked a left join jobs.job j on j.id = case when not a.is_held then a.id end left join finished f on true cross join (select count(*) from told) t
    order by a.turn
$$;

create or replace function jobs.open_operation(id uuid, delivery uuid) returns void language plpgsql as $$
begin
    perform jobs.prepare_write() from jobs.job j where j.id = open_operation.id and j.delivery = open_operation.delivery;
    if not found then
        raise exception 'delivery % of job % no longer holds its lease', open_operation.delivery, open_operation.id using errcode = 'JB001';
    end if;
    perform set_config('idle_in_transaction_session_timeout', '0', true), set_config('transaction_timeout', '0', true);
end $$;

create or replace function jobs.complete(id uuid, delivery uuid) returns boolean language plpgsql set enable_seqscan = off as $$
declare
    is_done boolean;
begin
    perform jobs.hold_order(j.queue, j.stream_group, j.ordering_key, true) from jobs.job j where j.id = complete.id;
    select j.settled = complete.delivery and j.outcome = 'done' into is_done from jobs.job j where j.id = complete.id for update;
    if is_done then
        return false;
    end if;
    perform jobs.open_operation(complete.id, complete.delivery);
    if jobs.unread_steps(complete.id, complete.delivery, null) then
        raise exception 'job % completes before it replayed all of its recorded operations', complete.id using errcode = 'JB004';
    end if;
    perform jobs.finish(array[complete.id], '{done}', null);
    return true;
end $$;

create or replace function jobs.cancel(queue text, id uuid) returns boolean language sql as $$
    select jobs.open_queue(cancel.queue);
    select jobs.hold_order(j.queue, j.stream_group, j.ordering_key, true) from jobs.job j where j.queue = cancel.queue and j.id = cancel.id and j.finished_at is null;
    select jobs.finish(array(select j.id from jobs.job j where j.queue = cancel.queue and j.id = cancel.id and j.finished_at is null for update), '{cancelled}', null, true) is not null
$$;

create or replace function jobs.replay(queue text, id uuid, finished_at timestamptz) returns text language plpgsql as $$
declare
    named constant jobs.queue := jobs.open_queue(replay.queue);
    letter record;
begin
    perform from jobs.job j join jobs.consumer_group g on g.stream = j.queue and g.name = j.stream_group
        where j.queue = named.name and j.id = replay.id and j.finished_at = replay.finished_at for update of g;
    perform jobs.hold_order(j.queue, j.stream_group, j.ordering_key, true) from jobs.job j where j.queue = named.name and j.id = replay.id and j.finished_at = replay.finished_at;
    select j.id, j.key, j.stream_group, j.stream_position, j.ordering_key into letter from jobs.job j
        where j.queue = named.name and j.id = replay.id and j.finished_at = replay.finished_at and j.outcome >= 'failed' and jobs.is_dead_letter(j, named) for update;
    if not found then
        return 'unavailable';
    end if;
    if jobs.take_key(named.name, letter.key, letter.id, true) is not null then
        return 'key_in_use';
    end if;
    perform jobs.prepare_write();
    update jobs.job j set attempt = 0, visible_at = jobs.now(), deadline = jobs.now() + j.deadline_after, finished_at = null, outcome = null, failure = null,
                          has_pending_effects = default, dead_letter_released_at = null, settled = null where j.id = letter.id;
    update jobs.job n set visible_at = 'infinity' where n.finished_at is null and n.delivery is null and n.id = (
        select f.id from jobs.job f where f.queue = named.name and f.stream_group = letter.stream_group and f.ordering_key = letter.ordering_key and f.finished_at is null
            and f.stream_position > letter.stream_position order by f.stream_position limit 1);
    update jobs.consumer_group g set unfinished_from = letter.stream_position
        where g.stream = named.name and g.name = letter.stream_group and g.unfinished_from > letter.stream_position;
    perform jobs.notify_workers(named.name);
    return 'queued';
end $$;

create or replace function jobs.status(queue text, id uuid) returns json language sql stable as $$
    select (select case when j.finished_at is null then json_build_object('pending', json_build_object('leased', jobs.is_leased(j, jobs.now())))
                        else json_build_object(case j.outcome when 'done' then 'completed' when 'cancelled' then 'cancelled' else 'failed' end,
                                               json_build_object('at', j.finished_at, 'cause', j.outcome, 'failure', j.failure)) end
            from jobs.job j where j.queue = q.name and j.id = status.id
                and (j.dead_letter_released_at is null or jobs.is_dead_letter(j, q)))
    from jobs.stored_queue(status.queue) q
$$;

create or replace function jobs.dead_letters(queue text, most int, cause text default null, after_at timestamptz default null, after_id uuid default null,
                                                key text default null, group_name text default null) returns setof json language sql stable as $$
    select json_build_object('id', d.id, 'attempt', d.attempt, 'cause', d.outcome, 'failure', d.failure, 'enqueued', d.enqueued_at, 'finished', d.finished_at, 'headers', d.headers, 'payload', d.message,
                             'key', coalesce(d.key, d.ordering_key), 'released_at', d.dead_letter_released_at,
                             'pending_effects', array(select json_build_object('key', s.step, 'name', s.name, 'parent', s.parent, 'receipt', s.receipt)
                                                      from jobs.pending_effects(d.id) s order by s.parent nulls first, s.step),
                             'stream', case when d.stream_position is not null then json_build_object('group', d.stream_group, 'position', d.stream_position) end)
    from jobs.stored_queue(dead_letters.queue) q cross join lateral (
        select j.* from jobs.job j
        where j.queue = q.name and jobs.is_dead_letter(j, q)
          and (dead_letters.after_at is null or (j.finished_at, j.id) > (dead_letters.after_at, dead_letters.after_id))
          and (dead_letters.cause is null or j.outcome::text = dead_letters.cause)
          and (dead_letters.key is null or coalesce(j.key, j.ordering_key) = dead_letters.key)
          and (dead_letters.group_name is null or j.stream_group = dead_letters.group_name)
        order by j.finished_at, j.id limit dead_letters.most
    ) d order by d.finished_at, d.id
$$;

create or replace function jobs.release_dead_batch(letters jsonb) returns bigint language sql as $$
    with released as (select * from jsonb_to_recordset(release_dead_batch.letters) l (queue text, id uuid, finished timestamptz)),
         open as (select q.name from jobs.queue q where q.name in (select r.queue from released r) and jobs.is_open(q) order by q.name for key share),
         letter as (select j.id from jobs.job j join released r on (j.queue, j.id, j.finished_at) = (r.queue, r.id, r.finished) join open o on o.name = j.queue
                    where jobs.is_dead(j) and j.dead_letter_released_at is null order by j.id for update of j),
         marked as (update jobs.job j set dead_letter_released_at = statement_timestamp() from letter l where j.id = l.id returning j.id)
    select count(*) from marked
$$;

create or replace function jobs.release_dead(queue text, id uuid, finished_at timestamptz) returns boolean language sql as $$
    select jobs.release_dead_batch(jsonb_build_array(jsonb_build_object('queue', q.name, 'id', release_dead.id, 'finished', release_dead.finished_at))) = 1 from jobs.open_queue(release_dead.queue) q
$$;

create or replace function jobs.dead_letter_events(most int, after jsonb default null) returns setof json language sql stable as $$
    select json_build_object('queue', j.queue, 'address', q.address, 'id', j.id, 'finished', j.finished_at, 'released_at', j.dead_letter_released_at,
                             'cause', j.outcome, 'failure', j.failure, 'key', coalesce(j.key, j.ordering_key), 'group', nullif(j.stream_group, ''))
    from jobs.job j join jobs.queue q on q.name = j.queue
    where q.stored and jobs.is_dead_letter(j, q)
      and (after is null or (j.queue, j.finished_at, j.id) > (after->>'queue', (after->>'finished')::timestamptz, (after->>'id')::uuid))
    order by j.queue, j.finished_at, j.id limit most
$$;

create or replace function jobs.discard_dead(queue text, id uuid, finished_at timestamptz) returns boolean language sql as $$
    with discarded as (delete from jobs.job j using jobs.open_queue(discard_dead.queue) q
        where j.queue = q.name and j.id = discard_dead.id and j.finished_at = discard_dead.finished_at and jobs.is_dead_letter(j, q) returning j.id)
    select exists (select from discarded)
$$;

create or replace function jobs.route_to_version(queue text, version text, group_name text default null) returns bigint language plpgsql as $$
declare
    changed bigint;
begin
    perform jobs.open_queue(route_to_version.queue, route_to_version.group_name is not null);
    perform pg_advisory_xact_lock(jobs.lock_id('ordering', route_to_version.queue, route_to_version.group_name)) where route_to_version.group_name is not null;
    with started as (
        select j.id from jobs.job j where j.queue = route_to_version.queue and j.stream_group = coalesce(route_to_version.group_name, '') and j.finished_at is null
            and (not j.routed or j.run_version is distinct from route_to_version.version)
            and (j.attempt > 0 or j.run_version is not null or exists (select from jobs.workflow_step s where s.job = j.id)) order by j.id for update
    )
    update jobs.job j set run_version = route_to_version.version, routed = true from started s where j.id = s.id;
    get diagnostics changed = row_count;
    perform jobs.notify_workers(route_to_version.queue) where changed > 0;
    return changed;
end $$;
