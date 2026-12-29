create or replace function jobs.prepare_write() returns void language sql as $$
    select set_config('synchronous_commit', 'on', true) where current_setting('synchronous_commit') = 'off';
    select set_config('tcp_keepalives_idle', '10', true), set_config('tcp_keepalives_interval', '5', true), set_config('tcp_keepalives_count', '4', true)
$$;

create or replace function jobs.take_key(queue text, key text, id uuid, reopen boolean default false) returns uuid language sql strict as $$
    delete from jobs.key_claim c where (c.queue, c.key) = (take_key.queue, take_key.key)
        and (c.expires_at <= clock_timestamp() or take_key.reopen and c.job = take_key.id);
    insert into jobs.key_claim (queue, key, job) values (take_key.queue, take_key.key, take_key.id)
        on conflict (queue, key) do select returning old.job
$$;

create or replace function jobs.enqueue(named jobs.queue, id uuid, message json, headers jsonb, key text, key_retention interval, delay interval, sent_at timestamptz) returns uuid
    language plpgsql as $$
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
    insert into jobs.job (id, queue, message, headers, key, key_retention, visible_at, enqueued_at)
        values (enqueue.id, named.name, enqueue.message, enqueue.headers, enqueue.key, enqueue.key_retention, jobs.now() + coalesce(enqueue.delay, '0'), enqueue.sent_at)
        on conflict on constraint job_pkey do nothing;
    if not found and enqueue.key is not null then
        delete from jobs.key_claim c where (c.queue, c.key, c.job) = (named.name, enqueue.key, enqueue.id);
    end if;
    return enqueue.id;
end $$;

create or replace function jobs.store(named jobs.queue, message json, key text, delay interval, headers jsonb, key_retention interval) returns uuid language plpgsql as $$
#variable_conflict use_column
declare
    made uuid := uuidv7();
begin
    if store.delay not between interval '0' and interval '365000 days' or named.stream and store.delay is not null then
        raise exception '% % takes no delay of %', case when named.stream then 'stream' else 'queue' end, named.name, store.delay using errcode = 'JB003';
    end if;
    if octet_length(store.key) > 1024 then
        raise exception 'a key of % bytes is longer than the 1024 bytes % can store', octet_length(store.key), named.name using errcode = 'JB003';
    end if;
    if store.key_retention is not null and (named.stream or store.key is null or store.key_retention <= interval '0' or store.key_retention > interval '365000 days'
        or extract(year from store.key_retention) <> 0 or extract(month from store.key_retention) <> 0) then
        raise exception 'key retention for % requires a queue key and a positive duration up to 365000 days', named.name using errcode = 'JB003';
    end if;
    if named.remote_app is not null then
        insert into jobs.outbox (id, queue, message, headers, key, key_retention, delay, digest)
            values (made, named.name, store.message, store.headers, store.key, store.key_retention, store.delay,
                    jobs.digest(named.name, made, null, store.key, store.delay, store.message, store.headers, store.key_retention));
        perform jobs.notify_relay(named.name);
        return made;
    end if;
    perform store.message::jsonb;
    made := jobs.enqueue(named, made, store.message, store.headers, store.key, store.key_retention, store.delay, clock_timestamp());
    perform jobs.notify_workers(named.name);
    return made;
end $$;

create or replace function jobs.send(name text, message json, key text default null, delay interval default null, headers jsonb default '{}', key_retention interval default null) returns uuid
    language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
begin
    return jobs.store(jobs.authorize_send(send.name), send.message, send.key, send.delay, send.headers, send.key_retention);
end $$;

create or replace function jobs.send_batch(names text[], messages text[], keys text[], delays interval[], headers jsonb[], key_retentions interval[] default null) returns setof uuid
    language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named jobs.queue;
    sent record;
    ids uuid[];
begin
    for sent in select s.* from unnest(send_batch.names, send_batch.messages, send_batch.keys, send_batch.delays, send_batch.headers, send_batch.key_retentions)
                    with ordinality s (name, message, key, delay, headers, key_retention, turn)
                    left join jobs.queue q on q.name = s.name order by s.name, case when q.remote_app is null and not q.stream then s.key end, s.turn loop
        if (named.name = sent.name) is not true then
            named := jobs.authorize_send(sent.name);
        end if;
        ids[sent.turn] := jobs.store(named, sent.message::json, sent.key, sent.delay, sent.headers, sent.key_retention);
    end loop;
    return query select unnest(ids);
end $$;

create or replace function jobs.enqueue_scheduled(queue_name text, schedule_name text, due timestamptz default null) returns table (last_scheduled_at timestamptz, clock timestamptz)
    language plpgsql set lock_timeout = '1s' as $$
#variable_conflict use_column
declare
    observed timestamptz := clock_timestamp();
begin
    perform jobs.require_local_queue(queue_name, false);
    insert into jobs.schedule as s (queue, name, last_scheduled_at)
        select q.name, schedule_name, due from jobs.queue q cross join jobs.installation i where q.name = queue_name and due > i.schedules_from and due <= observed + interval '1 minute' for key share of q
        on conflict (queue, name) do update set last_scheduled_at = excluded.last_scheduled_at where s.last_scheduled_at < excluded.last_scheduled_at;
    insert into jobs.job (id, queue, message, headers, visible_at, enqueued_at)
        select uuidv7(), q.name, to_json(to_char(due at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')), jsonb_strip_nulls(jsonb_build_object('schedule', nullif(schedule_name, ''))),
               jobs.now() + greatest(due - observed, '0'), observed
        from jobs.queue q where found and q.name = queue_name and not q.retired;
    perform jobs.notify_workers(queue_name) where found;
    return query select greatest((select s.last_scheduled_at from jobs.schedule s where s.queue = queue_name and s.name = schedule_name), nullif(least(i.schedules_from, observed), '-infinity')), observed
        from jobs.installation i;
end $$;

create or replace function jobs.run_schedules(runs boolean) returns boolean language sql as $$
    with changed as (update jobs.installation i set schedules_from = case when run_schedules.runs then clock_timestamp() else 'infinity' end
                     where (i.schedules_from < 'infinity') <> run_schedules.runs returning i.one)
    select exists (select from changed)
$$;

create or replace function jobs.finish(ids uuid[], outcomes jobs.job_outcome[], reasons text[], is_withdrawn boolean default false) returns bigint language plpgsql as $$
declare
    ended bigint;
    ordered bigint;
begin
    perform jobs.prepare_write();
    with ended as (
        update jobs.job j set outcome = e.outcome, finished_at = clock_timestamp(), has_pending_effects = exists (select from jobs.pending_effects(j.id)),
                              failure = case when is_withdrawn then j.failure else e.reason end, settled = case when is_withdrawn then j.settled else j.delivery end, delivery = null
            from unnest(finish.ids, finish.outcomes, finish.reasons) e (id, outcome, reason)
            where j.id = e.id and j.id = any(finish.ids) and j.finished_at is null
              and (j.ordering_key is null or pg_advisory_xact_lock(jobs.ordering_lock(j.queue, j.stream_group, j.ordering_key)) is not null)
            returning j.id, j.queue, j.stream_group, j.stream_position, j.ordering_key, j.key, j.key_retention, j.finished_at
    ), released as (
        merge into jobs.key_claim c using ended e on (c.queue, c.key, c.job) = (e.queue, e.key, e.id)
            when matched and e.key_retention is null then delete
            when matched then update set expires_at = (e.finished_at at time zone 'UTC' + e.key_retention) at time zone 'UTC'
    ), told as (
        select jobs.notify_workers(e.queue) from ended e join jobs.consumer_group g on g.stream = e.queue and g.name = e.stream_group join jobs.stream s on s.name = g.stream
            where e.ordering_key is not null or g.position - e.stream_position >= s.partition_size
    )
    select count(*), count(e.ordering_key) into ended, ordered from ended e cross join (select count(*) from told) t;
    update jobs.job j set visible_at = jobs.now() where ordered > 0 and j.visible_at = 'infinity' and j.id = any(array(
        select (select n.id from jobs.job n where n.queue = e.queue and n.stream_group = e.stream_group and n.ordering_key = e.ordering_key and n.finished_at is null
                order by n.stream_position limit 1) from jobs.job e where e.id = any(finish.ids) and e.ordering_key is not null));
    return ended;
end $$;

create or replace function jobs.keep_present(queue text, group_name text, version text, lease interval) returns void language sql strict as $$
    insert into jobs.worker_version as v (queue, stream_group, version, first_leased_at, present_until)
        select keep_present.queue, keep_present.group_name, keep_present.version, clock.at, clock.at + keep_present.lease from (select jobs.now() as at) clock
        where not exists (select from jobs.worker_version p
                          where p.queue = keep_present.queue and p.stream_group = keep_present.group_name and p.version = keep_present.version and p.present_until > clock.at + keep_present.lease / 2)
        on conflict (queue, stream_group, version) do update set present_until = greatest(v.present_until, excluded.present_until)
$$;

create or replace function jobs.lease(name text, deliveries uuid[], attempts int, lease interval, version text, group_name text default '', from_start boolean default null,
                                      at_position bigint default null)
    returns table (id uuid, delivery uuid, attempt int, enqueued timestamptz, headers jsonb, payload json, "position" bigint)
    language plpgsql set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off as $$
#variable_conflict use_column
declare
    named jobs.queue := jobs.require_local_queue(lease.name, lease.from_start is not null or lease.group_name <> '');
    observed timestamptz;
    due uuid[];
    exhausted uuid[];
    missing int;
    is_newest boolean;
begin
    perform pg_advisory_xact_lock(uuid_hash_extended(lease.deliveries[1], 0));
    perform jobs.keep_present(named.name, lease.group_name, lease.version, lease.lease);
    is_newest := jobs.preferred_version(named.name, lease.group_name) is not distinct from lease.version;
    lease.from_start := case when is_newest then lease.from_start end;
    loop
        observed := jobs.now();
        select array_agg(c.id order by c.turn) filter (where not c.is_exhausted and (c.turn = 1 or c.bytes <= pg_size_bytes(current_setting('work_mem')))),
               array_agg(c.id) filter (where c.is_exhausted), cardinality(lease.deliveries) - count(*) filter (where not c.is_exhausted)
            into due, exhausted, missing
            from (select l.id, l.is_exhausted, row_number() over ordered as turn, sum(l.bytes) over ordered as bytes
                  from (select w.id, w.visible_at, w.attempt >= lease.attempts as is_exhausted, case when cardinality(lease.deliveries) > 1 then octet_length(w.message::text) end as bytes
                        from jobs.job w
                        where not named.paused and w.queue = named.name and w.stream_group = lease.group_name and w.finished_at is null
                          and w.visible_at between named.visible_from and observed and case when coalesce(w.ordering_key, w.run_version) is null then is_newest else jobs.is_ready_for(w, lease.version) end
                        order by w.visible_at, w.id limit cardinality(lease.deliveries) for update skip locked) l
                  window ordered as (order by l.visible_at, l.id)) c;
        exit when exhausted is null and (missing = 0 or lease.from_start is null) or clock_timestamp() > statement_timestamp() + lease.lease / 2;
        perform jobs.finish(exhausted, array_fill('attempts'::jobs.job_outcome, array[cardinality(exhausted)]), null, true) where exhausted is not null;
        perform jobs.feed_group(named.name, lease.group_name, missing, lease.from_start, lease.at_position) where lease.from_start is not null;
        lease.from_start := null;
    end loop;
    return query
    with claimed as (
        update jobs.job j set attempt = j.attempt + 1, delivery = c.delivery, visible_at = observed + lease.lease, lease_version = lease.version, routed = false
        from unnest(due, lease.deliveries) with ordinality c (id, delivery, turn) where j.id = c.id and j.id = any(due) returning j.*, c.turn
    )
    select c.id, c.delivery, c.attempt, c.enqueued_at, c.headers::jsonb, c.message, c.stream_position from claimed c order by c.stream_position, c.turn;
end $$;

create or replace function jobs.recover_lease(name text, deliveries uuid[], lease interval, group_name text default '')
    returns table (id uuid, delivery uuid, attempt int, enqueued timestamptz, headers jsonb, payload json, "position" bigint)
    language sql set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off as $$
    select pg_advisory_xact_lock(uuid_hash_extended(recover_lease.deliveries[1], 0));
    with taken as (
        select w.id, clock.until
        from jobs.require_local_queue(recover_lease.name, recover_lease.group_name <> '') q cross join (select jobs.now() + recover_lease.lease as until) clock
            join jobs.job w on w.queue = q.name and w.stream_group = recover_lease.group_name and w.finished_at is null and w.visible_at between q.visible_from and clock.until
        where w.delivery = any(recover_lease.deliveries)
        order by w.visible_at desc limit cardinality(recover_lease.deliveries) for update of w
    ), renewed as (
        update jobs.job j set visible_at = t.until from taken t where j.id = t.id returning j.*
    )
    select r.id, r.delivery, r.attempt, r.enqueued_at, r.headers::jsonb, r.message, r.stream_position from renewed r
        order by r.stream_position, array_position(recover_lease.deliveries, r.delivery)
$$;

create or replace function jobs.next_visible(name text, version text, group_name text default '') returns bigint language sql set enable_seqscan = off as $$
    with worker as materialized (select jobs.preferred_version(next_visible.name, next_visible.group_name) is not distinct from next_visible.version as newest)
    select case when worker.newest and exists (select from jobs.consumer_group g where g.stream = q.name and g.name = next_visible.group_name and jobs.has_unread(g)) then 0
                else (extract(epoch from least(
                    (select w.visible_at from jobs.job w
                     where w.queue = q.name and w.stream_group = next_visible.group_name and w.finished_at is null
                       and w.visible_at >= q.visible_from and w.visible_at < 'infinity'
                       and case when coalesce(w.ordering_key, w.run_version) is null then worker.newest else jobs.is_ready_for(w, next_visible.version) end
                     order by w.visible_at limit 1),
                    (select max(v.present_until) from jobs.worker_version v where next_visible.version is null
                       and v.queue = next_visible.name and v.stream_group = next_visible.group_name and v.present_until > jobs.now())
                ) - jobs.now()) * 1000000)::bigint end
    from jobs.queue q cross join worker where q.name = next_visible.name and not q.paused
$$;

create or replace function jobs.update_deliveries(ids uuid[], deliveries uuid[], changes text[], delays interval[], reasons text[]) returns setof jobs.lease_status
    language sql set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off as $$
    select jobs.prepare_write() where update_deliveries.changes && array['retry', 'release'];
    with asked as (
        select * from unnest(update_deliveries.ids, update_deliveries.deliveries, update_deliveries.changes, update_deliveries.delays, update_deliveries.reasons)
            with ordinality a (id, delivery, change, delay, reason, turn)
    ), held as (
        select j.id, a.turn, a.delay, a.reason,
               case when a.change in ('renew', 'retry', 'release') then a.change
                    when j.ordering_key is not null and not pg_try_advisory_xact_lock(jobs.ordering_lock(j.queue, j.stream_group, j.ordering_key)) then 'busy'
                    when a.change = 'done' and jobs.unread_steps(j.id, j.delivery, null) then 'diverged'
                    else a.change end as change
        from jobs.job j join asked a on a.id = j.id and a.delivery = j.delivery for update of j skip locked
    ), kept as (
        update jobs.job j set visible_at = jobs.now() + coalesce(h.delay, '0'), attempt = j.attempt - (h.change = 'release')::int,
                              failure = case h.change when 'retry' then h.reason else j.failure end,
                              settled = case h.change when 'renew' then j.settled else j.delivery end, delivery = case h.change when 'renew' then j.delivery end
        from held h where j.id = h.id and h.change in ('renew', 'retry', 'release') returning j.queue, j.stream_group, j.delivery, j.lease_version, h.delay
    ), told as (
        select case when k.is_leased then jobs.keep_present(k.queue, k.stream_group, k.lease_version, k.delay) else jobs.notify_workers(k.queue) end
        from (select queue, stream_group, delivery is not null as is_leased, lease_version, max(delay) as delay from kept group by 1, 2, 3, 4) k
    ), ended as (
        select jobs.finish(array_agg(h.id), array_agg(h.change::jobs.job_outcome), array_agg(h.reason)) from held h where h.change not in ('renew', 'retry', 'release', 'busy') having count(*) > 0
    )
    select case when h.change = a.change or j.settled = a.delivery and (a.change = 'renew' or (a.change = 'done') = (j.outcome is not distinct from 'done')) then 'applied'
                when h.change = 'diverged' or j.settled = a.delivery and a.change = 'done' and j.outcome = 'diverged' then 'diverged'
                when j.delivery = a.delivery then 'busy' else 'lost' end::jobs.lease_status
    from asked a left join held h on h.turn = a.turn left join jobs.job j on j.id = a.id
        cross join (select count(*) from told) t cross join (select count(*) from ended) e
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
    select pg_advisory_xact_lock(jobs.ordering_lock(j.queue, j.stream_group, j.ordering_key)) from jobs.job j
        where j.queue = cancel.queue and j.id = cancel.id and j.finished_at is null and j.ordering_key is not null and j.visible_at = 'infinity';
    select coalesce((select jobs.finish(array[held.id], '{cancelled}', null, true) > 0
                     from (select j.id from jobs.job j where j.queue = cancel.queue and j.id = cancel.id and j.finished_at is null for update) held), false)
        from jobs.require_local_queue(cancel.queue, null)
$$;

create or replace function jobs.replay(queue text, id uuid, finished_at timestamptz) returns text language plpgsql as $$
declare
    held record;
begin
    perform jobs.require_local_queue(replay.queue, null);
    perform from jobs.job j join jobs.consumer_group g on g.stream = j.queue and g.name = j.stream_group
        where j.queue = replay.queue and j.id = replay.id and j.finished_at = replay.finished_at for update of g;
    select j.queue, j.id, j.key, j.stream_group, j.stream_position, j.ordering_key into held from jobs.job j join jobs.queue q on q.name = j.queue
        where j.queue = replay.queue and j.id = replay.id and j.finished_at = replay.finished_at and j.outcome >= 'failed' and jobs.is_dead_letter(j, q) for update of j;
    if not found then
        return 'unavailable';
    end if;
    if jobs.take_key(held.queue, held.key, held.id, true) is not null then
        return 'key_in_use';
    end if;
    perform jobs.prepare_write();
    update jobs.job j set attempt = 0, visible_at = jobs.now(), finished_at = null, outcome = null, failure = null, has_pending_effects = default, dead_letter_released_at = null, settled = null
        where j.id = held.id;
    perform pg_advisory_xact_lock(jobs.ordering_lock(held.queue, held.stream_group, held.ordering_key)) where held.ordering_key is not null;
    update jobs.job n set visible_at = 'infinity' where n.finished_at is null and n.delivery is null and n.id = (
        select f.id from jobs.job f where f.queue = held.queue and f.stream_group = held.stream_group and f.ordering_key = held.ordering_key and f.finished_at is null
            and f.stream_position > held.stream_position order by f.stream_position limit 1);
    update jobs.consumer_group g set unfinished_from = held.stream_position
        where g.stream = held.queue and g.name = held.stream_group and g.unfinished_from > held.stream_position;
    perform jobs.notify_workers(held.queue);
    return 'queued';
end $$;

create or replace function jobs.status(queue text, id uuid) returns json language sql stable as $$
    select (select case when j.finished_at is null then json_build_object('pending', json_build_object('leased', j.delivery is not null and j.visible_at > jobs.now()))
                        else json_build_object(case j.outcome when 'done' then 'completed' when 'cancelled' then 'cancelled' else 'failed' end,
                                               json_build_object('at', j.finished_at, 'cause', j.outcome, 'failure', j.failure)) end
            from jobs.job j where j.queue = q.name and j.id = status.id
                and (j.dead_letter_released_at is null or jobs.is_dead_letter(j, q)))
    from jobs.require_local_queue(status.queue, null) q
$$;

create or replace function jobs.dead_letters(queue text, most int, cause text default null, after_at timestamptz default null, after_id uuid default null,
                                                key text default null, group_name text default null) returns setof json language sql stable as $$
    select json_build_object('id', d.id, 'attempt', greatest(d.attempt, 1), 'cause', d.outcome, 'failure', d.failure, 'enqueued', d.enqueued_at, 'finished', d.finished_at, 'headers', d.headers, 'payload', d.message,
                             'key', coalesce(d.key, d.ordering_key), 'released_at', d.dead_letter_released_at,
                             'pending_effects', array(select json_build_object('key', s.step, 'name', s.name, 'parent', s.parent, 'receipt', s.receipt)
                                                      from jobs.pending_effects(d.id) s order by s.parent nulls first, s.step),
                             'stream', case when d.stream_position is not null then json_build_object('group', d.stream_group, 'position', d.stream_position) end)
    from jobs.require_local_queue(dead_letters.queue, null) q cross join lateral (
        select j.* from jobs.job j
        where j.queue = q.name and jobs.is_dead_letter(j, q)
          and (dead_letters.after_at is null or (j.finished_at, j.id) > (dead_letters.after_at, dead_letters.after_id))
          and (dead_letters.cause is null or j.outcome::text = dead_letters.cause)
          and (dead_letters.key is null or coalesce(j.key, j.ordering_key) = dead_letters.key)
          and (dead_letters.group_name is null or j.stream_group = dead_letters.group_name)
        order by j.finished_at, j.id limit dead_letters.most
    ) d order by d.finished_at, d.id
$$;

create or replace function jobs.release_dead_batch(queues text[], ids uuid[], finished timestamptz[]) returns bigint language sql as $$
    with released as (update jobs.job j set dead_letter_released_at = statement_timestamp()
        from unnest(queues, ids, finished) e(queue, id, finished_at)
        where (j.queue, j.id, j.finished_at) = (e.queue, e.id, e.finished_at)
          and (j.has_pending_effects or j.outcome >= 'failed')
          and j.dead_letter_released_at is null returning j.id)
    select count(*) from released
$$;

create or replace function jobs.release_dead(queue text, id uuid, finished_at timestamptz) returns boolean language sql as $$
    select jobs.release_dead_batch(array[q.name], array[release_dead.id], array[release_dead.finished_at]) = 1 from jobs.require_local_queue(release_dead.queue, null) q
$$;

create or replace function jobs.dead_letter_events(most int, after_queue text, after_at timestamptz, after_id uuid) returns setof json language sql stable as $$
    select json_build_object('queue', j.queue, 'address', q.address, 'id', j.id, 'finished', j.finished_at, 'released_at', j.dead_letter_released_at,
                             'cause', j.outcome, 'failure', j.failure, 'key', coalesce(j.key, j.ordering_key), 'group', nullif(j.stream_group, ''))
    from jobs.job j join jobs.queue q on q.name = j.queue
    where jobs.is_dead_letter(j, q)
      and (after_queue is null or (j.queue, j.finished_at, j.id) > (after_queue, after_at, after_id))
    order by j.queue, j.finished_at, j.id limit most
$$;

create or replace function jobs.discard_dead(queue text, id uuid, finished_at timestamptz) returns boolean language sql as $$
    with discarded as (delete from jobs.job j using jobs.require_local_queue(discard_dead.queue, null) q
        where j.queue = q.name and j.id = discard_dead.id and j.finished_at = discard_dead.finished_at and jobs.is_dead_letter(j, q) returning j.id)
    select exists (select from discarded)
$$;

create or replace function jobs.route_to_version(queue text, version text, group_name text default null) returns bigint language plpgsql as $$
declare
    changed bigint;
begin
    perform jobs.require_local_queue(route_to_version.queue, route_to_version.group_name is not null);
    update jobs.job j set run_version = route_to_version.version, routed = true
      where j.queue = route_to_version.queue and j.stream_group = coalesce(route_to_version.group_name, '') and j.finished_at is null
        and (not j.routed or j.run_version is distinct from route_to_version.version)
        and (j.attempt > 0 or j.run_version is not null or exists (select from jobs.workflow_step s where s.job = j.id));
    get diagnostics changed = row_count;
    perform jobs.notify_workers(route_to_version.queue) where changed > 0;
    return changed;
end
$$;
