# Kosmodrom Monitor for the Mac

The [user guide](kit/README.md) covers the Mac launcher, Windows profiles, live capture and comparisons. The Mac app bundles the kit under Contents/Resources/Kosmodrom. The profile tools also run from a source checkout. Guesthouse never starts them automatically.

## Tests without a VM

Run from the repository root with Python 3.9 or later. The optional exporter check needs PowerShell with Add-Type. Choose two fresh local output paths.

~~~sh
python3 -IB -W error -m unittest discover -s tools/kosm-monitor
pwsh -NoProfile -File tools/kosm-monitor/test_export.ps1 ./test-export
python3 -IB tools/kosm-monitor/kit/kosm-live watch ./test-export/packets ./test-output --recorded
~~~

The exporter check samples the PowerShell process and supplies synthetic GPU values and a synthetic driver log larger than one poll. The receiver should report D3D12 drawing and a clean stop. The Mac app test uses a mock shell to verify the launcher path.
