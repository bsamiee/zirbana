-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [DELIVERY]

create function jobs.deliver_signals(named jobs.queue, messages jobs.message[], at timestamptz) returns int
    set enable_seqscan = off set enable_hashjoin = off set enable_mergejoin = off begin atomic
    select pg_advisory_xact_lock(s.id) from (select jobs.lock_id('signal', named.name, m.signal) as id from unnest(messages) m where m.signal is not null order by m.signal) s;
    with delivered as (
        insert into jobs.signal (queue, name, payload, sent_at, expires_at)
            select named.name, m.signal, coalesce(m.message, 'null'), sent.at, sent.at + named.retention
            from unnest(messages) m cross join lateral (select jobs.now() - greatest(deliver_signals.at - m.sent_at, '0') as at) sent where m.signal is not null
            on conflict do nothing returning name, sent_at
    ), waiting as (
        select j.id from delivered d cross join lateral (
                select o.job from jobs.workflow_step o where o.name = d.name and o.kind = 'wait' and o.result is null and o.deadline >= d.sent_at offset 0) o join jobs.job j on j.id = o.job
            where j.queue = named.name and j.outcome is null and j.delivery is null and j.visible_at > d.sent_at order by j.id for update of j
    ), woken as (
        update jobs.job j set visible_at = jobs.now() from waiting w where j.id = w.id returning jobs.notify_workers(j.queue)
    )
    select count(*)::int from woken;
end;

create function jobs.claim_keys(queue text, messages jobs.message[]) returns jsonb
    set plan_cache_mode = force_generic_plan set enable_seqscan = off set enable_bitmapscan = off set enable_hashjoin = off set enable_mergejoin = off begin atomic
    delete from jobs.key_claim c where c.queue = claim_keys.queue and c.key = any(array(select m.key::text from unnest(messages) m)) and c.expires_at <= (select jobs.now());
    with claim as (
        insert into jobs.key_claim as c (queue, key, job)
            select claim_keys.queue, m.key, m.id from unnest(messages) with ordinality m where m.key is not null and not exists (select from jobs.job j where j.id = m.id) order by m.key, m.ordinality
            on conflict (queue, key) do select returning c.key, c.job
    )
    select jsonb_object_agg(c.key, c.job) from claim c;
end;

create function jobs.enqueue(named jobs.queue, messages jobs.message[], at timestamptz) returns uuid[] language plpgsql as $$
declare
    claims constant jsonb := case when not named.stream and exists (select from unnest(messages) m where m.key is not null) then jobs.claim_keys(named.name, messages) end;
    ids uuid[];
begin
    if named.stream then
        insert into jobs.stream_buffer (id, stream, key, payload, headers, sent_at, buffered_at)
            select m.id, named.name, m.key, coalesce(m.message, 'null'), m.headers, m.sent_at, jobs.now() from unnest(messages) m on conflict do nothing;
        return array(select m.id from unnest(messages) m);
    end if;
    with clock as materialized (select jobs.now() as at), stored as (
        insert into jobs.job (id, queue, message, headers, key, key_retention, visible_at, deadline, deadline_after, enqueued_at)
            select m.id, named.name, coalesce(m.message, 'null'), m.headers, m.key, m.key_retention,
                   greatest(c.at, least(sent.at + coalesce(m.delay, interval '0'), sent.at + m.deadline)), sent.at + m.deadline, m.deadline, m.sent_at
            from clock c cross join unnest(messages) m cross join lateral (select c.at - greatest(enqueue.at - m.sent_at, '0') as at) sent
            where m.signal is null and (m.key is null or claims->>m.key = m.id::text) on conflict do nothing
    )
    select array_agg(coalesce((claims->>m.key)::uuid, m.id) order by m.ordinality) into ids from unnest(messages) with ordinality m where m.signal is null;
    return ids;
end $$;

-- --- [SENDING]

create function jobs.forward(named jobs.queue, messages jobs.message[]) returns uuid[] begin atomic
    insert into jobs.outbox (id, queue, signal, message, headers, key, key_retention, delay, deadline, sent_at)
        select m.id, named.name, m.signal, coalesce(m.message, 'null'), m.headers, m.key, m.key_retention, m.delay, m.deadline, m.sent_at
        from unnest(messages) m;
    select jobs.notify_relay(named.name);
    select array(select m.id from unnest(messages) m where m.signal is null);
end;

create function jobs.store(named jobs.queue, messages jobs.message[]) returns uuid[] language plpgsql as $$
begin
    perform jobs.refuse('JB003', case when named.stream then format('stream %s takes no delay, deadline or key retention', named.name) else 'a key retention needs a key' end)
        from unnest(messages) m where named.stream and num_nonnulls(m.delay, m.deadline, m.key_retention) > 0 or m.key is null and m.key_retention is not null;
    perform jobs.notify_workers(named.name) where named.stored;
    return case when named.stored then jobs.enqueue(named, messages, clock_timestamp()) else jobs.forward(named, messages) end;
end $$;

create function jobs.send(name text, message json, key text default null, delay interval default null, headers jsonb default '{}', key_retention interval default null,
                          deadline interval default null) returns uuid security definer set search_path = pg_catalog, pg_temp
    return (jobs.store(jobs.hold_queue(send.name, 'send'),
                       array[row(uuidv7(), send.name, null, message, headers, key, key_retention, delay, deadline, clock_timestamp())::jobs.message]))[1];

create function jobs.send_batch(batch json) returns setof uuid security definer set search_path = pg_catalog, pg_temp begin atomic
    with sent as (
        select m.queue, array_agg(m.ordinality order by m.ordinality) as turns,
               array_agg(row(uuidv7(), m.queue, null, m.message, coalesce(m.headers, '{}'), m.key, m.key_retention, m.delay, m.deadline, clock_timestamp())::jobs.message
                         order by m.ordinality) as messages
        from json_populate_recordset(null::jobs.message, batch) with ordinality m group by m.queue order by m.queue
    )
    select r.id from sent s cross join lateral unnest(jobs.store(jobs.hold_queue(s.queue, 'send'), s.messages), s.turns) r (id, turn) order by r.turn;
end;

create function jobs.signal(queue text, name text, payload json) returns int security definer set search_path = pg_catalog, pg_temp begin atomic
    select case when q.stream then jobs.refuse('JB003', format('stream %s takes no signal', q.name))::int
                when q.stored then jobs.deliver_signals(q, s.messages, clock_timestamp()) else cardinality(jobs.forward(q, s.messages)) end
    from jobs.hold_queue(signal.queue, 'send') q
        cross join lateral (select array[row(uuidv7(), q.name, signal.name, payload, '{}', null, null, null, null, clock_timestamp())::jobs.message] as messages) s;
end;

-- --- [SCHEDULES]

create function jobs.enqueue_scheduled(queue_name text, schedule_name text, due timestamptz default null) returns table (last timestamptz, clock timestamptz) set lock_timeout = '1s' begin atomic
    select jobs.hold_queue(queue_name, 'change', false);
    with passed as (
        insert into jobs.schedule as s (queue, name, last_scheduled_at)
            select queue_name, schedule_name, due from jobs.installation i where due > i.schedules_from and due <= statement_timestamp() + interval '1 minute'
            on conflict (queue, name) do update set last_scheduled_at = excluded.last_scheduled_at where s.last_scheduled_at < excluded.last_scheduled_at returning s.queue
    )
    select jobs.store(q, array[row(uuidv7(), q.name, null, to_json(to_char(due at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')),
                                   json_object('schedule': nullif(schedule_name, '') absent on null returning jsonb), null, null, greatest(due - statement_timestamp(), '0'), null,
                                   statement_timestamp())::jobs.message]) from passed p join jobs.queue q on q.name = p.queue and not q.retired;
    select greatest((select s.last_scheduled_at from jobs.schedule s where s.queue = queue_name and s.name = schedule_name), nullif(least(i.schedules_from, statement_timestamp()), '-infinity')),
           statement_timestamp() from jobs.installation i;
end;
