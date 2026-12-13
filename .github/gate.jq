# --- [OPERATIONS] -----------------------------------------------------------------------

def gate_report:
    "### Gate tasks (\(.host))",
    "",
    "| Task | Status | Seconds |",
    "| --- | --- | ---: |",
    (.tasks[] | "| \(.id) | \(.status) | \(.duration_ms / 1000) |"),
    (limit(10; .tasks[] | select(.status == "failed") | {id, reason: .diagnostics[]}) as {$id, $reason}
     | ($reason | split("\n") | .[:1] + .[1:][-20:] | join("\n") | gsub("%"; "%25") | gsub("\r"; "%0D") | gsub("\n"; "%0A")) as $cause
     | "::error title=Gate task \($id)::\($cause)\n"
     | stderr | empty);
