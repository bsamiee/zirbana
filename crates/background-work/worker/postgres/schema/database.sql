create or replace function zirbana.home(name text, stream boolean, retention interval, senders text[]) returns void language sql as $$
    insert into zirbana.queue (name, stream, retention, senders) values (home.name, home.stream, home.retention, home.senders)
        on conflict (name) do update set receiver = null, stream = excluded.stream, retention = excluded.retention, senders = excluded.senders;
    insert into zirbana.head (stream) select home.name where home.stream on conflict do nothing;
$$;

create or replace function zirbana.known(name text) returns zirbana.queue language plpgsql stable as $$
declare
    named zirbana.queue;
begin
    select * into named from zirbana.queue q where q.name = known.name;
    if not found then
        raise exception 'queue or stream % is not known in this database', known.name using errcode = 'ZW002';
    end if;
    return named;
end $$;

create or replace function zirbana.admitted(name text) returns zirbana.queue language plpgsql stable as $$
declare
    named zirbana.queue := zirbana.known(admitted.name);
begin
    if not (session_user = any(named.senders) or has_table_privilege(session_user, 'zirbana.job', 'INSERT')) then
        raise exception 'role % sends to no % %', session_user, case when named.stream then 'stream' else 'queue' end, admitted.name using errcode = '42501';
    end if;
    return named;
end $$;

create or replace function zirbana.here(name text, stream boolean) returns zirbana.queue language plpgsql stable as $$
declare
    named zirbana.queue := zirbana.known(here.name);
begin
    if named.receiver is not null then
        raise exception '% % is homed in the database of app %', case when named.stream then 'stream' else 'queue' end, here.name, named.receiver
            using errcode = 'ZW005';
    end if;
    if named.stream <> here.stream then
        raise exception '%', case when named.stream then format('%s is a stream, which groups read and no lease takes', here.name)
                                  else format('%s is a queue, which leases take and no group reads', here.name) end
            using errcode = 'ZW005';
    end if;
    return named;
end $$;

create or replace function zirbana.horizon(home_window interval) returns interval language sql stable as $$
    select greatest(s.restore_window, horizon.home_window, interval '1 day') from zirbana.self s
$$;

create or replace function zirbana.visible(delay interval) returns timestamptz language sql as $$
    select greatest(clock_timestamp(), s.lifted) + coalesce(visible.delay, '0') from zirbana.self s
$$;

create or replace function zirbana.digest(queue text, id uuid, event text, key text, delay interval, message json, headers jsonb) returns bytea language sql immutable as $$
    select sha256(convert_to(jsonb_build_array(digest.queue, digest.id, digest.event, digest.key, digest.delay, digest.message::jsonb, digest.headers)::text, 'UTF8'))
$$;

create or replace function zirbana.notify() returns void language sql as $$
    select pg_notify('zirbana_work', '')
$$;
