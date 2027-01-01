-- --- [TYPES] ---------------------------------------------------------------------------

create type jobs.settlement as (id uuid, delivery uuid, outcome jobs.job_outcome, reason text);

-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [SETTLEMENT]

create function jobs.finish(settlements jobs.settlement[]) returns uuid[] language plpgsql as $$
declare
    finished uuid[];
begin
    perform jobs.prepare_write();
    with ended as (
        update jobs.job j set outcome = e.outcome, finished_at = clock_timestamp(), has_pending_effects = exists (select from jobs.pending_effect p where p.job = j.id),
                              failure = case when e.delivery is null then j.failure else e.reason end, settled = coalesce(e.delivery, j.settled), delivery = null, suspended = false
            from unnest(settlements) e where j.id = e.id and j.id = any(array(select id from unnest(settlements))) and j.outcome is null and jobs.hold_order(j.queue, j.stream_group, j.ordering_key)
            returning j.id, j.queue, j.stream_group, j.stream_position, j.ordering_key, j.key, j.key_retention
    ), released as (
        merge into jobs.key_claim c using (select * from ended e where e.key is not null order by e.queue, e.key) e on (c.queue, c.key, c.job) = (e.queue, e.key, e.id)
            when matched and e.key_retention is null then delete
            when matched then update set expires_at = (jobs.now() at time zone 'UTC' + e.key_retention) at time zone 'UTC'
    ), told as (
        select jobs.notify_workers(e.queue) from ended e join jobs.consumer_group g on g.stream = e.queue and g.name = e.stream_group join jobs.stream s on s.stream = g.stream
            where e.ordering_key is not null or g.position - e.stream_position >= s.partition_size
    )
    select array_agg(e.id) into finished from ended e cross join (select count(*) from told) t;
    update jobs.job j set visible_at = jobs.now() where j.visible_at = 'infinity' and j.id = any(array(
        select (select n.id from jobs.job n where n.queue = e.queue and n.stream_group = e.stream_group and n.ordering_key = e.ordering_key and n.finished_at is null
                order by n.stream_position limit 1) from jobs.job e where e.id = any(finished) and e.ordering_key is not null));
    return finished;
end $$;

create function jobs.update_deliveries(changes json, lease interval) returns setof text
    set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off begin atomic
    with clock as materialized (select jobs.now() as at), asked as (
        select c.id, c.delivery, c.turn, c.change, c.reason, coalesce(c.delay, '0') as delay, j.id is not null as is_held,
               case when (c.cause = 'attempts' or c.change = 'retry') and j.deadline <= (select at from clock) then 'expired' when c.change <> 'done' then c.cause
                    when jobs.unread_steps(j.id, j.delivery, null) then 'diverged' else 'done' end::jobs.job_outcome as outcome
        from rows from (json_to_recordset(changes) as (id uuid, delivery uuid, change text, cause text, delay interval, reason text))
                with ordinality c (id, delivery, change, cause, delay, reason, turn)
            left join lateral (select j.id, j.delivery, j.deadline from jobs.job j where j.id = c.id and j.delivery = c.delivery for update skip locked) j on true
    ), kept as (
        update jobs.job j set visible_at = case a.change when 'renew' then c.at + lease else greatest(c.at, least(c.at + a.delay, j.deadline)) end,
                              deadline = case a.change when 'expire' then least(j.deadline, c.at) else j.deadline end,
                              attempt = j.attempt - (a.change in ('release', 'expire'))::int, failure = case a.change when 'retry' then a.reason else j.failure end,
                              settled = case a.change when 'renew' then j.settled else j.delivery end, delivery = case a.change when 'renew' then j.delivery end
        from clock c cross join asked a where j.id = a.id and a.is_held and a.outcome is null returning j.queue, j.delivery
    ), told as (
        select jobs.prepare_write(), jobs.notify_workers(k.queue) from (select distinct queue from kept where delivery is null) k
    ), finished as materialized (
        select jobs.finish(array_agg(row(a.id, a.delivery, a.outcome, a.reason)::jobs.settlement)) as ids from asked a where a.is_held and a.outcome is not null having count(*) > 0
    )
    select case when a.is_held and (a.outcome is null or a.id = any(f.ids)) then case when a.change = 'done' and a.outcome = 'diverged' then 'diverged' else 'applied' end
                when a.is_held or j.delivery = a.delivery then 'busy'
                when j.settled = a.delivery and (a.change = 'renew' or (a.change = 'done') = (j.outcome is not distinct from 'done')) then 'applied'
                when j.settled = a.delivery and a.change = 'done' and j.outcome = 'diverged' then 'diverged'
                else 'lost' end
    from asked a left join jobs.job j on j.id = case when not a.is_held then a.id end left join finished f on true cross join (select count(*) from told) t
    order by a.turn;
end;

create function jobs.hold_job(id uuid) returns jobs.job language plpgsql as $$
begin
    perform jobs.hold_order(j.queue, j.stream_group, j.ordering_key, true) from jobs.job j where j.id = hold_job.id;
    return (select j from jobs.job j where j.id = hold_job.id for update);
end $$;

create function jobs.complete(id uuid, delivery uuid) returns boolean language plpgsql set enable_seqscan = off as $$
declare
    held constant jobs.job := jobs.hold_job(complete.id);
    is_repeated constant boolean := held.outcome = 'done' and held.settled = complete.delivery;
begin
    perform jobs.open_operation(complete.id, complete.delivery) where is_repeated is not true;
    perform jobs.refuse('JB004', format('job %s completes before it replayed all of its recorded operations', complete.id)) where jobs.unread_steps(held.id, held.delivery, null);
    return is_repeated is not true and jobs.finish(array[row(held.id, held.delivery, 'done', null)::jobs.settlement]) is not null;
end $$;

create function jobs.cancel(queue text, id uuid) returns boolean begin atomic
    select jobs.hold_queue(cancel.queue);
    select jobs.finish(array(select row(j.id, null, 'cancelled', null)::jobs.settlement from jobs.hold_job(cancel.id) j where j.queue = cancel.queue and j.outcome is null)) is not null;
end;

-- --- [LEASING]

create function jobs.next_visible(named jobs.queue, group_name text, consumer jobs.consumer) returns interval stable begin atomic
    select least(
        (select jobs.unread_since(g) from jobs.consumer_group g where consumer.takes_new and g.stream = named.name and g.name = group_name),
        (select w.visible_at from jobs.job w where w.queue = named.name and w.stream_group = group_name and w.finished_at is null and w.visible_at >= named.visible_from
             and w.visible_at < 'infinity' and jobs.is_available(w, consumer) order by w.visible_at limit 1),
        (select min(o.ends_at) from (select max(w.present_until) as ends_at from jobs.live_worker w where w.queue = named.name and w.stream_group = group_name
             and (w.version <> coalesce(consumer.version, '') or not consumer.takes_new and not w.is_leaving) group by w.version) o)) - jobs.now()
    where not named.paused and named.stage = 'serving';
end;

create function jobs.lease(name text, deliveries uuid[], attempts int, lease interval, version text, group_name text default '', initial_position text default null,
                           process text default null, release text default null, is_repeated boolean default false) returns json
    language plpgsql set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off as $$
#variable_conflict use_variable
declare
    slots constant int := cardinality(deliveries);
    is_free boolean;
    named jobs.queue;
    consumer jobs.consumer;
    observed timestamptz;
    due tid[];
    ended jobs.settlement[];
    grants json;
begin
    perform pg_advisory_xact_lock(uuid_hash_extended(deliveries[1], 0));
    if is_repeated then
        update jobs.job j set visible_at = (select jobs.now()) + lease where j.queue = name and j.stream_group = group_name and j.delivery = any(deliveries);
    else
        is_free := pg_try_advisory_xact_lock_shared(jobs.lock_id('lease', name));
        named := jobs.find_queue(name, 'read', initial_position is not null or group_name <> '');
        consumer := jobs.find_consumer(named.name, group_name, version, row(process, release));
        perform jobs.feed_group(named.name, group_name, consumer, slots, initial_position) where is_free and initial_position is not null and consumer.takes_new;
        while is_free and not named.paused and named.stage = 'serving' loop
            observed := jobs.now();
            select array_agg(c.ctid order by c.turn) filter (where c.cause is null and jobs.fits(c.turn, c.bytes)),
                   array_agg(row(c.id, null, c.cause, null)::jobs.settlement) filter (where c.cause is not null) into due, ended
                from (select l.ctid, l.id, l.cause, row_number() over ordered as turn, sum(l.bytes) over ordered as bytes
                      from (select w.ctid, w.id, w.visible_at, case when slots > 1 then octet_length(w.message::text) end as bytes,
                                   case when w.deadline <= observed then 'expired' when w.attempt >= attempts then 'attempts' end::jobs.job_outcome as cause
                            from jobs.job w
                            where w.queue = named.name and w.stream_group = group_name and jobs.is_ready(w, named.visible_from, observed)
                              and (w.deadline <= observed and (w.ordering_key is null or jobs.is_next(w)) or jobs.is_available(w, consumer))
                            order by w.visible_at, w.id limit slots for update skip locked) l
                      window ordered as (partition by l.cause is null order by l.visible_at, l.id)) c;
            select due, ended into due, ended from jobs.queue q where num_nonnulls(due, ended) > 0 and q.name = named.name and q.stage = 'serving' for key share skip locked;
            exit when ended is null or jobs.finish(ended) is null or clock_timestamp() > statement_timestamp() + lease / 2;
        end loop;
        update jobs.job j set attempt = j.attempt + 1, delivery = c.delivery, visible_at = (select jobs.now()) + lease, lease_version = version, routed = false, suspended = false
            from unnest(due, deliveries) c (ctid, delivery) where j.ctid = c.ctid;
    end if;
    grants := json_array(
        select json_object('envelope': json_object('id': j.id, 'delivery': j.delivery, 'attempt': j.attempt, 'enqueued': j.enqueued_at, 'deadline': clock_timestamp() + (j.deadline - c.at),
                                                   'position': j.stream_position, 'headers': j.headers, 'payload': j.message returning json),
                           'remaining': jobs.duration(greatest(j.deadline - c.at, case when j.deadline is not null then interval '0' end)))
        from (select jobs.now() as at offset 0) c cross join jobs.job j where j.queue = name and j.stream_group = group_name and j.delivery = any(deliveries)
        order by j.stream_position, j.delivery);
    return json_object('grants': grants, 'due': case when json_array_length(grants) > 0 then null when is_repeated then jobs.duration('0')
                                                     else jobs.duration(jobs.next_visible(named, group_name, consumer)) end);
end $$;

-- --- [VERSIONS]

create function jobs.route_to_version(queue text, version text, group_name text default null) returns bigint begin atomic
    select jobs.hold_queue(route_to_version.queue, 'change', group_name is not null);
    select pg_advisory_xact_lock(jobs.lock_id('ordering', route_to_version.queue, group_name)) where group_name is not null;
    with started as (
        select j.id from jobs.job j where j.queue = route_to_version.queue and j.stream_group = coalesce(group_name, '') and j.finished_at is null
            and (not j.routed or j.run_version is distinct from version) and (j.attempt > 0 or j.run_version is not null or exists (select from jobs.workflow_step s where s.job = j.id))
            order by j.id for update
    ), routed as (
        update jobs.job j set run_version = version, routed = true from started s where j.id = s.id returning jobs.notify_workers(j.queue)
    )
    select count(*) from routed;
end;
