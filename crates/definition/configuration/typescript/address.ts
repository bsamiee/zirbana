// --- [TYPES] ---------------------------------------------------------------------------

/** Where a process answers, as a reader gives it and a test leases it. */
export type Address = Pick<Process, "authority" | "url">;
