# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
"""Linux render-pass counters for kosm-bench."""
import re

CUTS = (
    'cut_barrier cut_compute cut_other cut_target cut_load cut_scope cut_depth',
    'cut_multi cut_usage cut_format cut_layout cut_deps cut_state',
)
GROUPS = (
    'submits buffers reused sections chains legacy dynamic meta',
    'render compute joined eligible depth multi sampled storage swap',
    'same_load possible', *CUTS,
)
REASONS = ' '.join(CUTS).split()
COUNTERS = ' '.join(GROUPS).split()
SPLITS = ('split_compute split_barrier split_state split_query',
          'fan fan_direct promote robust restart flat')
SMALL = 'fan_small flat_small flat_strip4'
# Single draws above 16 use inclusive upper bounds. MultiDraw batches count separately.
FAN_CLASSES = 'fan_32 fan_64 fan_128 fan_256 fan_over fan_multi'
FLAT_CLASSES = 'flat_32 flat_64 flat_128 flat_256 flat_over flat_line flat_indexed flat_multi'
DRAW_DETAILS = (FAN_CLASSES, FLAT_CLASSES, 'promote_u8 promote_u16 fast_draws table_bytes')
FIELDS = set('pid q seq ms end merge'.split() + COUNTERS)
SPLIT_FIELDS = FIELDS.union(' '.join(SPLITS).split())
SMALL_FIELDS = SPLIT_FIELDS.union(SMALL.split())
DETAIL_FIELDS = SMALL_FIELDS.union(' '.join(DRAW_DETAILS).split())
PRERAST = 'tess gs_prerast'
ALLOWED = DETAIL_FIELDS.union(PRERAST.split())


def groups_for(row):
    yield from GROUPS
    if 'split_compute' in row:
        yield from SPLITS
    if 'fan_small' in row:
        yield SMALL
    if 'fan_32' in row:
        yield from DRAW_DETAILS
    if 'tess' in row:
        yield PRERAST


def parse(payload):
    row = {}
    for token in payload.split():
        name, _, value = token.partition('=')
        if name not in ALLOWED or not re.fullmatch('[0-9]+', value):
            raise ValueError(f'invalid field {token!r}')
        if name in row:
            raise ValueError(f'duplicate field {name}')
        row[name] = int(value)
    if FIELDS - row.keys():
        raise ValueError('missing ' + ', '.join(sorted(FIELDS - row.keys())))
    if row.keys() - FIELDS:
        missing = SPLIT_FIELDS - row.keys()
        if missing:
            raise ValueError('incomplete split counters, missing ' + ', '.join(sorted(missing)))
        if row['fan_direct'] > row['fan']:
            raise ValueError('fan_direct exceeds fan')
        causes = ('fan', 'promote', 'robust', 'restart', 'flat')
        if sum(row[k] for k in causes) > row['split_compute']:
            raise ValueError('compute causes exceed split_compute')
    if row.keys() - SPLIT_FIELDS:
        missing = SMALL_FIELDS - row.keys()
        if missing:
            raise ValueError('incomplete small draw counters, missing ' + ', '.join(sorted(missing)))
        if row['fan_small'] > row['fan_direct']:
            raise ValueError('fan_small exceeds fan_direct')
        if not row['flat_strip4'] <= row['flat_small'] <= row['flat']:
            raise ValueError('expected flat_strip4 <= flat_small <= flat')
    if row.keys() - SMALL_FIELDS:
        missing = DETAIL_FIELDS - row.keys()
        if missing:
            raise ValueError('incomplete draw details, missing ' + ', '.join(sorted(missing)))
        if row['fan_small'] + sum(row[k] for k in FAN_CLASSES.split()) > row['fan_direct']:
            raise ValueError('fan classes exceed fan_direct')
        if row['flat_small'] + sum(row[k] for k in FLAT_CLASSES.split()) > row['flat']:
            raise ValueError('flat classes exceed flat')
        if row['promote_u8'] + row['promote_u16'] != row['promote']:
            raise ValueError('promote_u8 + promote_u16 differs from promote')
    if row.keys() - DETAIL_FIELDS:
        if ALLOWED - row.keys():
            raise ValueError('incomplete pre-rasterization counters')
        if sum(row[k] for k in causes) + row['tess'] + row['gs_prerast'] > row['split_compute']:
            raise ValueError('compute causes exceed split_compute')
    if not row['pid'] or not row['seq'] or row['end'] > 1 or row['merge'] > 1:
        raise ValueError('invalid pid, seq, end or merge')
    if row['buffers'] and not row['submits']:
        raise ValueError('buffers without submits')
    if row['reused'] > row['buffers'] or row['chains'] > row['buffers']:
        raise ValueError('reused or chains exceeds buffers')
    if row['legacy'] + row['dynamic'] + row['meta'] != row['sections']:
        raise ValueError('legacy + dynamic + meta differs from sections')
    for name in ('eligible', 'depth', 'sampled', 'storage', 'multi', 'swap'):
        if row[name] > row['sections']:
            raise ValueError(f'{name} exceeds sections')
    edges = row['sections'] - row['chains']
    if row['sections'] and not row['chains']:
        raise ValueError('sections without chains')
    if edges != row['possible'] + sum(row[key] for key in REASONS):
        raise ValueError('possible + cuts differs from sections - chains')
    if not row['possible'] <= row['same_load'] <= edges:
        raise ValueError('expected possible <= same_load <= sections - chains')
    if not row['joined'] <= row['possible'] <= row['eligible']:
        raise ValueError('expected joined <= possible <= eligible')
    if row['joined'] and not row['merge']:
        raise ValueError('joined with merge disabled')
    return row
