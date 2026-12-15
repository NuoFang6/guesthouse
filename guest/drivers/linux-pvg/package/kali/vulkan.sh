# SPDX-License-Identifier: GPL-2.0-or-later
# Usage: sourced by the login shell or Xsession before starting the desktop.
# With both KosmicKrisp and Lavapipe enumerated, the loader advertises
# KHR_display but cannot dispatch its queries to the software device.
# Let Mesa expose just its preferred device. Keep loader overrides usable
# by individual programs, including software-only Vulkan applications.
if [ -z "${VK_DRIVER_FILES+x}${VK_ICD_FILENAMES+x}${VK_ADD_DRIVER_FILES+x}" ] &&
   [ -z "${VK_LOADER_DRIVERS_SELECT+x}${VK_LOADER_DRIVERS_DISABLE+x}" ] &&
   [ -z "${MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE+x}${MESA_VK_DEVICE_SELECT+x}${DRI_PRIME+x}" ] &&
   [ "${LIBGL_ALWAYS_SOFTWARE:-0}" = 0 ] &&
   [ -r /usr/share/vulkan/icd.d/guesthouse_kosm.aarch64.json ] &&
   [ -r /opt/kosm-mesa/lib/libvulkan_kosmickrisp.so ] &&
   [ -d /sys/bus/pci/drivers/pvg ] &&
   (grep -qsx up /sys/bus/pci/drivers/pvg/*/kosm) 2>/dev/null; then
	export MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE=1
fi
