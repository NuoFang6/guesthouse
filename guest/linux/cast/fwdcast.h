/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0 */
/* What fwdcast's parts share: the session bus and the RemoteDesktop session the input goes to. */
#ifndef FWDCAST_H
#define FWDCAST_H
#include <gio/gio.h>

extern GDBusConnection *bus;
extern char *rd_session;

/* fwdcast_clipboard.c */
void clipboard_start(void);
/* A line that starts with 'c'. `port` is the input port, where the answer to a finished text goes. */
void clipboard_line(const char *line, int port);
#endif
