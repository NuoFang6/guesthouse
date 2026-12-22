/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#ifndef GH_MAC_BRIDGE_H
#define GH_MAC_BRIDGE_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Signing & bundle metadata */
bool gh_mac_is_signed_build(void);
void gh_mac_bundle_info(char *version_buf, int version_cap,
                        char *build_buf, int build_cap,
                        char *bundle_buf, int bundle_cap,
                        char *exe_buf, int exe_cap);
bool gh_mac_launched_as_login_item(void);

/* Keychain (com.ruxn.guesthouse.guest-account[.test]) */
bool gh_mac_keychain_save(const char *service, const char *account, const char *label, const char *password);
char *gh_mac_keychain_read(const char *service, const char *account);
void gh_mac_keychain_delete(const char *service, const char *account);

/* Shared NSUserDefaults synced with guesthouse-screen */
bool gh_mac_defaults_get_bool(const char *suite, const char *key, bool fallback);
void gh_mac_defaults_set_bool(const char *suite, const char *key, bool value);
char *gh_mac_defaults_get_string(const char *suite, const char *key);
void gh_mac_defaults_set_string(const char *suite, const char *key, const char *value);
int64_t gh_mac_defaults_get_int(const char *suite, const char *key, int64_t fallback);
void gh_mac_defaults_set_int(const char *suite, const char *key, int64_t value);
char *gh_mac_defaults_get_string_array(const char *suite, const char *key);
void gh_mac_defaults_set_string_array(const char *suite, const char *key, const char *json_array);

/* Metal GPU telemetry */
bool gh_mac_metal_gpu_info(char *name_buf, int name_cap, uint64_t *budget_out, uint64_t *alloc_out);

/* Display & desktop helpers */
char *gh_mac_screen_names(void);
void gh_mac_show_in_finder(const char *path);
bool gh_mac_move_to_trash(const char *path);
void gh_mac_open_url(const char *url);
void gh_mac_activate_app(void);
void gh_mac_request_redraw(void);
void gh_mac_set_window_blur(int blur_radius);
void gh_mac_notify(const char *identifier, const char *title, const char *body);
void gh_mac_set_menu_bar_items(bool show, const char *json_items,
                               void (*on_action)(void *ctx, const char *kind, const char *id),
                               void *ctx);

/* Synchronous Quit confirmation sheet: 0=cancel, 1=keep, 2=shutdown, 3=keep+remember, 4=shutdown+remember */
int gh_mac_quit_confirm(int running_count);

/* XPC & SMAppService bridge to guesthouse-agent */
typedef void (*gh_xpc_line_cb)(void *ctx, const char *line);
typedef void (*gh_xpc_close_cb)(void *ctx);

void *gh_mac_xpc_connect(gh_xpc_line_cb on_line, gh_xpc_close_cb on_close, void *ctx);
void gh_mac_xpc_send(void *conn, const char *line);
int32_t gh_mac_xpc_peer_pid(void *conn);
void gh_mac_xpc_close(void *conn);
/* 1 when macOS can check process `pid` against the agent's signing rule and it passes. */
int gh_mac_agent_checks_out(int32_t pid);

/* SMAppService status: 0=ready, 1=needs_approval, 2=failed */
int gh_mac_sm_register_agent(char *err_buf, int err_cap);
bool gh_mac_sm_unregister_agent(char *err_buf, int err_cap);

void gh_mac_free(char *ptr);

#ifdef __cplusplus
}
#endif

#endif
