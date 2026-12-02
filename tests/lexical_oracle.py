import json
import subprocess
import sys
from pathlib import Path

PRELUDE = "(progn (defvar probe) (defvar lexical-binding: nil) (defvar x: nil) (defvar y nil)"


def classify(path):
    result = subprocess.run(
        [
            "emacs",
            "-Q",
            "--batch",
            "--eval",
            f'{PRELUDE} (load "{path}" nil t) (princ (format "probe=%S\\n" probe)))',
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    probe = next(
        line for line in result.stdout.splitlines() if line.startswith("probe=")
    )
    if "Missing" in result.stderr and "lexical-binding" in result.stderr:
        return "unspecified"
    return "lexical" if probe == "probe=t" else "dynamic"


def main():
    directory = Path(sys.argv[1])
    expected = {
        path.name: classify(path.resolve()) for path in sorted(directory.glob("*.el"))
    }
    Path(directory, "expected.json").write_text(json.dumps(expected, indent=2) + "\n")


if __name__ == "__main__":
    main()
