create or replace function jobs.detect_lost_client() returns void language sql as $$
    select set_config('tcp_keepalives_idle', '10', true), set_config('tcp_keepalives_interval', '5', true), set_config('tcp_keepalives_count', '4', true)
$$;

create or replace function jobs.store(named jobs.queue, message json, key text, delay interval, headers jsonb) returns uuid language plpgsql as $$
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
    if named.remote_app is not null then
        insert into jobs.outbox (id, queue, message, headers, key, delay, digest)
            values (made, named.name, store.message, store.headers, store.key, store.delay, jobs.digest(named.name, made, null, store.key, store.delay, store.message, store.headers));
        perform jobs.notify_relay(named.name);
        return made;
    end if;
    perform store.message::jsonb;
    if named.stream then
        insert into jobs.stream_buffer (id, stream, key, payload, headers, sent_at) values (made, named.name, store.key, store.message, store.headers, clock_timestamp());
    else
        insert into jobs.job as j (id, queue, message, headers, key, visible_at, enqueued_at)
            values (made, named.name, store.message, store.headers, store.key, jobs.now() + coalesce(store.delay, '0'), clock_timestamp())
            on conflict (queue, key) where finished_at is null and key is not null do select returning j.id into made;
    end if;
    perform jobs.notify_workers(named.name);
    return made;
end $$;

create or replace function jobs.send(name text, message json, key text default null, delay interval default null, headers jsonb default '{}') returns uuid
    language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
begin
    return jobs.store(jobs.authorize_send(send.name), send.message, send.key, send.delay, send.headers);
end $$;

create or replace function jobs.send_batch(names text[], messages text[], keys text[], delays interval[], headers jsonb[]) returns setof uuid
    language plpgsql security definer set search_path = pg_catalog, pg_temp as $$
declare
    named jobs.queue;
    sent record;
    ids uuid[];
begin
    for sent in select s.* from unnest(send_batch.names, send_batch.messages, send_batch.keys, send_batch.delays, send_batch.headers) with ordinality s (name, message, key, delay, headers, turn)
                    left join jobs.queue q on q.name = s.name order by s.name, case when q.remote_app is null and not q.stream then s.key end, s.turn loop
        if (named.name = sent.name) is not true then
            named := jobs.authorize_send(sent.name);
        end if;
        ids[sent.turn] := jobs.store(named, sent.message::json, sent.key, sent.delay, sent.headers);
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
        select q.name, schedule_name, due from jobs.queue q where q.name = queue_name and due <= observed + interval '1 minute' for key share
        on conflict (queue, name) do update set last_scheduled_at = excluded.last_scheduled_at where s.last_scheduled_at < excluded.last_scheduled_at;
    insert into jobs.job (id, queue, message, headers, visible_at, enqueued_at)
        select uuidv7(), q.name, to_json(to_char(due at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')), jsonb_strip_nulls(jsonb_build_object('schedule', nullif(schedule_name, ''))),
               jobs.now() + greatest(due - observed, '0'), observed
        from jobs.queue q where found and q.name = queue_name and not q.retired;
    perform jobs.notify_workers(queue_name) where found;
    return query select (select s.last_scheduled_at from jobs.schedule s where s.queue = queue_name and s.name = schedule_name), observed;
end $$;

create or replace function jobs.finish(ids uuid[], outcomes jobs.job_outcome[], reasons text[], is_withdrawn boolean default false) returns bigint language plpgsql as $$
declare
    ended bigint;
    positioned bigint;
begin
    with ended as (
        update jobs.job j set outcome = e.outcome, finished_at = clock_timestamp(), failure = e.reason, settled = case when is_withdrawn then j.settled else j.delivery end, delivery = null
            from unnest(finish.ids, finish.outcomes, finish.reasons) e (id, outcome, reason)
            where j.id = e.id and j.id = any(finish.ids) and j.finished_at is null
              and (j.ordering_key is null or pg_advisory_xact_lock(jobs.ordering_lock(j.queue, j.stream_group, j.ordering_key)) is not null) returning j.stream_position
    )
    select count(*), count(e.stream_position) into ended, positioned from ended e;
    if positioned > 0 then
        update jobs.job j set visible_at = jobs.now() where j.visible_at = 'infinity' and j.id = any(array(
            select (select n.id from jobs.job n where n.queue = e.queue and n.stream_group = e.stream_group and n.ordering_key = e.ordering_key and n.finished_at is null
                    order by n.stream_position limit 1) from jobs.job e where e.id = any(finish.ids) and e.ordering_key is not null));
        perform jobs.notify_workers(j.queue)
            from jobs.job j join jobs.consumer_group g on g.stream = j.queue and g.name = j.stream_group join jobs.stream s on s.name = g.stream
            where j.id = any(finish.ids) and (j.ordering_key is not null or g.position - j.stream_position >= s.partition_size);
    end if;
    return ended;
end $$;

create or replace function jobs.keep_present(queue text, version text, lease interval) returns void language sql strict as $$
    insert into jobs.worker_version as v (queue, version, first_leased_at, present_until)
        select keep_present.queue, keep_present.version, clock.at, clock.at + keep_present.lease from (select jobs.now() as at) clock
        where not exists (select from jobs.worker_version p
                          where p.queue = keep_present.queue and p.version = keep_present.version and p.present_until > clock.at + keep_present.lease / 2)
        on conflict (queue, version) do update set present_until = greatest(v.present_until, excluded.present_until)
$$;

create or replace function jobs.lease(name text, deliveries uuid[], attempts int, lease interval, version text, group_name text default '', from_start boolean default null,
                                      at_position bigint default null)
    returns table (id uuid, delivery uuid, attempt int, enqueued timestamptz, headers jsonb, payload json, "position" bigint)
    language plpgsql set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off as $$
#variable_conflict use_column
declare
    named jobs.queue := jobs.require_local_queue(lease.name, lease.group_name <> '');
    observed timestamptz;
    due uuid[];
    exhausted uuid[];
    missing int;
    is_newest boolean;
begin
    perform pg_advisory_xact_lock(uuid_hash_extended(lease.deliveries[1], 0));
    perform jobs.keep_present(named.name, lease.version, lease.lease);
    is_newest := jobs.takes_new(named.name, lease.version);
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
        perform jobs.finish(array_agg(j.id), array_agg('attempts'::jobs.job_outcome), array_agg(j.failure), true) from jobs.job j where j.id = any(exhausted) having count(*) > 0;
        perform jobs.feed_group(named.name, lease.group_name, missing, lease.from_start, lease.at_position) where lease.from_start is not null;
        lease.from_start := null;
    end loop;
    return query
    with claimed as (
        update jobs.job j set attempt = j.attempt + 1, delivery = c.delivery, visible_at = observed + lease.lease, lease_version = lease.version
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
    select case when exists (select from jobs.consumer_group g where g.stream = q.name and g.name = next_visible.group_name and jobs.has_unread(g)) then 0
                else (select (extract(epoch from w.visible_at - jobs.now()) * 1000000)::bigint from jobs.job w
                      where w.queue = q.name and w.stream_group = next_visible.group_name and w.finished_at is null
                        and w.visible_at >= q.visible_from and w.visible_at < 'infinity'
                        and case when coalesce(w.ordering_key, w.run_version) is null then (select jobs.takes_new(next_visible.name, next_visible.version)) else jobs.is_ready_for(w, next_visible.version) end
                      order by w.visible_at limit 1) end
    from jobs.queue q where q.name = next_visible.name and not q.paused
$$;

create or replace function jobs.update_deliveries(ids uuid[], deliveries uuid[], changes text[], delays interval[], reasons text[]) returns setof jobs.lease_status
    language sql set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off as $$
    with asked as (
        select * from unnest(update_deliveries.ids, update_deliveries.deliveries, update_deliveries.changes, update_deliveries.delays, update_deliveries.reasons)
            with ordinality a (id, delivery, change, delay, reason, turn)
    ), held as (
        select j.id, a.delay, a.reason,
               case when a.change in ('renew', 'retry', 'release') then a.change
                    when j.ordering_key is not null and not pg_try_advisory_xact_lock(jobs.ordering_lock(j.queue, j.stream_group, j.ordering_key)) then 'busy'
                    when a.change = 'done' and exists (select from jobs.workflow_step o where o.job = j.id and o.delivery <> j.delivery and not o.is_concurrent) then 'diverged'
                    else a.change end as change
        from jobs.job j join asked a on a.id = j.id and a.delivery = j.delivery for update of j skip locked
    ), kept as (
        update jobs.job j set visible_at = jobs.now() + coalesce(h.delay, '0'), attempt = j.attempt - (h.change = 'release')::int,
                              failure = case h.change when 'retry' then h.reason else j.failure end,
                              settled = case h.change when 'renew' then j.settled else j.delivery end, delivery = case h.change when 'renew' then j.delivery end
        from held h where j.id = h.id and h.change in ('renew', 'retry', 'release') returning j.queue, j.delivery, j.lease_version, h.delay
    ), told as (
        select case when k.is_leased then jobs.keep_present(k.queue, k.lease_version, k.delay) else jobs.notify_workers(k.queue) end
        from (select queue, delivery is not null as is_leased, lease_version, max(delay) as delay from kept group by 1, 2, 3) k
    ), ended as (
        select jobs.finish(array_agg(h.id), array_agg(h.change::jobs.job_outcome), array_agg(h.reason)) from held h where h.change not in ('renew', 'retry', 'release', 'busy') having count(*) > 0
    )
    select case when h.change = a.change or j.settled = a.delivery and (a.change = 'renew' or (a.change = 'done') = (j.outcome is not distinct from 'done')) then 'applied'
                when h.change = 'diverged' or j.settled = a.delivery and a.change = 'done' and j.outcome = 'diverged' then 'diverged'
                when j.delivery = a.delivery then 'busy' else 'lost' end::jobs.lease_status
    from asked a left join held h on h.id = a.id left join jobs.job j on j.id = a.id
        cross join (select count(*) from told) t cross join (select count(*) from ended) e
    order by a.turn
$$;

create or replace function jobs.open_operation(id uuid, delivery uuid) returns void language plpgsql as $$
begin
    perform jobs.detect_lost_client() from jobs.job j where j.id = open_operation.id and j.delivery = open_operation.delivery;
    if not found then
        raise exception 'delivery % of job % no longer holds its lease', open_operation.delivery, open_operation.id using errcode = 'JB001';
    end if;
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
    if exists (select from jobs.job j join jobs.workflow_step o on o.job = j.id and o.delivery <> j.delivery and not o.is_concurrent where j.id = complete.id) then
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

create or replace function jobs.replay(id uuid) returns text language plpgsql as $$
declare
    replayed text;
begin
    perform from jobs.job j join jobs.consumer_group g on g.stream = j.queue and g.name = j.stream_group where j.id = replay.id for update of g;
    with reopened as (
        update jobs.job j set attempt = 0, visible_at = jobs.now(), finished_at = null, outcome = null, failure = null from jobs.queue q
            where j.id = replay.id and q.name = j.queue and q.remote_app is null and j.outcome >= 'failed' and j.finished_at > statement_timestamp() - q.retention
            returning j.queue, j.stream_group, j.stream_position
    ), behind as (
        update jobs.consumer_group g set unfinished_from = r.stream_position from reopened r
            where g.stream = r.queue and g.name = r.stream_group and g.unfinished_from > r.stream_position
    )
    select r.queue into replayed from reopened r;
    perform jobs.notify_workers(replayed) where found;
    return case when replayed is null then 'unavailable' else 'queued' end;
exception when unique_violation then
    return 'key_in_use';
end $$;

create or replace function jobs.status(queue text, id uuid) returns json language sql stable as $$
    select (select case when j.finished_at is null then json_build_object('pending', json_build_object('leased', j.delivery is not null and j.visible_at > jobs.now()))
                        else json_build_object(case j.outcome when 'done' then 'completed' when 'cancelled' then 'cancelled' else 'failed' end,
                                               json_build_object('at', j.finished_at, 'cause', j.outcome, 'failure', j.failure)) end
            from jobs.job j where j.queue = status.queue and j.id = status.id)
    from jobs.require_local_queue(status.queue, null)
$$;

create or replace function jobs.dead_letters(queue text, most int, cause text default null, after_at timestamptz default null, after_id uuid default null) returns setof json language sql stable as $$
    select json_build_object('id', d.id, 'attempt', d.attempt, 'cause', d.outcome, 'failure', d.failure, 'enqueued', d.enqueued_at, 'finished', d.finished_at, 'headers', d.headers, 'payload', d.message,
                             'stream', case when d.stream_position is not null then json_build_object('group', d.stream_group, 'position', d.stream_position) end)
    from jobs.require_local_queue(dead_letters.queue, null) q cross join lateral (
        select j.* from jobs.job j
        where j.queue = q.name and j.outcome >= 'failed' and j.finished_at > statement_timestamp() - q.retention
          and (j.finished_at, j.id) > (coalesce(dead_letters.after_at, '-infinity'), dead_letters.after_id) and (dead_letters.cause is null or j.outcome::text = dead_letters.cause)
        order by j.finished_at, j.id limit dead_letters.most
    ) d order by d.finished_at, d.id
$$;

create or replace function jobs.discard_dead(queue text, id uuid) returns boolean language sql as $$
    with discarded as (delete from jobs.job j where j.queue = discard_dead.queue and j.id = discard_dead.id and j.outcome >= 'failed' returning j.id)
    select exists (select from discarded) from jobs.require_local_queue(discard_dead.queue, null)
$$;

create or replace function jobs.route_to_version(queue text, version text) returns void language sql as $$
    with routed as (update jobs.job j set run_version = route_to_version.version
                    where j.queue = route_to_version.queue and j.finished_at is null and j.run_version <> route_to_version.version)
    select jobs.notify_workers(q.name) from jobs.require_local_queue(route_to_version.queue, null) q
$$;
