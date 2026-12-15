#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# Usage: double-click in Finder to start Kosmodrom Monitor.
set -eu
cd "$(dirname "$0")"
if ! python3 -IB -c 'import sys; sys.exit(sys.version_info < (3, 9))'; then
    /usr/bin/osascript -e 'display alert "Kosmodrom Monitor needs Python 3.9 or later" message "Install Python 3 on this Mac, then open the monitor again."'
    exit 1
fi
exec python3 -IB monitor.py
