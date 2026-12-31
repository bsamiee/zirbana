// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

import { build } from "#values";
import type * as values from "#values";

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
export interface Bucket extends values.Declared<"granted.bucket"> {
    readonly accessKeyId: values.Output<"text">;
    readonly authority: values.Output<"text">;
    readonly bucket: values.Output<"text">;
    readonly endpoint: values.Output<"text">;
    readonly forcePathStyle: values.Output<"flag">;
    readonly region: values.Output<"text">;
    readonly requestChecksumCalculation: values.Output<"text">;
    readonly secretAccessKey: values.Output<"secret">;
    readonly tls: values.Output<"flag">;
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
function bucket(address: string): Bucket;
function bucket(...stated: unknown[]): unknown {
    return build({"arguments":["address"],"builder":"granted.bucket","identity":["address",null],"kind":"RecordedAddress","outputs":{"fields":{"accessKeyId":"text","authority":"text","bucket":"text","endpoint":"text","forcePathStyle":"flag","region":"text","requestChecksumCalculation":"text","secretAccessKey":"secret","tls":"flag"},"segment":"bucket"}}, stated);
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
export interface Cache extends values.Declared<"granted.cache"> {
    readonly authority: values.Output<"text">;
    readonly host: values.Output<"text">;
    readonly password: values.Output<"secret">;
    readonly port: values.Output<"port">;
    readonly prefix: values.Output<"text">;
    readonly tls: values.Output<"flag">;
    readonly url: values.Output<"secret">;
    readonly user: values.Output<"text">;
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
function cache(address: string): Cache;
function cache(...stated: unknown[]): unknown {
    return build({"arguments":["address"],"builder":"granted.cache","identity":["address",null],"kind":"RecordedAddress","outputs":{"fields":{"authority":"text","host":"text","password":"secret","port":"port","prefix":"text","tls":"flag","url":"secret","user":"text"},"segment":"cache"}}, stated);
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
export interface Container extends values.Declared<"granted.container"> {
    readonly publicUrl: values.Output<"text">;
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
function container(address: string): Container;
function container(...stated: unknown[]): unknown {
    return build({"arguments":["address"],"builder":"granted.container","identity":["address",null],"kind":"RecordedAddress","outputs":{"fields":{"publicUrl":"text"},"segment":"container"}}, stated);
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
export interface Database extends values.Declared<"granted.database"> {
    readonly authority: values.Output<"text">;
    readonly database: values.Output<"text">;
    readonly host: values.Output<"text">;
    readonly password: values.Output<"secret">;
    readonly poolUrl: values.Output<"secret">;
    readonly port: values.Output<"port">;
    readonly readUrl: values.Output<"secret">;
    readonly tls: values.Output<"flag">;
    readonly url: values.Output<"secret">;
    readonly user: values.Output<"text">;
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
function database(address: string): Database;
function database(...stated: unknown[]): unknown {
    return build({"arguments":["address"],"builder":"granted.database","identity":["address",null],"kind":"RecordedAddress","outputs":{"fields":{"authority":"text","database":"text","host":"text","password":"secret","poolUrl":"secret","port":"port","readUrl":"secret","tls":"flag","url":"secret","user":"text"},"segment":"database"}}, stated);
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
export interface Kv extends values.Declared<"granted.kv"> {
    readonly authority: values.Output<"text">;
    readonly host: values.Output<"text">;
    readonly password: values.Output<"secret">;
    readonly port: values.Output<"port">;
    readonly prefix: values.Output<"text">;
    readonly tls: values.Output<"flag">;
    readonly url: values.Output<"secret">;
    readonly user: values.Output<"text">;
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
function kv(address: string): Kv;
function kv(...stated: unknown[]): unknown {
    return build({"arguments":["address"],"builder":"granted.kv","identity":["address",null],"kind":"RecordedAddress","outputs":{"fields":{"authority":"text","host":"text","password":"secret","port":"port","prefix":"text","tls":"flag","url":"secret","user":"text"},"segment":"kv"}}, stated);
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
export interface Machine extends values.Declared<"granted.machine"> {
    readonly host: values.Output<"text">;
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
function machine(address: string): Machine;
function machine(...stated: unknown[]): unknown {
    return build({"arguments":["address"],"builder":"granted.machine","identity":["address",null],"kind":"RecordedAddress","outputs":{"fields":{"host":"text"},"segment":"machine"}}, stated);
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
export interface Process extends values.Declared<"granted.process"> {
    readonly publicUrl: values.Output<"text">;
}

/** Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one. */
function process(address: string): Process;
function process(...stated: unknown[]): unknown {
    return build({"arguments":["address"],"builder":"granted.process","identity":["address",null],"kind":"RecordedAddress","outputs":{"fields":{"publicUrl":"text"},"segment":"process"}}, stated);
}

export const granted = { bucket, cache, container, database, kv, machine, process };
