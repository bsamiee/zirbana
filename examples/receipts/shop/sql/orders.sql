CREATE TABLE public.orders (
    id text PRIMARY KEY,
    cents bigint NOT NULL,
    receipt uuid
);
