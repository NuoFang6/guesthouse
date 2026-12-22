# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
# Usage: python3 -IB monitor.py (macOS)
"""Select live sessions and local reports using the Mac's folder chooser."""
from datetime import datetime
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
LIVE = runpy.run_path(str(HERE / "kosm-live"))
APPS = LIVE["apps"]
BENCH = runpy.run_path(str(HERE / "kosm-bench"))


def ask(script, *args):
    # Only constant source goes to AppleScript. Guest names never become code.
    code = "on run argv\n" + script + "\nend run"
    response = subprocess.run(["/usr/bin/osascript", "-e", code, *args], capture_output=True, text=True)
    if response.returncode:
        if "(-128)" in response.stderr:
            raise SystemExit(0)
        raise RuntimeError(response.stderr)
    return response.stdout.removesuffix("\n")


def folder(prompt):
    return Path(ask('return POSIX path of (choose folder with prompt (item 1 of argv))', prompt)).resolve()


def output():
    root = Path.home() / "Kosmodrom Reports"
    root.mkdir(mode=0o700, exist_ok=True)
    return Path(tempfile.mkdtemp(prefix=datetime.now().strftime("%Y-%m-%d_%H-%M-%S_"), dir=root))


def reveal(path):
    subprocess.run(["/usr/bin/open", str(path)], check=True)


def profile_report(paths, out):
    compare = len(paths) == 2
    rows = APPS["read_profiles"](paths, compare)
    matrix = APPS["build_matrix"](rows)
    summary = APPS["application_summaries"](rows, matrix)
    comparison = APPS["compare_scenes"](rows, matrix) if compare else None
    data = dict(version=1, applications=summary, comparison=comparison)
    (out / "summary.json").write_text(json.dumps(data, indent=2), encoding="utf-8")
    page = out / "profiles.html"
    page.write_text(APPS["html_report"](rows, matrix, comparison), encoding="utf-8")
    return page


def main():
    choice = ask('''set choices to {"Live monitor", "Stop live export", "Application profile", "Compare two profiles", "Mac frame changes", "Show Windows launcher", "Saved reports"}
set picked to choose from list choices with title "Kosmodrom Monitor" with prompt "Select an action. Reports stay on this Mac."
if picked is false then return ""
return item 1 of picked''')
    if not choice:
        return 0
    if choice == "Show Windows launcher":
        reveal(HERE / "windows")
    elif choice == "Saved reports":
        saved = Path.home() / "Kosmodrom Reports"
        saved.mkdir(mode=0o700, exist_ok=True)
        index = runpy.run_path(str(HERE / "library.py"))
        reveal(index["catalogue"](saved, APPS["stream"]["regular_file"]))
    elif choice == "Live monitor":
        share = folder("Choose a private writable folder shared with Windows. A new session will be created inside.")
        out = output()
        if share == out or share in out.parents:
            raise ValueError("Keep the reports folder outside the Windows share.")
        session = share / out.name
        print("Windows session folder", session.name, flush=True)
        print("Run Profile-App.ps1 with -LiveDirectory pointing to this session. See the Windows folder.", flush=True)
        args = [sys.executable, "-IB", str(HERE / "kosm-live"), "watch", str(session), str(out / "live"),
                "--open-dashboard", "--seconds", "600"]
        return subprocess.run(args).returncode
    elif choice == "Stop live export":
        share = folder("Choose the current session inside the shared folder.")
        if not (share / "000001.tsv").is_file():
            raise ValueError("No live packets in this folder.")
        LIVE["stop"](share)
    elif choice == "Mac frame changes":
        run = folder("Select a local folder containing window.log from a Mac centre capture.")
        numbers = ask('return text returned of (display dialog "First and last frame number" default answer "")')
        first, last = map(int, numbers.split())
        data = BENCH["fps_report"](run, (first, last))
        out = output()
        (out / "frames.json").write_text(json.dumps(data, indent=2), encoding="utf-8")
        page = out / "frames.html"
        page.write_text(BENCH["frame_page"](data), encoding="utf-8")
        reveal(page)
    else:
        paths = [folder("Select a local copy of a Windows profile folder with umd-*.log files.")]
        if choice == "Compare two profiles":
            paths.append(folder("Select the second local profile folder."))
        reveal(profile_report(paths, output()))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        ask('display alert "Kosmodrom Monitor" message (item 1 of argv)', str(error)[:500])
        sys.exit(1)
