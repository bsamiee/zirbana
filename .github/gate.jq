# --- [OPERATIONS] -----------------------------------------------------------------------

def gate_summary:
    "### Gate tasks (\(.host))",
    "",
    "| Task | Status | Seconds |",
    "| --- | --- | ---: |",
    (.tasks[] | "| \(.id) | \(.status) | \(.duration_ms / 1000) |");

def gate_errors:
    [.tasks[] | select(.status == "failed")][:10][]
    | "::error title=Gate task \(.id)::\(.stderr_tail | gsub("%"; "%25") | gsub("\r"; "%0D") | gsub("\n"; "%0A"))";
