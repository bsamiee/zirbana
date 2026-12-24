create or replace function jobs.local_queues(wanted text[] default null) returns json language sql stable as $$
    select json_build_object('queues', array(select q.name from jobs.queue q where q.remote_app is null and (local_queues.wanted is null or q.name = any(local_queues.wanted))),
                             'positions', coalesce((select json_object_agg(h.origin, h.position) from jobs.inbox_position h), '{}'))
$$;

create or replace function jobs.read_outbox(target json) returns json language plpgsql as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    source uuid := (select s.origin from jobs.installation s);
    reached bigint := coalesce((read_outbox.target->'positions'->>source::text)::bigint, 0);
    taken json[] := '{}';
    spent bigint := 0;
    sent record;
    built json;
begin
    for sent in with routes as (
                    select q.name, q.stream, row_number() over (order by q.name) - 1 as route, count(*) over () as routes
                    from jobs.queue q
                    where q.name in (select json_array_elements_text(read_outbox.target->'queues'))
                      and exists (select from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null)
                )
                select o.*, q.stream, row_number() over (partition by q.name order by o.position) as turn, (q.route + q.routes - reached % q.routes) % q.routes as rank
                from routes q cross join lateral (
                    select o.position, o.id, o.queue, o.message, o.headers, o.key, o.signal, o.delay, o.sent_at, o.digest
                    from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null order by o.position limit 1000
                ) o
                order by turn, rank loop
        built := json_build_object('id', sent.id, 'queue', sent.queue, 'stream', sent.stream, 'message', sent.message, 'headers', sent.headers::jsonb, 'key', sent.key,
                                   'signal', sent.signal, 'delay', sent.delay, 'sent_at', sent.sent_at, 'digest', encode(sent.digest, 'hex'), 'position', sent.position);
        spent := spent + octet_length(built::text) + 1;
        exit when cardinality(taken) > 0 and spent > budget;
        taken := taken || built;
    end loop;
    return json_build_object('origin', source, 'rows', array_to_json(taken));
end $$;

create or replace function jobs.accept_messages(taken json) returns json language plpgsql as $$
declare
    source uuid := (accept_messages.taken->>'origin')::uuid;
    reached bigint;
    entry record;
    destination jobs.queue;
    met jobs.inbox;
    holder uuid;
    outcome text;
    answered json[] := '{}';
begin
    lock table jobs.inbox_position in share row exclusive mode;
    insert into jobs.inbox_position as h (origin) values (source) on conflict (origin) do select for update returning h.position into reached;
    for entry in select r.id, r.queue, r.stream, coalesce(r.message, 'null') as message, r.headers, r.key, r.signal, r.delay, r.sent_at, decode(r.digest, 'hex') as digest, r.position
                 from json_to_recordset(accept_messages.taken->'rows') r (id uuid, queue text, stream boolean, message json, headers jsonb, key text, signal text, delay interval,
                                                                          sent_at timestamptz, digest text, position bigint) loop
        select * into met from jobs.inbox r where r.id = entry.id order by (r.origin = source) desc limit 1;
        if met.digest <> entry.digest then
            answered := answered || json_build_object('id', entry.id, 'position', reached, 'outcome', 'conflict');
            continue;
        elsif met.origin = source then
            update jobs.inbox r set outbox_position = entry.position where r.id = entry.id and r.origin = source and r.outbox_position < entry.position;
            answered := answered || json_build_object('id', entry.id, 'position', met.position, 'outcome', 'duplicate');
            continue;
        end if;
        holder := met.job;
        outcome := met.outcome::text;
        reached := reached + 1;
        perform from jobs.queue q where q.name = entry.queue for key share;
        destination := jobs.require_local_queue(entry.queue, entry.stream);
        if met.id is null and entry.signal is not null then
            perform jobs.deliver_signal(destination.name, entry.signal, entry.message::jsonb);
            outcome := 'signal';
        elsif met.id is null and destination.stream then
            insert into jobs.stream_buffer (id, stream, key, payload, headers, sent_at) values (entry.id, destination.name, entry.key, entry.message, entry.headers, entry.sent_at);
            perform jobs.notify_workers(destination.name);
            outcome := 'job';
        elsif met.id is null then
            holder := jobs.enqueue(entry.id, destination.name, entry.message, entry.headers, entry.key, entry.delay, entry.sent_at);
            outcome := case when holder = entry.id then 'job' else 'merged' end;
        end if;
        insert into jobs.inbox (id, origin, queue, outbox_position, digest, job, outcome, position)
            values (entry.id, source, destination.name, entry.position, entry.digest, holder, outcome::jobs.relay_outcome, reached);
        answered := answered || json_build_object('id', entry.id, 'position', reached, 'outcome', case when met.id is null then outcome else 'duplicate' end);
    end loop;
    update jobs.inbox_position h set position = reached where h.origin = source and h.position < reached;
    return array_to_json(answered);
end $$;

create or replace function jobs.acknowledge(answers json) returns table (delivered bigint, conflicts bigint) language sql as $$
    with answered as (update jobs.outbox o
                      set acknowledged_at = case when a.outcome = 'conflict' then null else clock_timestamp() end,
                          conflicted_at = case when a.outcome = 'conflict' then clock_timestamp() end,
                          accepted_position = a.position
                      from json_to_recordset(acknowledge.answers) a (id uuid, position bigint, outcome text)
                      where o.id = a.id and o.acknowledged_at is null and o.conflicted_at is null returning o.conflicted_at)
    select count(*) filter (where conflicted_at is null), count(conflicted_at) from answered
$$;

create or replace function jobs.requeue_after_restore(target json) returns int language sql as $$
    with reopened as (update jobs.outbox o set acknowledged_at = null, accepted_position = null
                      from jobs.installation s
                      where o.queue in (select json_array_elements_text(requeue_after_restore.target->'queues'))
                        and o.accepted_position > coalesce((requeue_after_restore.target->'positions'->>s.origin::text)::bigint, 0)
                        and o.conflicted_at is null returning 1)
    select count(*)::int from reopened
$$;

create or replace function jobs.relayed_positions(target json default null) returns json language sql stable as $$
    select coalesce(json_object_agg(q.name, least(q.pruned_through, held.position - 1)), '{}')
    from jobs.queue q left join lateral (select min(o.position) as position from jobs.outbox o where o.queue = q.name) held on true
    where q.remote_app is not null and (relayed_positions.target is null or q.name in (select json_array_elements_text(relayed_positions.target->'queues')))
$$;

create or replace function jobs.receipts_pruned(positions json) returns void language sql as $$
    update jobs.queue q set receipts_pruned_through = p.value::bigint
    from json_each_text(receipts_pruned.positions) p where p.key = q.name and p.value::bigint > q.receipts_pruned_through
$$;

create or replace function jobs.delete_receipts(origin uuid, relayed json) returns int language sql as $$
    with due as (select r.id from jobs.inbox r
                 where r.origin = delete_receipts.origin and r.outbox_position <= (delete_receipts.relayed->>r.queue)::bigint order by r.outbox_position limit 1000 for update skip locked),
         gone as (delete from jobs.inbox r using due d where r.origin = delete_receipts.origin and r.id = d.id returning 1)
    select count(*)::int from gone
$$;
