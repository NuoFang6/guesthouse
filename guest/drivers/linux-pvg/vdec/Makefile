# SPDX-License-Identifier: MIT
# Builds kosm_drv_video.so (Linux VA-API zero-copy VideoToolbox driver) and
# kosm_vdec_cli (standalone bitstream test client).
#
# On Fedora/Linux with libva-devel:
#   make
#   sudo make install
#
# On macOS (compile/syntax verification with local va_compat.h):
#   make USE_STUB_VA=1

CC ?= cc
UNAME_S := $(shell uname -s)
PREFIX ?= /usr/local
LIBVA_DRIVERS_PATH ?= /usr/lib64/dri

CFLAGS_BASE := -std=c11 -O2 -Wall -Wextra -Werror -fPIC
LDFLAGS_SO  := -shared -pthread

ifeq ($(UNAME_S),Darwin)
  USE_STUB_VA ?= 1
  LDFLAGS_SO  := -dynamiclib -pthread
else
  HAVE_LIBVA := $(shell pkg-config --exists libva 2>/dev/null && echo 1 || echo 0)
  ifeq ($(HAVE_LIBVA),1)
    USE_STUB_VA ?= 0
    VA_CFLAGS   := $(shell pkg-config --cflags libva)
  else
    USE_STUB_VA ?= 1
  endif
endif

ifeq ($(USE_STUB_VA),1)
  VA_CFLAGS += -DKOSM_VDEC_USE_STUB_VA
endif

all: kosm_drv_video.so kosm_vdec_cli

kosm_drv_video.so: kosm_drv_video.c kosm_vdec_proto.h kosm_vdec_bitstream.h kosm_vdec_io.h kosm_vdec_surface.h va_compat.h
	$(CC) $(CFLAGS_BASE) $(VA_CFLAGS) $(LDFLAGS_SO) kosm_drv_video.c -o $@

kosm_vdec_cli: kosm_vdec_cli.c kosm_vdec_proto.h
	$(CC) $(CFLAGS_BASE) kosm_vdec_cli.c -o $@

check: all
	./kosm_vdec_cli --help 2>/dev/null || true

install: all
	install -d $(DESTDIR)$(LIBVA_DRIVERS_PATH)
	install -m 0755 kosm_drv_video.so $(DESTDIR)$(LIBVA_DRIVERS_PATH)/kosm_drv_video.so
	install -d $(DESTDIR)$(PREFIX)/bin
	install -m 0755 kosm_vdec_cli $(DESTDIR)$(PREFIX)/bin/kosm_vdec_cli

clean:
	rm -f kosm_drv_video.so kosm_vdec_cli

.PHONY: all check install clean
