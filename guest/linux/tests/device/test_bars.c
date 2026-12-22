// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
/* How the guest maps the card's memory, from the card's BARs. */
#include "bars.h"
#include "nvfwd_proto.h"

#include <assert.h>
#include <stdio.h>

/* A made-up card's sysfs resource file: registers, the card's memory in two prefetchable BARs, I/O ports. */
static const char resource[] =
    "0x00000000fb000000 0x00000000fbffffff 0x0000000000040200\n"
    "0x0000006000000000 0x00000067ffffffff 0x000000000014220c\n"
    "0x0000000000000000 0x0000000000000000 0x0000000000000000\n"
    "0x0000006800000000 0x0000006801ffffff 0x000000000014220c\n"
    "0x0000000000000000 0x0000000000000000 0x0000000000000000\n"
    "0x000000000000e000 0x000000000000e07f 0x0000000000040101\n"
    "0x00000000fc000000 0x00000000fc07ffff 0x0000000000046200\n";

static void card_memory_maps_write_combined(void)
{
    CardBars bars;

    assert(bars_parse(resource, &bars));
    assert(bars_caching(&bars, 0x6000000000) == NVFWD_MAP_WRITE_COMBINED);
    assert(bars_caching(&bars, 0x67ffffffff) == NVFWD_MAP_WRITE_COMBINED);
    assert(bars_caching(&bars, 0x6801000000) == NVFWD_MAP_WRITE_COMBINED);
}

static void registers_and_the_rest_map_uncached(void)
{
    CardBars bars;

    assert(bars_parse(resource, &bars));
    assert(bars_caching(&bars, 0xfb000000) == NVFWD_MAP_UNCACHED);
    assert(bars_caching(&bars, 0xfb810000) == NVFWD_MAP_UNCACHED);
    /* Past a BAR's end, an I/O port number, an unused BAR's zero, the ROM after the six BARs. */
    assert(bars_caching(&bars, 0x6802000000) == NVFWD_MAP_UNCACHED);
    assert(bars_caching(&bars, 0xe000) == NVFWD_MAP_UNCACHED);
    assert(bars_caching(&bars, 0) == NVFWD_MAP_UNCACHED);
    assert(bars_caching(&bars, 0xfc000000) == NVFWD_MAP_UNCACHED);
}

static void unreadable_bars_map_everything_uncached(void)
{
    CardBars bars;

    assert(!bars_parse("", &bars));
    assert(!bars_parse("0x6000000000 0x67ffffffff\n", &bars));
    assert(!bars_parse("0x00000000fb000000 0x00000000fbffffff 0x0000000000040200\n", &bars));
    assert(bars_caching(&(CardBars) { 0 }, 0x6000000000) == NVFWD_MAP_UNCACHED);
}

int main(void)
{
    card_memory_maps_write_combined();
    registers_and_the_rest_map_uncached();
    unreadable_bars_map_everything_uncached();
    printf("bars ok\n");
    return 0;
}
