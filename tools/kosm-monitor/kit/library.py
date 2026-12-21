# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
"""Build a local catalogue of the monitor's saved sessions. No game installation scan."""
from html import escape
import json
from pathlib import Path
import re
import tempfile


def describe(folder, regular_file):
    for source, page in (("live/live.json", "live/live.html"), ("summary.json", "profiles.html"),
                         ("frames.json", "frames.html")):
        path = folder / source
        if path.parent.is_symlink() or not (folder / page).is_file() or (folder / page).is_symlink():
            continue
        with regular_file(path, 8 << 20) as stream:
            data = json.loads(stream.read(8 << 20))
        if source == "frames.json":
            return "Mac capture", f'{data["fps"]:.2f} changes/s' if data["complete"] else "Incomplete", page
        if source == "summary.json":
            label = "Comparison" if data.get("comparison") else "Profile"
            rows = data["applications"]
        else:
            label = data["state"]
            rows = data["profiles"]
        names = sorted({row["exe"][:128] for row in rows})
        return ", ".join(names[:8]) or "No process identified", label, page
    return None


def catalogue(root, regular_file):
    cards = []
    for folder in root.iterdir():
        if not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}_[0-9]{6}_[a-z0-9_]+", folder.name):
            continue
        if folder.is_symlink() or not folder.is_dir():
            continue
        try:
            row = describe(folder, regular_file)
            if row:
                name, label, page = row
                when = folder.name[:10] + " · " + ":".join(folder.name[i:i+2] for i in (11, 13, 15))
                cards.append((folder.name, f'<a href="{folder.name}/{page}"><time>{when}</time>'
                              f'<b>{escape(name)}</b><span>{escape(str(label))}</span></a>'))
        except (OSError, KeyError, TypeError, ValueError, RecursionError):
            continue
    body = "".join(card for _, card in sorted(cards, reverse=True))
    with tempfile.NamedTemporaryFile("w", dir=root, encoding="utf-8", delete=False) as out:
        out.write('''<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Kosmodrom · Reports</title>
<style>body{font:16px/1.6 system-ui;max-width:60rem;margin:5% auto;padding:1rem;background:#f1f5f8;color:#183748}
a{display:flex;align-items:center;gap:1rem;flex-wrap:wrap;text-decoration:none;background:white;color:inherit;
border-radius:12px;padding:1rem;margin:.5rem 0}a:hover,a:focus{outline:2px solid #08786d}
time{font-size:.875rem;color:#4b6568}b{flex:auto;overflow-wrap:anywhere}span{color:#08786d}
input{padding:.75rem;font:inherit;width:100%;border:1px solid #829ba8;border-radius:10px;margin-bottom:1rem}
[hidden]{display:none}</style><strong>GUESTHOUSE / KOSMODROM</strong><h1>Saved reports</h1>
<input type="search" aria-label="Filter reports" placeholder="Search by game, date or report type">
<main>''' + (body or "No saved sessions yet.") + '''</main>
<script>document.querySelector('input').oninput = function () {
for (const item of document.querySelectorAll('a'))
  item.hidden = !item.textContent.toLowerCase().includes(this.value.toLowerCase());
};</script></html>''')
    page = root / "index.html"
    Path(out.name).replace(page)
    return page
