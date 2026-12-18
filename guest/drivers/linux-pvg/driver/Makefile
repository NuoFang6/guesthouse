# SPDX-License-Identifier: GPL-2.0
obj-m := pvg.o
ifeq ($(CONFIG_ARM64),y)
obj-m += pvg_nowfe.o
endif
pvg-y := pvg_pci.o pvg_debugfs.o pvg_kms.o pvg_hotplug.o pvg_flip.o pvg_surface.o pvg_gem.o \
	pvg_ioctls.o pvg_events.o pvg_kosm.o pvg_kosm_file.o pvg_kosm_wait.o pvg_kosm_pieces.o \
	pvg_kosm_hostmem.o pvg_kosm_display.o pvg_kosm_surface.o pvg_kosm_scanout.o
# The interface for programs is beside the driver, and includes DRM's own as
# programs do.
ccflags-y += -I$(src)/../uapi -I$(srctree)/include/uapi/drm
# kosm_protocol.h is Mesa's copy byte for byte: under __KERNEL__ it takes
# <linux/types.h> and <linux/stddef.h>.
# Newer kernels call DRM's atomic state struct drm_atomic_commit (pvg_kms.c).
ccflags-y += $(if $(shell grep -s "^struct drm_atomic_commit {" $(srctree)/include/drm/drm_atomic.h),-DPVG_DRM_ATOMIC_COMMIT)
# Linux 6.15+ adds a bool flip parameter to drm_plane_helper_funcs.atomic_async_check.
ccflags-y += $(if $(shell grep -A2 '(\*atomic_async_check)' $(srctree)/include/drm/drm_modeset_helper_vtables.h 2>/dev/null | grep -s 'bool flip'),-DPVG_DRM_ASYNC_CHECK_FLIP)
# Match the per-CPU queue used by schedule_delayed_work on both sides of
# the system_wq rename. New kernels warn when work uses the old queue.
ccflags-y += $(if $(shell grep -s 'extern .*\*system_percpu_wq;' $(srctree)/include/linux/workqueue.h),-DPVG_SYSTEM_WQ=system_percpu_wq,-DPVG_SYSTEM_WQ=system_wq)
# What debugfs' info says of the build: the package's version, from
# version.txt beside the sources or else from DKMS's folder
# (.../pvg/VERSION/build/driver), and the start of a SHA-256 of the sources,
# which tells one build from another.
pvg-dir := $(realpath $(src))
pvg-version := $(or $(shell cat $(pvg-dir)/../package/version.txt 2>/dev/null),$(notdir $(patsubst %/build/driver,%,$(pvg-dir))))
pvg-source := $(shell cat $(pvg-dir)/*.c $(pvg-dir)/*.h $(pvg-dir)/../uapi/*.h 2>/dev/null | sha256sum | cut -c1-16)
ccflags-y += -DPVG_VERSION='"$(pvg-version)"' -DPVG_SOURCE='"$(pvg-source)"'
