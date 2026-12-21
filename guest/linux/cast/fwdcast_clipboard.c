// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
/*
 * Text from the host for the session's clipboard, over the same port as the keys and the pointer.
 *
 * The host sends a text as lines, since a line here is short:
 *   c -          forget what was gathered
 *   c + BASE64   a piece, in order
 *   c = BYTES    the end, and how many bytes the text has
 * When the pieces make a text of that many bytes, it becomes the session's selection through the RemoteDesktop
 * session's clipboard calls, and "c = BYTES" goes back on the port. Anything else gets "c !", so the host knows
 * the text is not there. A guest from before this answers nothing, and the host takes that for a no.
 *
 * Mutter asks for the text when something pastes: it signals SelectionTransfer, and the text is written to the
 * descriptor SelectionWrite gives. The text is kept until the next one, as a paste can come at any time.
 */
#include <gio/gunixfdlist.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include "fwdcast.h"

#define RD "org.gnome.Mutter.RemoteDesktop"
#define RD_SESSION RD ".Session"
/* A megabyte of text, as the host's clipboard passes at most, in base64. */
#define MOST_GATHERED (1400 * 1024)

static GString *gathered;
static GMutex text_lock;
static GBytes *text;
static char *rd_owner;

static void answer(int port, const char *line)
{
    struct pollfd p = { .fd = port, .events = POLLOUT };
    /* Never waits: with nobody on the host's side a write would hold the keys up. */
    if (poll(&p, 1, 0) == 1 && (p.revents & POLLOUT)) {
        if (write(port, line, strlen(line)) < 0) {
            perror("clipboard answer");
        }
    }
}

static void take(int port, size_t bytes)
{
    gsize have = 0;
    guchar *decoded = g_base64_decode(gathered->str, &have);
    g_string_truncate(gathered, 0);
    if (have != bytes || !g_utf8_validate((const char *)decoded, have, NULL)) {
        g_free(decoded);
        answer(port, "c !\n");
        return;
    }
    g_mutex_lock(&text_lock);
    g_clear_pointer(&text, g_bytes_unref);
    text = g_bytes_new_take(decoded, have);
    g_mutex_unlock(&text_lock);

    const char *const types[] = { "text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT", NULL };
    GVariantBuilder o;
    g_variant_builder_init(&o, G_VARIANT_TYPE("a{sv}"));
    g_variant_builder_add(&o, "{sv}", "mime-types", g_variant_new_strv(types, -1));
    GError *e = NULL;
    GVariant *r = g_dbus_connection_call_sync(bus, RD, rd_session, RD_SESSION, "SetSelection", g_variant_new("(a{sv})", &o), NULL,
                                              G_DBUS_CALL_FLAGS_NONE, 5000, NULL, &e);
    if (!r) {
        fprintf(stderr, "fwdcast: SetSelection: %s\n", e->message);
        g_error_free(e);
        answer(port, "c !\n");
        return;
    }
    g_variant_unref(r);
    char said[32];
    snprintf(said, sizeof(said), "c = %zu\n", bytes);
    answer(port, said);
}

void clipboard_line(const char *line, int port)
{
    size_t bytes;
    if (!gathered) {
        gathered = g_string_new(NULL);
    }
    if (!strcmp(line, "c -")) {
        g_string_truncate(gathered, 0);
    } else if (!strncmp(line, "c + ", 4)) {
        if (gathered->len + strlen(line + 4) <= MOST_GATHERED) {
            g_string_append(gathered, line + 4);
        }
    } else if (sscanf(line, "c = %zu", &bytes) == 1) {
        take(port, bytes);
    }
}

/* One paste. A thread of its own, as whoever pastes reads at its own pace. */
static gpointer write_text(gpointer data)
{
    guint32 serial = GPOINTER_TO_UINT(data);
    g_mutex_lock(&text_lock);
    GBytes *mine = text ? g_bytes_ref(text) : NULL;
    g_mutex_unlock(&text_lock);
    GUnixFDList *fds = NULL;
    GVariant *r = mine ? g_dbus_connection_call_with_unix_fd_list_sync(bus, RD, rd_session, RD_SESSION, "SelectionWrite",
                                                                       g_variant_new("(u)", serial), G_VARIANT_TYPE("(h)"),
                                                                       G_DBUS_CALL_FLAGS_NONE, 5000, NULL, &fds, NULL, NULL)
                       : NULL;
    gboolean written = FALSE;
    if (r) {
        gint32 index;
        g_variant_get(r, "(h)", &index);
        int fd = g_unix_fd_list_get(fds, index, NULL);
        gsize size;
        const char *bytes = g_bytes_get_data(mine, &size);
        written = fd >= 0;
        while (written && size) {
            ssize_t n = write(fd, bytes, size);
            if (n <= 0) {
                written = FALSE;
                break;
            }
            bytes += n;
            size -= n;
        }
        if (fd >= 0) {
            close(fd);
        }
        g_variant_unref(r);
        g_object_unref(fds);
    }
    g_dbus_connection_call(bus, RD, rd_session, RD_SESSION, "SelectionWriteDone", g_variant_new("(ub)", serial, written), NULL,
                           G_DBUS_CALL_FLAGS_NONE, -1, NULL, NULL, NULL);
    g_clear_pointer(&mine, g_bytes_unref);
    return NULL;
}

static void on_transfer(GDBusConnection *c, const char *sender, const char *path, const char *iface, const char *signal, GVariant *args,
                        gpointer data)
{
    const char *type;
    guint32 serial;
    if (g_strcmp0(sender, rd_owner)) {
        return;
    }
    g_variant_get(args, "(&su)", &type, &serial);
    g_thread_unref(g_thread_new("paste", write_text, GUINT_TO_POINTER(serial)));
}

/* After the session has started. A shell that has no clipboard calls leaves every text refused. */
void clipboard_start(void)
{
    GError *e = NULL;
    GVariant *r = g_dbus_connection_call_sync(bus, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetNameOwner",
                                              g_variant_new("(s)", RD), NULL, G_DBUS_CALL_FLAGS_NONE, 5000, NULL, NULL);
    if (r) {
        g_variant_get(r, "(s)", &rd_owner);
        g_variant_unref(r);
    }
    g_dbus_connection_signal_subscribe(bus, rd_owner, RD_SESSION, "SelectionTransfer", rd_session, NULL, G_DBUS_SIGNAL_FLAGS_NONE, on_transfer,
                                       NULL, NULL);
    GVariantBuilder o;
    g_variant_builder_init(&o, G_VARIANT_TYPE("a{sv}"));
    r = g_dbus_connection_call_sync(bus, RD, rd_session, RD_SESSION, "EnableClipboard", g_variant_new("(a{sv})", &o), NULL,
                                    G_DBUS_CALL_FLAGS_NONE, 5000, NULL, &e);
    if (!r) {
        fprintf(stderr, "fwdcast: no clipboard: %s\n", e->message);
        g_error_free(e);
        return;
    }
    g_variant_unref(r);
}
