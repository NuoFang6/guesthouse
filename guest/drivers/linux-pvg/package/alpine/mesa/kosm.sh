# SPDX-License-Identifier: GPL-2.0-or-later
# Alpine's Xsession sources /etc/profile before starting the desktop.
# Keep the normal loader and the user's settings on a fallback boot.
if [ -z "${MESA_LOADER_DRIVER_OVERRIDE+x}" ] && [ -r /usr/lib/dri/zink_dri.so ]; then
	for _kosm_render in /sys/class/drm/renderD*; do
		if [ -r "$_kosm_render/device/kosm" ] &&
			[ "$(cat "$_kosm_render/device/kosm")" = up ] &&
			[ -r "/dev/dri/${_kosm_render##*/}" ] &&
			[ -w "/dev/dri/${_kosm_render##*/}" ]; then
			export MESA_LOADER_DRIVER_OVERRIDE=zink
			break
		fi
	done
	unset _kosm_render
fi
