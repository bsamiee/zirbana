-- --- [TYPES] ---------------------------------------------------------------------------

create type jobs.stage as enum ('sending', 'reserved', 'frozen', 'closing', 'serving', 'arrived');
create type jobs.access as enum ('define', 'read', 'change', 'send');

create table jobs.queue (
    name                     text primary key,
    address                  text,
    stream                   boolean not null default false,
    stage                    jobs.stage not null,
    stored                   boolean not null generated always as (stage >= 'closing') stored,
    peer                     uuid,
    destination              text,
    route                    uuid not null default uuidv7(),
    former                   jsonb not null default '{}',
    retention                interval,
    recoverable_since        timestamptz,
    visible_from             timestamptz not null default '-infinity',
    buffered_from            timestamptz not null default '-infinity',
    senders                  text[] not null default '{}',
    pruned_through           bigint not null default 0,
    receipts_pruned_through  bigint not null default 0,
    pruned_accepted_position bigint not null default 0,
    paused                   boolean not null default false,
    retired                  boolean not null default false,
    check (stage = 'sending' or (peer is null) = (stage = 'serving')),
    check (not stored or destination is null and recoverable_since is null and retention is not null)
) with (fillfactor = 70);

-- --- [OPERATIONS] ----------------------------------------------------------------------

-- --- [ACCESS]

create function jobs.is_sender(senders text[]) returns boolean stable
    return exists (select from pg_catalog.pg_roles r where r.rolname = any(senders) and pg_has_role(session_user, r.oid, 'USAGE'));

create function jobs.require_queue(name text, named jobs.queue, access jobs.access default null, stream boolean default null) returns jobs.queue language plpgsql stable as $$
declare
    kind constant text := case when named.stream then 'stream' else 'queue' end;
    refused constant boolean := case
        when named.name is null then jobs.refuse('JB002', format('queue or stream %s is not known in this database', require_queue.name))
        when access = 'send' and not (has_table_privilege(session_user, 'jobs.job', 'INSERT') or jobs.is_sender(named.senders))
            then jobs.refuse('42501', format('role %s sends to no %s %s', session_user, kind, named.name))
        when access = 'send' and named.retired then jobs.refuse('JB006', format('queue or stream %s has retired', named.name))
        when named.stream <> require_queue.stream then jobs.refuse('JB005', format('%s is a %s', named.name, kind))
        when access < 'send' and named.stage in ('reserved', 'frozen') or access in ('define', 'change') and named.stage in ('closing', 'arrived')
            then jobs.refuse('55006', format('%s %s moves to another database', kind, named.name))
        when access in ('read', 'change') and not named.stored then jobs.refuse('JB005', format('%s %s is stored in %s', kind, named.name, coalesce(named.destination, 'no known database')))
    end;
begin
    return named;
end $$;

create function jobs.find_queue(name text, access jobs.access default null, stream boolean default null) returns jobs.queue stable
    return jobs.require_queue(name, (select q from jobs.queue q where q.name = find_queue.name), access, stream);

create function jobs.hold_queue(name text, access jobs.access default 'change', stream boolean default null) returns jobs.queue language plpgsql as $$
begin
    perform jobs.prepare_write();
    return jobs.require_queue(hold_queue.name, (select q from jobs.queue q where q.name = hold_queue.name for key share), access, stream);
end $$;

-- --- [DEFINITION]

create function jobs.define_queue(definition jsonb) returns void language plpgsql as $$
declare
    given record;
    held jobs.queue;
    former jobs.queue;
    defined jobs.queue;
    changes boolean;
    clears boolean;
begin
    select d.name, d.address, d.senders, d.destination, (d.receiver->>'origin')::uuid as peer, d.receiver->'former' as former, d.retention, d.stream,
           case when d.is_stream is null then 'serving' else 'sending' end::jobs.stage as stage, coalesce(d.is_stream, d.stream is not null) as streams into given
        from jsonb_to_record(definition) d (name text, address text, senders text[], destination text, receiver jsonb, is_stream boolean, retention interval, stream jsonb);
    insert into jobs.queue as q (name, stream, stage, destination, peer, retention, retired) values (given.name, given.streams, given.stage, given.destination, given.peer, given.retention, true)
        on conflict (name) do select for no key update returning q.* into held;
    perform jobs.require_queue(given.name, held, 'define');
    former := case when given.destination = held.destination then held end;
    changes := (held.stream, held.stage, held.destination) is distinct from (given.streams, given.stage, given.destination) or held.peer <> given.peer;
    clears := changes and (held.stream = given.streams and not held.stored
                           and (held.peer is null or given.stage = 'sending' and (held.peer = given.peer or given.former ? held.peer::text))) is not true;
    perform from jobs.queue q where changes and q.name = held.name for update;
    perform jobs.refuse('JB005', format('queue or stream %s cannot change kind or destination while it holds records', held.name)) where clears and jobs.holds_records(held);
    perform jobs.clear_queue(held.name) where clears;
    update jobs.queue q set former = default, pruned_through = default, receipts_pruned_through = default, pruned_accepted_position = default where clears and q.name = held.name;
    update jobs.queue q set address = given.address, senders = given.senders, stream = given.streams, stage = given.stage, destination = given.destination, retired = false,
                            peer = coalesce(given.peer, former.peer), retention = coalesce(given.retention, former.retention), recoverable_since = former.recoverable_since,
                            route = case when changes then uuidv7() else q.route end where q.name = held.name returning q.* into defined;
    insert into jobs.stream (stream, partition_size, max_bytes)
        select given.name, (given.stream->>'partition_size')::bigint, (given.stream->>'max_bytes')::bigint where given.stream is not null
        on conflict (stream) do update set partition_size = excluded.partition_size, max_bytes = excluded.max_bytes;
    insert into jobs.stream_start (stream) select given.name where given.stream is not null on conflict do nothing;
    perform jobs.deliver_waiting(defined) where defined.stored and not held.stored;
    perform jobs.notify_workers('') where defined is distinct from held;
end $$;

create function jobs.retire(queue text) returns boolean begin atomic
    select jobs.require_queue(retire.queue, (select q from jobs.queue q where q.name = retire.queue for update), 'define');
    with changed as (update jobs.queue q set retired = true, paused = false where q.name = retire.queue and not q.retired returning jobs.notify_workers(q.name))
    select exists (select from changed);
end;

create function jobs.declare_queues(definitions jsonb) returns jsonb language plpgsql as $$
begin
    perform jobs.retire(q.name) from jobs.queue q
        where not q.retired and q.stage in ('sending', 'serving') and not exists (select from jsonb_array_elements(definitions) d where d->>'name' = q.name);
    perform jobs.define_queue(d) from jsonb_array_elements(definitions) d;
    return jobs.queues();
end $$;

create function jobs.pause(queue text, paused boolean default true) returns boolean begin atomic
    select jobs.prepare_write();
    select jobs.require_queue(pause.queue, (select q from jobs.queue q where q.name = pause.queue for no key update), 'change');
    select pg_advisory_xact_lock(jobs.lock_id('lease', pause.queue));
    with changed as (update jobs.queue q set paused = pause.paused where q.name = pause.queue and q.paused <> pause.paused returning jobs.notify_workers(q.name))
    select exists (select from changed);
end;
