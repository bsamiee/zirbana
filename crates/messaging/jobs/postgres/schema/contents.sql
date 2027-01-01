-- --- [TYPES] ---------------------------------------------------------------------------

create type jobs.content as enum (
    'unfinished', 'dead_letters', 'records', 'undelivered', 'conflicts', 'acknowledged', 'receipts', 'signals', 'keys', 'finished', 'steps', 'schedules', 'groups', 'positions'
);

create view jobs.contents (queue, kind, amount) as
    select j.queue, 'unfinished'::jobs.content, 1::bigint from jobs.job j where j.finished_at is null
    union all select j.queue, 'dead_letters', 1 from jobs.job j join jobs.queue q on q.name = j.queue where jobs.is_dead_letter(j, q)
    union all select h.stream, 'records', h.next_position - t.position from jobs.stream h join jobs.stream_start t using (stream) where h.next_position > t.position
    union all select b.stream, 'records', 1 from jobs.stream_buffer b
    union all select o.queue, 'undelivered', 1 from jobs.outbox o where o.settled_at is null
    union all select o.queue, 'conflicts', 1 from jobs.outbox o where o.refusal is not null
    union all select o.queue, 'acknowledged', 1 from jobs.outbox o where o.settled_at is not null and o.refusal is null
    union all select r.queue, 'receipts', 1 from jobs.inbox r
    union all select q.name, 'receipts', 1 from jobs.queue q where not q.stored and q.pruned_through > q.receipts_pruned_through
    union all select s.queue, 'signals', 1 from jobs.signal s
    union all select c.queue, 'keys', 1 from jobs.key_claim c where (c.expires_at <= jobs.now()) is not true
    union all select j.queue, 'finished', 1 from jobs.job j join jobs.queue q on q.name = j.queue where j.finished_at is not null and not jobs.is_unresolved(j) and not jobs.is_dead_letter(j, q)
    union all select j.queue, 'steps', 1 from jobs.workflow_step s join jobs.job j on j.id = s.job
    union all select s.queue, 'schedules', 1 from jobs.schedule s
    union all select g.stream, 'groups', 1 from jobs.consumer_group g
    union all select h.stream, 'positions', h.next_position from jobs.stream h where h.next_position > 0;

-- --- [OPERATIONS] ----------------------------------------------------------------------

create function jobs.holds_records(named jobs.queue) returns boolean stable
    return exists (select from jobs.contents c where c.queue = named.name and (not named.retired or c.kind <= 'keys'));

create function jobs.queues(wanted text default null) returns jsonb stable set enable_seqscan = off set enable_bitmapscan = off begin atomic
    select coalesce(jsonb_object_agg(q.name, json_object(
        'name': q.name, 'address': q.address, 'senders': q.senders, 'former': q.former, 'is_retired': q.retired, 'route': q.route, 'stage': json_object(q.stage::text: q.peer),
        'contents': array(
            select k.contents from (values
                ('work', 'unfinished'::jobs.content, 'records'::jobs.content), ('records', 'unfinished', case when q.retired then 'keys'::jobs.content else 'positions' end),
                ('expiring', 'signals', 'finished'), ('schedules', 'schedules', 'schedules'), ('undelivered', 'undelivered', 'undelivered')) k (contents, first, last)
            where (select true from jobs.contents c where c.queue = q.name and c.kind between k.first and k.last limit 1)),
        'retention': case when q.stored then jobs.duration(q.retention) end,
        'stream': (select json_object('partition_size': h.partition_size, 'max_bytes': h.max_bytes) from jobs.stream h where h.stream = q.name and q.stored),
        'destination': case when not q.stored then q.destination end, 'is_stream': case when not q.stored then q.stream end absent on null returning jsonb)), '{}')
    from jobs.queue q where wanted is null or q.name = wanted;
end;

create function jobs.holdings(name text) returns json stable begin atomic
    select json_objectagg(k.kind: (select coalesce(sum(c.amount), 0) from jobs.contents c where c.queue = q.name and c.kind = k.kind))
    from jobs.find_queue(holdings.name) q cross join unnest(enum_range(null::jobs.content)) k (kind);
end;

create function jobs.losses(name text, retention interval, max_bytes bigint) returns json stable begin atomic
    with changed as (
        select q, jsonb_populate_record(q, jsonb_build_object('retention', losses.retention)) as shortened from jobs.find_queue(losses.name) q
    ), finished as (
        select jobs.is_dead_letter(j, c.q) as is_dead_letter from changed c join jobs.job j on j.queue = (c.q).name and j.finished_at is not null
        where jobs.is_expired(j, c.shortened) and not jobs.is_expired(j, c.q)
    )
    select json_object(
        'finished': (select count(*) from finished f where not f.is_dead_letter), 'dead_letters': (select count(*) from finished f where f.is_dead_letter),
        'signals': (select count(*) from jobs.signal s where s.queue = (c.q).name and s.sent_at + losses.retention < jobs.now() and s.expires_at >= jobs.now()),
        'records': (select coalesce(sum(greatest(jobs.first_kept(h, losses.retention, losses.max_bytes) - jobs.first_kept(h, (c.q).retention, h.max_bytes), 0)), 0)
                    from jobs.stream h where h.stream = (c.q).name))
    from changed c;
end;

create function jobs.clear_queue(name text) returns void begin atomic
    delete from jobs.key_claim c where c.queue = clear_queue.name;
    delete from jobs.job j where j.queue = clear_queue.name;
    delete from jobs.signal s where s.queue = clear_queue.name;
    delete from jobs.schedule s where s.queue = clear_queue.name;
    delete from jobs.stream_buffer b where b.stream = clear_queue.name;
    delete from jobs.stream h where h.stream = clear_queue.name;
end;
