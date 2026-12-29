create or replace function jobs.local_queues(wanted text[], routes uuid[], destination text) returns json language sql stable as $$
    select json_build_object('destination', local_queues.destination,
                             'queues', array(select json_build_object('name', w.name, 'route', w.route, 'stream', q.stream)
                                             from unnest(local_queues.wanted, local_queues.routes) w(name, route) left join jobs.queue q on q.name = w.name and q.remote_app is null),
                             'positions', coalesce((select json_object_agg(h.origin, h.position) from jobs.inbox_position h), '{}'))
$$;

create or replace function jobs.next_batch(target json, answers json, out conflicts text[], out batch json) language plpgsql as $$
declare
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    wanted text[];
    routes text[];
    pruning text[];
    taken json[] := '{}';
    sent record;
    built json;
begin
    perform jobs.prepare_write();
    select array_agg(r.name), array_agg(r.name) filter (where r.ready) into wanted, routes from (
        select q.name, q.stream = t.stream as ready from json_to_recordset(next_batch.target->'queues') t (name text, route uuid, stream boolean)
        join jobs.queue q using (name, route) where coalesce(q.remote_database, q.remote_app) = next_batch.target->>'destination'
        order by q.name for no key update of q) r;
    update jobs.outbox o set acknowledged_at = null, accepted_position = null, retention = null from jobs.installation s
        where next_batch.answers is null and o.queue = any(wanted) and o.conflicted_at is null
          and o.accepted_position > coalesce((next_batch.target->'positions'->>s.origin::text)::bigint, 0);
    with answered as (update jobs.outbox o
                      set acknowledged_at = case when a.outcome in ('accepted', 'duplicate') then clock_timestamp() end,
                          conflicted_at = case when a.outcome in ('conflict', 'refused') then clock_timestamp() end, accepted_position = a.position,
                          retention = a.retention, refusal = a.refusal
                      from json_to_recordset(next_batch.answers) a (id uuid, position bigint, outcome text, retention interval, refusal text)
                      where o.id = a.id and o.queue = any(routes) and o.acknowledged_at is null and o.conflicted_at is null returning o.queue, o.conflicted_at, o.refusal)
    select coalesce(array_agg(distinct concat_ws(': ', a.queue, a.refusal)) filter (where a.conflicted_at is not null), '{}') into conflicts from answered a;
    update jobs.queue q set receipts_pruned_through = a.position from json_to_recordset(next_batch.answers) a (queue text, position bigint, outcome text)
        where a.outcome = 'pruned' and q.name = a.queue and q.name = any(routes);
    for sent in select o.id, q.name as queue, q.stream, o.message, o.headers, o.key, o.key_retention, o.signal, o.delay - least(o.delay, greatest(clock_timestamp() - o.sent_at, '0')) as delay, o.sent_at,
                       encode(o.digest, 'hex') as digest, o.position
                from jobs.queue q cross join lateral (
                    select o.* from jobs.outbox o where o.queue = q.name and o.acknowledged_at is null and o.conflicted_at is null order by o.position limit 1000
                ) o where q.name = any(routes)
                order by row_number() over (partition by q.name order by o.position), o.position loop
        built := row_to_json(sent);
        budget := budget - octet_length(built::text) - 1;
        exit when cardinality(taken) > 0 and budget < 0;
        taken := taken || built;
    end loop;
    pruning := array(
        select q.name from jobs.queue q where q.name = any(routes) and q.pruned_through > q.receipts_pruned_through
            and current_setting('transaction_isolation') = 'read committed' for update skip locked);
    select json_build_object('origin', s.origin, 'rows', array_to_json(taken), 'relayed', coalesce(r.positions, '{}')) into batch
        from jobs.installation s cross join (
            select json_object_agg(p.name, p.position) as positions from (
                select q.name, q.receipts_pruned_through,
                       case when q.name = any(pruning) then least(q.pruned_through, (select min(o.position) - 1 from jobs.outbox o where o.queue = q.name and o.conflicted_at is null))
                            else q.receipts_pruned_through end as position
                from jobs.queue q where q.name = any(routes) and (next_batch.answers is null or q.name = any(pruning))
            ) p where next_batch.answers is null or p.position > p.receipts_pruned_through
        ) r where cardinality(taken) > 0 or r.positions is not null;
end $$;

create or replace function jobs.accept_queue(named jobs.queue, source uuid, reached bigint, messages json[]) returns json[] language plpgsql as $$
declare
    half int := cardinality(messages) / 2;
    pruned bigint := (select (h.pruned->>named.name)::bigint from jobs.inbox_position h where h.origin = source);
    answers json[];
begin
    with entry as (
        select r.*, coalesce(r.message, 'null') as body, m.turn,
               case when met.digest = decode(r.digest, 'hex') then 'duplicate'
                    when met.digest is not null or r.position <= pruned then 'conflict'
                    else 'accepted' end as outcome,
               case when met.digest is null and r.position <= pruned then format('receipt history was pruned through position %s', pruned) end as refusal
        from unnest(messages) with ordinality m (sent, turn)
            cross join lateral json_to_record(m.sent) r (id uuid, message json, headers jsonb, key text, key_retention interval, signal text, delay interval, sent_at timestamptz, digest text, position bigint)
            left join lateral (select i.digest from jobs.inbox i where i.id = r.id order by i.origin = source desc limit 1) met on true
    ), queued as (
        select jobs.enqueue(named.name, e.id, e.body, e.headers, e.key, e.key_retention, e.delay, e.sent_at)
            from entry e where e.outcome = 'accepted' and e.signal is null and not named.stream order by e.key, e.turn
    ), buffered as (
        insert into jobs.stream_buffer (id, stream, key, payload, headers, sent_at)
            select e.id, named.name, e.key, e.body, e.headers, e.sent_at from entry e where e.outcome = 'accepted' and e.signal is null and named.stream on conflict do nothing
    ), signalled as (
        select jobs.deliver_signal(named.name, e.signal, e.body::jsonb) from entry e where e.outcome = 'accepted' and e.signal is not null
    ), received as (
        insert into jobs.inbox as i (id, origin, queue, outbox_position, digest) select e.id, source, named.name, e.position, decode(e.digest, 'hex') from entry e where e.outcome <> 'conflict'
            on conflict (id, origin) do update set outbox_position = greatest(i.outbox_position, excluded.outbox_position)
    )
    select array_agg(json_build_object('id', e.id, 'position', reached, 'outcome', e.outcome, 'retention', named.retention, 'refusal', e.refusal)) into answers
        from entry e cross join (select count(*) from signalled) s cross join (select count(*) from queued) q;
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
    answers json[];
begin
    perform jobs.prepare_write();
    insert into jobs.inbox_position as h (origin, position) values (source, (json_array_length(taken->'rows') > 0)::int)
        on conflict (origin) do update set position = h.position + excluded.position returning h.position into reached;
    with relayed as (select p.key as queue, p.value::bigint as position from json_each_text(accept_messages.taken->'relayed') p),
         gone as (delete from jobs.inbox r using relayed p cross join lateral (
                      select i.id from jobs.inbox i where i.queue = p.queue and i.origin = source and i.outbox_position <= p.position order by i.outbox_position limit 1000) d
                  where r.id = d.id and r.origin = source returning r.queue, r.outbox_position),
         pruned as (select p.queue, coalesce((select max(g.outbox_position) from gone g where g.queue = p.queue having count(*) >= 1000), p.position) as position from relayed p),
         recorded as (update jobs.inbox_position h set pruned = h.pruned || coalesce((
                         select jsonb_object_agg(p.queue, greatest(p.position, (h.pruned->>p.queue)::bigint)) from pruned p), '{}') where h.origin = source)
    select array_agg(json_build_object('outcome', 'pruned', 'queue', p.queue, 'position', p.position)) into answers from pruned p;
    for part in select r->>'queue' as queue, (r->>'stream')::boolean as stream, array_agg(r order by turn) as messages
        from json_array_elements(accept_messages.taken->'rows') with ordinality m (r, turn) group by 1, 2 order by 1, 2 loop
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

create or replace function jobs.resolve_conflict(queue text, id uuid, resolution jobs.conflict_resolution) returns boolean language sql as $$
    select jobs.sending_queue(resolve_conflict.queue);
    update jobs.outbox o set position = default where resolve_conflict.resolution = 'requeue' and o.queue = resolve_conflict.queue
        and o.id = resolve_conflict.id and o.conflicted_at is not null;
    with resolved as (
        update jobs.outbox o set id = n.id, digest = case resolve_conflict.resolution when 'discard' then o.digest
                                                      else jobs.digest(o.queue, n.id, o.signal, o.key, o.delay, o.message, o.headers, o.key_retention) end,
                                 acknowledged_at = case resolve_conflict.resolution when 'discard' then clock_timestamp() end,
                                 conflicted_at = null, accepted_position = null, retention = null, refusal = null
        from (select case resolve_conflict.resolution when 'discard' then resolve_conflict.id else uuidv7() end as id) n
        where o.queue = resolve_conflict.queue and o.id = resolve_conflict.id and o.conflicted_at is not null returning jobs.notify_relay(o.queue))
    select exists (select from resolved)
$$;

create or replace function jobs.conflicts(queue text, most int, after_at timestamptz default null, after_id uuid default null) returns setof json language sql stable as $$
    select row_to_json(c) from jobs.find_queue(conflicts.queue) q cross join lateral (
        select o.id, o.queue, o.signal, o.key, o.sent_at, o.conflicted_at, o.refusal, o.message as payload from jobs.outbox o
        where o.queue = q.name and o.conflicted_at is not null
          and (conflicts.after_at is null or (o.conflicted_at, o.id) > (conflicts.after_at, conflicts.after_id))
        order by o.conflicted_at, o.id limit conflicts.most
    ) c order by c.conflicted_at, c.id
$$;
