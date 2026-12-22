# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
# Usage: python3 -IB tools/kosm-monitor/test_kosm_live.py
"""Mac receiver tests."""
import io
import json
import os
import re
import time
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
CLI = HERE / 'kit/kosm-live'
live = runpy.run_path(str(CLI))
START = b'0\t-\t0\tstart 1234567890123 99\n'
LOG = b'umd-99-0x0000000000000001.log'
HEADER = b'umd process v=1 pid=99 umd=arm64 exe=Demo.exe'
END = b'1800\t-\t0\tend stop 1000 0\n'


def record(number, line):
    return b'10\t' + LOG + b'\t%d\t' % number + line + b'\r\n'


class Live(unittest.TestCase):
    def setUp(self):
        self.events = io.StringIO()
        self.s = live['Session'](self.events)
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.share = Path(temp.name) / 'share'
        self.share.mkdir()
        self.out = self.share.parent / 'run'

    def watch(self, *args):
        return subprocess.run([sys.executable, '-IB', CLI, 'watch', self.share, self.out, *args],
                              capture_output=True, timeout=5)

    def test_progress_and_time(self):
        self.s.packet(START + record(1, HEADER) + record(2, b'umd12 GetCaps unhandled X'), 770)
        self.assertEqual(self.s.summary('Live')['profiles'][0]['drawing'], [])
        self.s.packet(record(9, b'umd12 frame 5 (15 us since the last): execute 1, draws 5, '), 880)
        self.s.sidecar([dict(pid='root', feature='centre_dark', kind='image')], 885)
        self.s.packet(record(13, b'umd12 frame 9 (10 us since the last): execute 2, draws 3, ') + END, 900)
        events = [json.loads(e) for e in self.events.getvalue().splitlines()]
        self.assertEqual([(e['line'], e['draws12']) for e in events if e['kind'] == 'sample'], [(9, 5), (13, 8)])
        self.assertEqual(self.s.scene['image']['pid'], 99)
        self.assertEqual(self.s.scene['image']['last_received_guest_ms'], 10)
        self.assertEqual(self.s.scene['image']['mac_unix_ms'], 885)
        self.assertNotIn('guest_ms', self.s.scene['image'])

    def test_invalid_identity_line_and_order(self):
        for bad in (record(1, HEADER.replace(b'99', b'98')), record(1, HEADER)*2, record(2, HEADER),
                    record(1, HEADER) + b'5\t-\t0\ttick\n', END + END):
            with self.assertRaises(ValueError):
                live['Session'](io.StringIO()).packet(START + bad, 1)

    def test_engine_packet_and_manual_scene_are_independent(self):
        self.s.packet(START + b'0\t-\t0\tengine godot_fps 99 started\n', 1)
        waiting = self.s.summary('Live')
        self.assertIn('wartet auf Messwerte', live['dashboard'](waiting, True))
        self.assertNotIn('engine_fps', waiting['engine'])
        self.s.packet(record(1, HEADER) + b'100\t-\t0\ttick\n', 2)
        self.s.packet(b'120\t-\t0\tengine godot_fps 99 40 0\r\n'
                      b'120\t-\t0\tengine godot_fps 99 40 60\n', 3)
        self.s.sidecar([dict(pid=44, kind='engine', feature='godot_fps',
                             attribution='manual', engine_fps=20)], 4)
        self.s.packet(b'4120\t-\t0\ttick\n', 5)
        info = self.s.summary('Live')
        self.assertEqual(waiting['engine']['samples'], 0)
        self.assertEqual(info['scene']['engine']['pid'], 44)
        self.assertEqual(info['scene']['engine']['engine_fps'], 20)
        self.assertEqual(info['engine'], dict(pid=99, feature='godot_fps', attribution='stdout',
                                              started_guest_ms=0, samples=2, engine_fps=60,
                                              guest_ms=120, observed_guest_ms=40, age_ms=4080))
        page = live['dashboard'](info, True)
        self.assertIn('PID 44 (manuell)', page)
        self.assertIn('4080 ms vor letzter Gastmarke', page)
        events = [json.loads(e) for e in self.events.getvalue().splitlines()]
        samples = [e for e in events if e['kind'] == 'engine' and e['attribution'] == 'stdout']
        self.assertEqual([e['engine_fps'] for e in samples], [0, 60])
        self.assertEqual(samples[0], dict(kind='engine', feature='godot_fps', engine_fps=0,
                                          pid=99, guest_ms=120, observed_guest_ms=40,
                                          mac_unix_ms=3, attribution='stdout'))

    def test_engine_protocol_rejects_bad_source_time_and_value(self):
        register = b'0\t-\t0\tengine godot_fps 99 started\n'
        sample = b'15\t-\t0\tengine godot_fps 99 10 60\n'
        rejected = [sample, register * 2, register.replace(b'99', b'98'),
                    b'11' + register[1:] + sample,
                    register + sample.replace(b'99', b'98'),
                    register + sample.replace(b' 10 ', b' 16 '),
                    register + sample + sample.replace(b' 10 ', b' 9 '),
                    register + END + sample.replace(b'15\t', b'1800\t')]
        for value in (b'-1', b'1.2', b'100000', b'60 trailing', b'60\t', b''):
            rejected.append(register + sample.replace(b'60', value))
        for data in rejected:
            with self.subTest(data=data), self.assertRaises(ValueError):
                live['Session'](io.StringIO()).packet(START + data, 1)

    def test_recorded_engine_values_are_in_band(self):
        (self.share / '000001.tsv').write_bytes(START + b'0\t-\t0\tengine godot_fps 99 started\n')
        (self.share / '000002.tsv').write_bytes(record(1, HEADER) + b'15\t-\t0\tengine godot_fps 99 11 99999\n' + END)
        proc = self.watch('--recorded')
        self.assertEqual(proc.returncode, 0)
        self.assertIn(b'99999 Engine-FPS', proc.stdout)
        self.assertIn('99999 Engine-FPS', (self.out / 'live.html').read_text())
        self.assertEqual(json.loads((self.out / 'live.json').read_text())['engine']['samples'], 1)
        self.assertNotIn('engine_fps', (self.out / 'profiles.json').read_text())
        self.out = self.share.parent / 'empty'
        (self.share / '000002.tsv').write_bytes(record(1, HEADER) + END)
        self.assertEqual(self.watch('--recorded').returncode, 0)
        self.assertIn('keine Messwerte', (self.out / 'live.html').read_text())
        self.assertNotIn('engine_fps', (self.out / 'live.json').read_text())

    def test_device_failure_after_smaller_context_retry(self):
        # A second attempt does not imply a recovery.
        self.s.packet(START + record(1, HEADER) + record(2, b'umd12 OpenAdapter12, ruxnumd 0.3.242.0')
                      + record(11, b'winemetal: KOSM_OPEN failed values=262144 status=0xc000009a '
                                   b'header=0xc000009a block=4554752'), 710)
        self.s.packet(record(12, b'winemetal: KOSM_OPEN failed values=65536 status=0xc000009a '
                                 b'header=0xc000009a block=1409024')
                      + record(14, b'umd12 FAIL CreateDevice hr=0x887a0002'), 810)
        p = self.s.summary('Live')['profiles'][0]
        self.assertEqual(p['observed'], ['D3D12'])
        self.assertEqual(p['drawing'], [])
        self.assertEqual([(e['line'], e['kind']) for e in p['alerts']],
                         [(11, 'fallback'), (12, 'failure'), (14, 'failure')])
        self.assertEqual(p['alerts'][-1]['feature'], 'D3D12 CreateDevice 0x887a0002')

    def test_findings_remain_visible_and_have_individual_times(self):
        error = b'umd11 FAIL Map hr=0x80004005 runtime=0x0'
        self.s.packet(START + record(1, HEADER) + record(2, error) +
                      record(3, b'umd12 GetCaps EXAMPLE (42) size 4 info 0x0 hr=0x80004005'), 700)
        self.s.packet(record(4, error).replace(b'10\t', b'20\t', 1) + END, 800)
        p = self.s.summary('end')['profiles'][0]
        self.assertEqual(p['declined_queries'], ['D3D12 EXAMPLE 0x80004005'])
        self.assertEqual(p['findings'], {'failure': 2})
        self.assertEqual([e['guest_ms'] for e in p['alerts']], [10, 20])
        self.assertEqual(p['alerts'][1]['occurrence'], 2)

    def test_no_old_session_or_output_reuse(self):
        (self.share / 'other.txt').touch()
        self.assertEqual(self.watch().returncode, 1)
        self.assertFalse(self.out.exists())
        self.out.mkdir()
        self.assertEqual(self.watch('--recorded').returncode, 1)

    def test_recorded_gap_and_partial(self):
        (self.share / '000001.tsv').write_bytes(START + record(1, HEADER))
        (self.share / '000003.tsv').write_bytes(END)
        self.assertEqual(self.watch('--recorded').returncode, 1)
        info = json.loads((self.out / 'live.json').read_text())
        self.assertIsNone(info['end'])
        self.assertIn('Paket 2', info['state'])
        self.assertFalse((self.share / 'STOP').exists())
        self.out = self.share.parent / 'two'
        (self.share / '000002.tsv').write_bytes(END[:-1])
        self.assertEqual(self.watch('--recorded').returncode, 1)

    def test_stop_and_timeout(self):
        self.assertEqual(self.watch('--seconds', '1').returncode, 1)
        self.assertTrue((self.share / 'STOP').is_file())
        self.assertIn('Zeitlimit', (self.out / 'live.json').read_text())

    def test_staging_closed_requires_explicit_stop(self):
        pending = self.share / 'kosm-pending'
        pending.mkdir()
        (self.share / '000001.tsv').write_bytes(START + record(1, HEADER))
        (self.share / '000002.tsv').write_bytes(END.replace(b'end stop ', b'end staging_closed '))
        self.assertEqual(self.watch('--recorded').returncode, 2)
        live['stop'](self.share)
        self.assertFalse(pending.exists())
        self.out = self.share.parent / 'confirmed'
        self.assertEqual(self.watch('--recorded').returncode, 0)
        end = json.loads((self.out / 'live.json').read_text())['end']
        self.assertEqual((end['reason'], end['confirmation']), ('stop', 'staging_closed'))

    def test_external_stop_and_live_comparison(self):
        client = subprocess.Popen([sys.executable, '-IB', CLI, 'watch', self.share, self.out, '--seconds', '5'],
                                  stdout=subprocess.PIPE, text=True)
        try:
            self.assertTrue(client.stdout.readline().startswith('Warte'))
            tmp = self.share / '000001.tmp'
            tmp.write_bytes(START + record(1, HEADER) + record(5, b'umd12 STUB first called: Example'))
            tmp.rename(tmp.with_suffix('.tsv'))
            self.assertIn('Demo.exe', client.stdout.readline())
            page = subprocess.check_output([sys.executable, '-IB', CLI, 'compare', self.out])
            self.assertIn(b'D3D12 Example', page)
            subprocess.run([sys.executable, '-IB', CLI, 'stop', self.share], check=True)
            self.assertTrue((self.share / 'STOP').is_file())
            (self.share / '000002.tsv').write_bytes(END)
            self.assertIn('Beendet', client.communicate(timeout=3)[0])
            self.assertEqual(client.returncode, 0)
        finally:
            if client.poll() is None:
                client.terminate()
                client.wait(timeout=3)

    def test_untrusted_files(self):
        path = self.share / '000001.tsv'
        path.symlink_to(CLI)
        self.assertEqual(self.watch('--recorded').returncode, 1)
        self.s.packet(START + record(1, HEADER.replace(b'Demo', b'<script>')) + END, 10)
        html = live['dashboard'](self.s.summary('end'), False)
        self.assertNotIn('<script>', html)
        self.assertIn('&lt;script&gt;', html)

    def test_partial_or_no_profile_is_not_success(self):
        path = self.share / '000001.tsv'
        path.write_bytes(START + END)
        self.assertEqual(self.watch('--recorded').returncode, 2)
        path.write_bytes(START + record(1, HEADER) + END.replace(b'1000 0', b'1000 1'))
        self.out = self.share.parent / 'two'
        self.assertEqual(self.watch('--recorded').returncode, 2)


if __name__ == "__main__":
    unittest.main()
