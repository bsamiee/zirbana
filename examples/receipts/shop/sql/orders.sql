-- --- [TYPES] ---------------------------------------------------------------------------

create table public.orders (
    id text primary key,
    cents bigint not null,
    receipt uuid
);
