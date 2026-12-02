import json
import sys
from pathlib import Path

for filename in sys.argv[1:]:
    report = json.loads(Path(filename).read_text())
    summary = {
        "Messages": sum(session["Messages"] for session in report["Sessions"]),
        "Errors": report["Errors"],
        "Warnings": report["Warnings"],
    }
    print(f"{filename}: {json.dumps(summary)}")
    if summary["Messages"] == 0 or summary["Errors"] or summary["Warnings"]:
        for finding in report["Findings"]:
            print(json.dumps(finding))
        sys.exit(1)
