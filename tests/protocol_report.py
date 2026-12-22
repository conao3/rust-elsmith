import json
import sys
from pathlib import Path

ignore_client_cancel = "--allow-client-cancel" in sys.argv[1:]
for filename in [arg for arg in sys.argv[1:] if arg != "--allow-client-cancel"]:
    report = json.loads(Path(filename).read_text())
    findings = report["Findings"]
    if ignore_client_cancel:
        findings = [
            finding for finding in findings
            if not (finding.get("Party") == "client"
                    and finding.get("Code") == "cancel/unknown-request")
        ]
    warnings = sum(1 for finding in findings if finding.get("Severity") == "warning")
    summary = {
        "Messages": sum(session["Messages"] for session in report["Sessions"]),
        "Errors": report["Errors"],
        "Warnings": warnings,
    }
    print(f"{filename}: {json.dumps(summary)}")
    if summary["Messages"] == 0 or summary["Errors"] or summary["Warnings"]:
        for finding in findings:
            print(json.dumps(finding))
        sys.exit(1)
