# --- [OPERATIONS] -----------------------------------------------------------------------

def gate_summary:
    "### Gate tasks (\(.host))",
    "",
    "| Task | Status | Seconds |",
    "| --- | --- | ---: |",
    (.tasks[] | "| \(.id) | \(.status) | \(.duration_ms / 1000) |");

def gate_errors:
    limit(10; .tasks[] | select(.status == "failed") | {id, reason: .diagnostics[]})
    | (.reason | split("\n") | .[:1] + .[1:][-20:] | join("\n") | gsub("%"; "%25") | gsub("\r"; "%0D") | gsub("\n"; "%0A")) as $cause
    | "::error title=Gate task \(.id)::\($cause)";
