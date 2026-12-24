create or replace function jobs.local_queues(wanted text[] default null) returns json language sql stable as $$
    select json_build_object('queues', array(select json_build_object('name', q.name, 'stream', q.stream) from jobs.queue q where q.remote_app is null and (local_queues.wanted is null or q.name = any(local_queues.wanted))),
                             'positions', coalesce((select json_object_agg(h.origin, h.position) from jobs.inbox_position h), '{}'))
$$;

create or replace function jobs.read_outbox(target json) returns json language plpgsql stable as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    taken json[] := '{}';
    spent bigint := 0;
    sent record;
    built json;
begin
    for sent in select o.*, q.stream, row_number() over (partition by q.name order by o.position) as turn
                from json_to_recordset(read_outbox.target->'queues') t (name text, stream boolean) join jobs.queue q on (q.name, q.stream) = (t.name, t.stream) cross join lateral (
                    select o.* from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null order by o.position limit 1000
                ) o
                order by turn, o.position loop
        built := json_build_object('id', sent.id, 'queue', sent.queue, 'stream', sent.stream, 'message', sent.message, 'headers', sent.headers::jsonb, 'key', sent.key,
                                   'signal', sent.signal, 'delay', sent.delay, 'sent_at', sent.sent_at, 'digest', encode(sent.digest, 'hex'), 'position', sent.position);
        spent := spent + octet_length(built::text) + 1;
        exit when cardinality(taken) > 0 and spent > budget;
        taken := taken || built;
    end loop;
    return json_build_object('origin', (select s.origin from jobs.installation s), 'rows', array_to_json(taken));
end $$;

create or replace function jobs.accept_messages(taken json) returns json language sql as $$
    insert into jobs.inbox_position as h (origin) values ((accept_messages.taken->>'origin')::uuid) on conflict (origin) do select for update returning h.origin;
    select from jobs.queue q where q.name in (select r->>'queue' from json_array_elements(accept_messages.taken->'rows') r) for key share;
    with entry as (
        select r.id, r.queue, r.stream, coalesce(r.message, 'null') as message, r.headers, r.key, r.signal, r.delay, r.sent_at, decode(r.digest, 'hex') as digest, r.position,
               h.origin, h.position + row_number() over (order by r.position) as reached, met.digest is null as is_new, coalesce(met.digest <> decode(r.digest, 'hex'), false) as differs
        from json_to_recordset(accept_messages.taken->'rows') r (id uuid, queue text, stream boolean, message json, headers jsonb, key text, signal text, delay interval, sent_at timestamptz, digest text, position bigint)
        join jobs.queue q on (q.name, q.stream) = (r.queue, r.stream) and q.remote_app is null
        join jobs.inbox_position h on h.origin = (accept_messages.taken->>'origin')::uuid
        left join lateral (select i.digest from jobs.inbox i where i.id = r.id order by i.origin = h.origin desc limit 1) met on true
    ), queued as (
        insert into jobs.job (id, queue, message, headers, key, visible_at, enqueued_at)
            select e.id, e.queue, e.message, e.headers, e.key, jobs.now() + coalesce(e.delay, '0'), e.sent_at from entry e where e.is_new and e.signal is null and not e.stream order by e.position
            on conflict do nothing returning queue
    ), buffered as (
        insert into jobs.stream_buffer (id, stream, key, payload, headers, sent_at)
            select e.id, e.queue, e.key, e.message, e.headers, e.sent_at from entry e where e.is_new and e.signal is null and e.stream on conflict do nothing returning stream
    ), signalled as (
        select jobs.deliver_signal(e.queue, e.signal, e.message::jsonb) from entry e where e.is_new and e.signal is not null
    ), received as (
        insert into jobs.inbox as i (id, origin, queue, outbox_position, digest) select e.id, e.origin, e.queue, e.position, e.digest from entry e where not e.differs
            on conflict (id, origin) do update set outbox_position = greatest(i.outbox_position, excluded.outbox_position)
    ), advanced as (
        update jobs.inbox_position h set position = r.reached from (select e.origin, max(e.reached) as reached from entry e group by e.origin) r where h.origin = r.origin
    ), woken as (
        select jobs.notify_workers(w.queue) from (select queue from queued union select stream from buffered) w
    )
    select coalesce(json_agg(json_build_object('id', e.id, 'position', e.reached, 'outcome', case when e.differs then 'conflict' when e.is_new then 'accepted' else 'duplicate' end) order by e.position), '[]')
    from entry e, (select count(*) from woken) w, (select count(*) from signalled) s
$$;

create or replace function jobs.acknowledge(answers json) returns table (delivered bigint, conflicts bigint) language sql as $$
    with answered as (update jobs.outbox o
                      set acknowledged_at = case when a.outcome <> 'conflict' then clock_timestamp() end, conflicted_at = case when a.outcome = 'conflict' then clock_timestamp() end, accepted_position = a.position
                      from json_to_recordset(acknowledge.answers) a (id uuid, position bigint, outcome text)
                      where o.id = a.id and o.acknowledged_at is null and o.conflicted_at is null returning o.conflicted_at)
    select count(*) filter (where conflicted_at is null), count(conflicted_at) from answered
$$;

create or replace function jobs.requeue_after_restore(target json, wanted text[] default null) returns int language sql as $$
    with reopened as (update jobs.outbox o set acknowledged_at = null, accepted_position = null
                      from jobs.installation s
                      where (requeue_after_restore.wanted is null or o.queue = any(requeue_after_restore.wanted)) and o.conflicted_at is null
                        and o.accepted_position > coalesce((requeue_after_restore.target->'positions'->>s.origin::text)::bigint, 0) returning 1)
    select count(*)::int from reopened
$$;

create or replace function jobs.relayed_positions(target json default null) returns json language sql stable as $$
    select coalesce(json_object_agg(q.name, least(q.pruned_through, (select min(o.position) - 1 from jobs.outbox o where o.queue = q.name))), '{}')
    from jobs.queue q where q.remote_app is not null and (relayed_positions.target is null or q.name in (select t->>'name' from json_array_elements(relayed_positions.target->'queues') t))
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
