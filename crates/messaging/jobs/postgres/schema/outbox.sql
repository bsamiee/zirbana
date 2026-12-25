create or replace function jobs.local_queues(wanted text[] default null) returns json language sql stable as $$
    select json_build_object('queues', array(select json_build_object('name', q.name, 'stream', q.stream) from jobs.queue q
                                             where q.remote_app is null and (local_queues.wanted is null or q.name = any(local_queues.wanted))),
                             'positions', coalesce((select json_object_agg(h.origin, h.position) from jobs.inbox_position h), '{}'))
$$;

create or replace function jobs.read_outbox(target json) returns json language plpgsql as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    taken json[] := '{}';
    sent record;
    built json;
begin
    for sent in select o.id, q.name as queue, q.stream, o.message, o.headers, o.key, o.signal, o.delay - least(o.delay, greatest(clock_timestamp() - o.sent_at, '0')) as delay, o.sent_at,
                       encode(o.digest, 'hex') as digest, o.position
                from json_to_recordset(read_outbox.target->'queues') t (name text, stream boolean) join jobs.queue q on (q.name, q.stream) = (t.name, t.stream) cross join lateral (
                    select o.* from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null order by o.position limit 1000
                ) o
                order by row_number() over (partition by q.name order by o.position), o.position loop
        built := row_to_json(sent);
        budget := budget - octet_length(built::text) - 1;
        exit when cardinality(taken) > 0 and budget < 0;
        taken := taken || built;
    end loop;
    return (select json_build_object('origin', s.origin, 'rows', array_to_json(taken)) from jobs.installation s);
end $$;

create or replace function jobs.accept_queue(named jobs.queue, source uuid, reached bigint, messages json[]) returns json[] language plpgsql as $$
declare
    half int := cardinality(messages) / 2;
    answers json[];
begin
    with entry as (
        select r.*, coalesce(r.message, 'null') as body, m.turn,
               case when met.digest is null then 'accepted' when met.digest = decode(r.digest, 'hex') then 'duplicate' else 'conflict' end as outcome
        from unnest(messages) with ordinality m (sent, turn)
            cross join lateral json_to_record(m.sent) r (id uuid, message json, headers jsonb, key text, signal text, delay interval, sent_at timestamptz, digest text, position bigint)
            left join lateral (select i.digest from jobs.inbox i where i.id = r.id order by i.origin = source desc limit 1) met on true
    ), queued as (
        insert into jobs.job (id, queue, message, headers, key, visible_at, enqueued_at)
            select e.id, named.name, e.body, e.headers, e.key, jobs.now() + coalesce(e.delay, '0'), e.sent_at
            from entry e where e.outcome = 'accepted' and e.signal is null and not named.stream order by e.turn on conflict do nothing
    ), buffered as (
        insert into jobs.stream_buffer (id, stream, key, payload, headers, sent_at)
            select e.id, named.name, e.key, e.body, e.headers, e.sent_at from entry e where e.outcome = 'accepted' and e.signal is null and named.stream on conflict do nothing
    ), signalled as (
        select jobs.deliver_signal(named.name, e.signal, e.body::jsonb) from entry e where e.outcome = 'accepted' and e.signal is not null
    ), received as (
        insert into jobs.inbox as i (id, origin, queue, outbox_position, digest) select e.id, source, named.name, e.position, decode(e.digest, 'hex') from entry e where e.outcome <> 'conflict'
            on conflict (id, origin) do update set outbox_position = greatest(i.outbox_position, excluded.outbox_position)
    )
    select array_agg(json_build_object('id', e.id, 'position', reached, 'outcome', e.outcome, 'retention', named.retention)) into answers from entry e cross join (select count(*) from signalled) s;
    return answers;
exception when data_exception or check_violation or program_limit_exceeded then
    return case when half = 0 then array[json_build_object('id', messages[1]->'id', 'outcome', 'refused', 'refusal', sqlerrm)]
                else jobs.accept_queue(named, source, reached, messages[:half]) || jobs.accept_queue(named, source, reached, messages[half + 1:]) end;
end $$;

create or replace function jobs.accept_messages(taken json) returns json language plpgsql set lock_timeout = '1s' as $$
declare
    source uuid := accept_messages.taken->>'origin';
    reached bigint;
    part record;
    answers json[] := '{}';
begin
    insert into jobs.inbox_position as h (origin, position) values (source, 1) on conflict (origin) do update set position = h.position + 1 returning h.position into reached;
    for part in select r->>'queue' as queue, (r->>'stream')::boolean as stream, array_agg(r) as messages from json_array_elements(accept_messages.taken->'rows') r group by 1, 2 loop
        begin
            answers := answers || (select jobs.accept_queue(held.named, source, reached, part.messages)
                                   from (select q as named from jobs.queue q where q.name = part.queue and q.stream = part.stream and q.remote_app is null for key share) held);
            perform jobs.notify_workers(part.queue);
        exception when lock_not_available then
            null;
        end;
    end loop;
    return array_to_json(answers);
end $$;

create or replace function jobs.acknowledge(answers json) returns table (settled bigint, conflicts text[]) language sql as $$
    with answered as (update jobs.outbox o
                     set acknowledged_at = case when a.outcome in ('accepted', 'duplicate') then clock_timestamp() end,
                         conflicted_at = case when a.outcome in ('conflict', 'refused') then clock_timestamp() end, accepted_position = a.position,
                         retention = a.retention, refusal = a.refusal
                     from json_to_recordset(acknowledge.answers) a (id uuid, position bigint, outcome text, retention interval, refusal text)
                     where o.id = a.id and o.acknowledged_at is null and o.conflicted_at is null returning o.queue, o.conflicted_at, o.refusal)
    select count(*), coalesce(array_agg(distinct concat_ws(': ', queue, refusal)) filter (where conflicted_at is not null), '{}') from answered
$$;

create or replace function jobs.resolve_conflict(queue text, id uuid, resolution jobs.conflict_resolution) returns boolean language sql as $$
    with resolved as (
        update jobs.outbox o set id = n.id, digest = jobs.digest(o.queue, n.id, o.signal, o.key, o.delay, o.message, o.headers),
                                 acknowledged_at = case resolve_conflict.resolution when 'discard' then clock_timestamp() end,
                                 conflicted_at = null, accepted_position = null, retention = null, refusal = null
        from (select case resolve_conflict.resolution when 'discard' then resolve_conflict.id else uuidv7() end as id) n
        where o.queue = resolve_conflict.queue and o.id = resolve_conflict.id and o.conflicted_at is not null returning jobs.notify_relay(o.queue))
    select exists (select from resolved) from jobs.find_queue(resolve_conflict.queue)
$$;

create or replace function jobs.requeue_after_restore(target json, wanted text[] default null) returns int language sql as $$
    with reopened as (update jobs.outbox o set acknowledged_at = null, accepted_position = null, retention = null
                      from jobs.installation s
                      where (requeue_after_restore.wanted is null or o.queue = any(requeue_after_restore.wanted)) and o.conflicted_at is null
                        and o.accepted_position > coalesce((requeue_after_restore.target->'positions'->>s.origin::text)::bigint, 0) returning 1)
    select count(*)::int from reopened
$$;

create or replace function jobs.relayed_positions(target json default null) returns json language sql stable as $$
    select coalesce(json_object_agg(q.name, least(q.pruned_through, (select min(o.position) - 1 from jobs.outbox o where o.queue = q.name and o.conflicted_at is null))), '{}')
    from jobs.queue q where q.remote_app is not null and (relayed_positions.target is null or q.name in (select t->>'name' from json_array_elements(relayed_positions.target->'queues') t))
$$;

create or replace function jobs.receipts_pruned(positions json) returns void language sql as $$
    update jobs.queue q set receipts_pruned_through = p.value::bigint
    from json_each_text(receipts_pruned.positions) p where p.key = q.name and p.value::bigint > q.receipts_pruned_through
$$;

create or replace function jobs.delete_receipts(origin uuid, relayed json) returns int language sql as $$
    with gone as (delete from jobs.inbox r using json_each_text(delete_receipts.relayed) p cross join lateral (
                      select i.id from jobs.inbox i where i.queue = p.key and i.origin = delete_receipts.origin and i.outbox_position <= p.value::bigint order by i.outbox_position limit 1000) d
                  where r.id = d.id and r.origin = delete_receipts.origin returning 1)
    select count(*)::int from gone
$$;
