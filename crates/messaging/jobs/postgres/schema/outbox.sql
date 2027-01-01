-- --- [TYPES] ---------------------------------------------------------------------------

create type jobs.conflict_resolution as enum ('requeue', 'discard');

create type jobs.route_answer as enum ('served', 'busy', 'moved', 'missing', 'foreign');

create type jobs.receipt as (id uuid, is_taken boolean, refusal text);

create type jobs.route as (
    queue             text,
    route             uuid,
    receiver          uuid,
    is_stream         boolean,
    pruned            bigint,
    messages          json[],
    answer            jobs.route_answer,
    destination       text,
    retention         interval,
    recoverable_since timestamptz,
    seen              bigint,
    accepted          bigint,
    receipts          jobs.receipt[]
);

create table jobs.outbox (
    position          bigint generated always as identity,
    like jobs.message,
    bytes             int generated always as (octet_length(message::text) + octet_length(headers::text)) stored,
    settled_at        timestamptz,
    accepted_position bigint,
    refusal           text,
    primary key (id),
    not null queue,
    not null message,
    not null headers,
    not null sent_at,
    check (refusal is null or settled_at is not null)
);

create index outbox_open on jobs.outbox (queue, position) where settled_at is null;
create index outbox_position on jobs.outbox (queue, position);
create index outbox_settled on jobs.outbox (queue, settled_at) where settled_at is not null and refusal is null;
create index outbox_accepted on jobs.outbox (queue, accepted_position) where accepted_position is not null;
create index outbox_conflicts on jobs.outbox (queue, settled_at, id) where refusal is not null;

create table jobs.inbox_position (
    origin      uuid not null,
    queue       text not null,
    accepted    bigint not null default 0,
    pruned      bigint not null default 0,
    reported_at timestamptz,
    primary key (origin, queue)
) with (fillfactor = 70);

create table jobs.inbox (
    id              uuid not null,
    origin          uuid not null,
    queue           text not null,
    outbox_position bigint not null,
    digest          bytea not null,
    primary key (id, origin),
    unique (origin, queue, outbox_position),
    foreign key (origin, queue) references jobs.inbox_position on delete cascade
);

-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [MESSAGES]

create function jobs.digest(sent jobs.message) returns bytea immutable
    return sha256(convert_to(jsonb_build_array((sent).queue, (sent).id, (sent).signal, (sent).message::jsonb, (sent).headers, (sent).key,
                                               extract(epoch from (sent).key_retention), extract(epoch from (sent).delay), extract(epoch from (sent).deadline))::text, 'UTF8'));

create function jobs.pending_messages(queues text[]) returns setof jobs.outbox stable begin atomic
    select o.* from jobs.outbox o where o.id = any(array(
        select b.id from (
            select w.id, row_number() over fair as turn, sum(w.bytes) over fair as bytes
            from unnest(queues) q (name) cross join lateral (
                select o.id, o.position, o.bytes, row_number() over (order by o.position) as turn from jobs.outbox o where o.queue = q.name and o.settled_at is null order by o.position limit 1000) w
            window fair as (order by w.turn, w.position)) b
        where jobs.fits(b.turn, b.bytes)));
end;

create function jobs.settle_messages(routes jobs.route[]) returns text[] begin atomic
    select setval(s.relation, s.seen + 1000000) from (select pg_get_serial_sequence('jobs.outbox', 'position')::regclass as relation, max(a.seen) as seen from unnest(routes) a) s
        where s.seen > coalesce(pg_sequence_last_value(s.relation), 0);
    with receipt as materialized (
        select a.queue, a.accepted, r.id, r.is_taken, r.refusal from unnest(routes) a cross join unnest(a.receipts) r
    ), settled as (
        merge into jobs.outbox o using receipt r on o.id = r.id and o.id = any(array(select r.id from receipt r))
            when matched and (o.queue <> r.queue or o.settled_at is not null) then do nothing
            when matched and r.is_taken then update set position = default
            when matched then update set settled_at = clock_timestamp(), accepted_position = case when r.refusal is null then r.accepted end, refusal = r.refusal
            returning o.queue, o.refusal
    )
    select coalesce(array_agg(distinct concat_ws(': ', s.queue, s.refusal)) filter (where s.refusal is not null), '{}') from settled s;
end;

-- --- [ROUTES]

create function jobs.destinations() returns json stable
    return (select coalesce(json_objectagg(d.destination: d.sending), '{}') from (
        select q.destination, array_agg(q.name order by q.name) filter (where not q.retired or exists (select from jobs.outbox o where o.queue = q.name and o.settled_at is null)) as sending
        from jobs.queue q
        where q.stage = 'sending' and q.destination is not null
          and (not q.retired or q.pruned_through > q.receipts_pruned_through or exists (select from jobs.outbox o where o.queue = q.name))
        group by q.destination) d);

create function jobs.elect_relay(destination text) returns boolean begin atomic
    select set_config('tcp_keepalives_idle', '10', false), set_config('tcp_keepalives_interval', '5', false), set_config('tcp_keepalives_count', '4', false);
    select pg_try_advisory_lock(jobs.lock_id('relay', destination));
end;

create function jobs.redirect(name text, destination text, receiver uuid, former uuid[]) returns boolean language plpgsql as $$
declare
    named constant jobs.queue := jobs.require_queue(redirect.name, (select q from jobs.queue q where q.name = redirect.name for no key update));
begin
    perform jobs.refuse('JB005', format('queue or stream %s sends to %s (%s), which did not hand it over to %s (%s)',
                                        named.name, coalesce(named.destination, 'no known database'), named.peer, redirect.destination, redirect.receiver))
        where named.stage <> 'sending' or (named.peer = any(redirect.former || redirect.receiver)) is not true;
    update jobs.queue q set destination = redirect.destination, peer = redirect.receiver, retention = null, recoverable_since = null, route = default
        where q.name = named.name and (q.destination, q.peer) is distinct from (redirect.destination, redirect.receiver);
    perform jobs.notify_workers('') where found;
    return found;
end $$;

-- --- [SENDING]

create function jobs.next_batch(destination text, reply json, out conflicts text[], out batch json) language plpgsql
    set plan_cache_mode = force_generic_plan set enable_seqscan = off as $$
declare
    most constant int := 10000;
    answered constant jobs.route[] := array(
        select a from json_populate_recordset(null::jobs.route, reply) a join jobs.queue q on (q.name, q.route) = (a.queue, a.route) order by q.name for no key update of q);
    served constant jobs.route[] := array(select a from unnest(answered) a where a.answer = 'served');
    reopened bigint;
    quiet text[];
begin
    perform jobs.prepare_write();
    update jobs.queue q set destination = coalesce(a.destination, q.destination), peer = a.receiver, retention = a.retention, recoverable_since = a.recoverable_since,
                            receipts_pruned_through = a.pruned, route = case a.answer when 'moved' then uuidv7() else q.route end
        from unnest(answered) a
        where q.name = a.queue and (a.answer = 'moved' or a.answer = 'served'
            and (q.peer, q.retention, q.recoverable_since, q.receipts_pruned_through) is distinct from (a.receiver, a.retention, a.recoverable_since, a.pruned));
    perform jobs.notify_workers('') from unnest(answered) a where a.answer = 'moved';
    conflicts := jobs.settle_messages(served);
    with lost as (
        select o.id from unnest(served) a cross join lateral (
            select o.id from jobs.outbox o where o.queue = a.queue and o.accepted_position > a.accepted order by o.accepted_position desc limit most) o
        limit most
    )
    update jobs.outbox o set settled_at = null, accepted_position = null from lost l where o.id = l.id;
    get diagnostics reopened = row_count;
    if reopened = most then
        perform jobs.notify_relay('');
        return;
    end if;
    quiet := array(select q.name from unnest(served) a join jobs.queue q on q.name = a.queue and q.pruned_through > q.receipts_pruned_through
                   where current_setting('transaction_isolation') = 'read committed' for update of q skip locked);
    with pending as materialized (
        select m.queue, json_agg(m order by m.position) as messages from jobs.pending_messages(array(select a.queue from unnest(served) a)) m group by m.queue
    ), asked as (
        select q.name, q.route, q.peer, q.stream, m.messages, a.queue is null or a.answer = 'busy' as is_unanswered, nullif(greatest(q.receipts_pruned_through, case when q.name = any(quiet) then
                   least(q.pruned_through, (select min(o.position) - 1 from jobs.outbox o where o.queue = q.name and o.refusal is null)) end), q.receipts_pruned_through) as pruned
        from jobs.queue q left join unnest(answered) a on a.queue = q.name left join pending m on m.queue = q.name
        where q.stage = 'sending' and q.destination = next_batch.destination
    )
    select json_object('origin': i.origin, 'at': clock_timestamp(), 'routes': json_agg(
               json_object('queue': r.name, 'route': r.route, 'receiver': r.peer, 'is_stream': r.stream, 'pruned': r.pruned, 'messages': r.messages absent on null))) into batch
        from asked r cross join jobs.installation i group by i.origin having bool_or(r.is_unanswered or coalesce(r.pruned::text, r.messages::text) is not null);
end $$;

-- --- [RECEIVING]

create function jobs.accept_route(source uuid, at timestamptz, asked jobs.route) returns jobs.route language plpgsql as $$
declare
    sent constant json[] := asked.messages;
    half constant int := cardinality(sent) / 2;
    answer jobs.route := asked;
    named jobs.queue;
    reported timestamptz;
    receipts jobs.receipt[];
begin
    select q.* into named from jobs.queue q where q.name = asked.queue for key share nowait;
    select a.answer, case a.answer when 'moved' then named.peer else i.origin end, case a.answer when 'moved' then named.destination end, named.retention, i.recoverable_since,
           greatest(0, p.pruned, (select max(r.outbox_position) from jobs.inbox r where r.origin = p.origin and r.queue = p.queue)), coalesce(p.accepted, 0), coalesce(p.pruned, 0), null
        into answer.answer, answer.receiver, answer.destination, answer.retention, answer.recoverable_since, answer.seen, answer.accepted, answer.pruned, answer.messages
        from jobs.installation i left join jobs.inbox_position p on (p.origin, p.queue) = (source, asked.queue) cross join lateral (select case
            when asked.receiver <> i.origin and (named.former ? asked.receiver::text) is not true then 'foreign'
            when named.stream = asked.is_stream and named.stored then 'served'
            when named.stream = asked.is_stream and named.stage = 'sending' and named.destination is not null and named.peer <> source then 'moved'
            else 'missing' end as answer) a;
    if answer.answer <> 'served' or coalesce(asked.pruned, cardinality(sent)) is null then
        return answer;
    end if;
    with gone as (
        delete from jobs.inbox r where r.ctid = any(array(
            select r.ctid from jobs.inbox r where r.origin = source and r.queue = named.name and r.outbox_position <= asked.pruned
            order by r.outbox_position limit 1000)) returning r.outbox_position
    )
    insert into jobs.inbox_position as p (origin, queue, accepted, pruned, reported_at)
        select source, named.name, jobs.microseconds(clock_timestamp() - timestamptz 'epoch'),
               coalesce(case when count(*) < 1000 then asked.pruned else max(g.outbox_position) end, 0), case when asked.pruned > 0 then at end from gone g
        on conflict (origin, queue) do update set accepted = greatest(p.accepted + 1, excluded.accepted), pruned = greatest(p.pruned, excluded.pruned),
                                                  reported_at = case when excluded.pruned > p.pruned then excluded.reported_at else p.reported_at end
        returning p.accepted, p.pruned, p.reported_at into answer.accepted, answer.pruned, reported;
    with entry as materialized (
        select m.message, m.position, m.digest, r.digest is null as is_new,
               r.digest is null and m.position <= answer.pruned or exists (
                   select from jobs.inbox t where t.origin = source and t.queue = named.name and t.outbox_position = m.position and t.id <> (m.message).id) as is_taken,
               case when r.digest <> m.digest then 'a receipt for this ID holds other content'
                    when r.digest is null and m.position <= answer.pruned and ((m.message).sent_at > reported) is not true
                    then format('receipt history was pruned through position %s', answer.pruned) end as refusal
        from (select m.message, m.position, jobs.digest(m.message) as digest
              from (select json_populate_record(null::jobs.message, m) as message, (m->>'position')::bigint as position from unnest(sent) m) m) m
            left join lateral (select r.digest from jobs.inbox r where r.id = (m.message).id order by r.origin = source desc limit 1) r on true
    ), delivered as (
        select jobs.deliver_signals(named, n.messages, at), jobs.enqueue(named, n.messages, at)
        from (select array_agg(e.message order by e.position) as messages from entry e where e.is_new and not e.is_taken and e.refusal is null) n where n.messages is not null
    ), received as (
        insert into jobs.inbox as r (id, origin, queue, outbox_position, digest)
            select (e.message).id, source, named.name, e.position, e.digest from entry e where not e.is_taken and e.refusal is null
            on conflict (id, origin) do update set outbox_position = greatest(r.outbox_position, excluded.outbox_position)
    )
    select array_agg(row((e.message).id, e.is_taken and e.refusal is null, e.refusal)::jobs.receipt) into answer.receipts from entry e cross join (select count(*) from delivered) d;
    perform jobs.notify_workers(named.name);
    return answer;
exception
    when lock_not_available then
        answer.answer := 'busy';
        return answer;
    when sqlstate 'JB003' or data_exception or check_violation or program_limit_exceeded then
        perform jobs.refuse(sqlstate, sqlerrm) where cardinality(sent) > 0 is not true;
        receipts := array[row(sent[1]->>'id', false, sqlerrm)::jobs.receipt];
        if half > 0 then
            asked.messages := sent[:half];
            receipts := (jobs.accept_route(source, at, asked)).receipts;
        end if;
        asked.messages := sent[greatest(half, 1) + 1:];
        answer := jobs.accept_route(source, at, asked);
        answer.receipts := receipts || answer.receipts;
        return answer;
end $$;

create function jobs.accept_messages(batch json) returns json language plpgsql
    set lock_timeout = '1s' set plan_cache_mode = force_generic_plan set enable_seqscan = off as $$
begin
    perform jobs.prepare_write();
    lock table jobs.inbox_position in row exclusive mode;
    return json_array(select a from (select r from json_populate_recordset(null::jobs.route, batch->'routes') r order by r.queue) asked
                          cross join jobs.accept_route((batch->>'origin')::uuid, (batch->>'at')::timestamptz, asked.r) a);
end $$;

create function jobs.deliver_waiting(named jobs.queue) returns void language plpgsql as $$
declare
    own constant uuid := (select i.origin from jobs.installation i);
    waiting json;
    answer jobs.route;
begin
    loop
        waiting := json_array(select row_to_json(m) from jobs.pending_messages(array[named.name]) m order by m.position);
        answer := jobs.accept_route(own, clock_timestamp(), json_populate_record(null::jobs.route,
            json_object('queue': named.name, 'receiver': own, 'is_stream': named.stream, 'messages': waiting)));
        perform jobs.refuse('55P03', format('queue or stream %s is %s for its own messages', named.name, answer.answer)) where answer.answer <> 'served';
        perform jobs.settle_messages(array[answer]);
        exit when json_array_length(waiting) = 0;
    end loop;
end $$;

-- --- [CONFLICTS]

create function jobs.conflicts(queue text, most int, after_at timestamptz default null, after_id uuid default null) returns setof json stable begin atomic
    select json_object('id': o.id, 'queue': o.queue, 'signal': o.signal, 'key': o.key, 'sent_at': o.sent_at, 'conflicted_at': o.settled_at, 'refusal': o.refusal, 'payload': o.message)
    from jobs.outbox o
    where o.queue = (jobs.find_queue(conflicts.queue)).name and o.refusal is not null and (after_at is null or (o.settled_at, o.id) > (after_at, after_id))
    order by o.settled_at, o.id limit most;
end;

create function jobs.resolve_conflict(queue text, id uuid, resolution jobs.conflict_resolution) returns boolean language plpgsql as $$
#variable_conflict use_column
declare
    named constant jobs.queue := jobs.require_queue(resolve_conflict.queue, (select q from jobs.queue q where q.name = resolve_conflict.queue for no key update));
begin
    perform jobs.prepare_write();
    merge into jobs.outbox o using (values (resolve_conflict.id)) r (id) on o.id = r.id and o.queue = named.name and o.refusal is not null
        when matched and resolve_conflict.resolution = 'discard' then update set settled_at = clock_timestamp(), refusal = null
        when matched then update set position = default, id = uuidv7(), settled_at = null, refusal = null;
    if not found then
        return false;
    end if;
    perform jobs.deliver_waiting(named) where named.stored;
    perform jobs.notify_relay(named.name) where not named.stored;
    return true;
end $$;
