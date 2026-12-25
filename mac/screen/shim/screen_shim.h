/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#ifndef GH_SCREEN_SHIM_H
#define GH_SCREEN_SHIM_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <IOSurface/IOSurfaceRef.h>

typedef enum {
    GH_FMT_BGRA8 = 0,
    GH_FMT_PQ10 = 1,
    GH_FMT_RGHA16F = 2,
} GHPixelFormat;

typedef enum {
    GH_CURSOR_SYSTEM_DEFAULT = 0,
    GH_CURSOR_HIDDEN = 1,
    GH_CURSOR_GUEST_HARDWARE = 2,
} GHCursorAppearance;

typedef struct {
    void *ctx;
    void (*on_mouse_move)(void *ctx, double x, double y, double vw, double vh);
    void (*on_mouse_move_fast)(void *ctx, double x, double y, double vw, double vh);
    void (*on_mouse_button)(void *ctx, int button, bool down);
    void (*on_mouse_motion)(void *ctx, double dx, double dy);
    void (*on_scroll)(void *ctx, double dx, double dy, bool precise, uint32_t gesture);
    void (*on_key)(void *ctx, uint16_t code, bool down, bool is_repeat);
    void (*on_flags_changed)(void *ctx, uint16_t code, uint64_t modifier_flags);
    bool (*on_key_equivalent)(void *ctx, uint16_t code, uint64_t modifier_flags, const char *key_lower);
    void (*on_capture_keyboard)(void *ctx);
    void (*on_release_keyboard)(void *ctx, bool resigning);
    void (*on_toggle_pointer)(void *ctx);
    void (*on_pointer_inside)(void *ctx, bool inside, double x, double y);
    void (*on_live_resize)(void *ctx, bool resizing);
    void (*on_fullscreen_changed)(void *ctx, bool fullscreen);
    void (*on_window_key_changed)(void *ctx, bool is_key);
    void (*on_size_settled)(void *ctx, double width, double height, int refresh_hz, double scale);
    void (*on_drop_files)(void *ctx, const char *paths_json);
    void (*on_send_clipboard)(void *ctx);
    void (*on_visible)(void *ctx, bool visible);
    void (*on_release_leaving)(void *ctx);
    void (*on_send_keys_index)(void *ctx, int index);
    void (*on_shut_down)(void *ctx);
    void (*on_resources_visible)(void *ctx, bool visible);
    void (*on_toggle_stats)(void *ctx);
    void (*on_start_machine)(void *ctx);
    void (*on_continue_machine)(void *ctx);
    void (*on_report_problem)(void *ctx);
    void (*on_open_preferences)(void *ctx);
    void (*on_capture_device)(void *ctx, bool camera);
    void (*on_volume_panel)(void *ctx, bool visible);
    void (*on_output_gain)(void *ctx, int level, bool muted);
    void (*on_output_retry)(void *ctx);
    void (*on_will_terminate)(void *ctx);
    char *(*app_pins)(const char *folder); // JSON, freed by the caller.
    void (*on_app_targets)(void *ctx, bool visible);
} GHScreenCallbacks;

typedef struct GHScreenUI GHScreenUI;

void gh_screen_app_run(double quit_after_secs, void (*on_ready)(void *), void *ctx);
void gh_screen_app_terminate(void);

GHScreenUI *gh_screen_ui_create(const char *title, const char *subtitle, const char *defaults_suite, GHScreenCallbacks cb, bool hidden);
void gh_screen_ui_destroy(GHScreenUI *ui);
void gh_screen_ui_set_media_state(GHScreenUI *ui, bool camera, bool enabled, bool pending, const char *notice);
void gh_screen_ui_set_volume(GHScreenUI *ui, int level, bool muted, const char *notice);
void gh_screen_ui_set_title_subtitle(GHScreenUI *ui, const char *title, const char *subtitle);
void gh_screen_ui_set_empty(GHScreenUI *ui, bool show_empty, const char *msg, int action_kind, bool action_enabled);
void gh_screen_ui_set_capture_badge(GHScreenUI *ui, bool captured, bool pointer_taken, const char *system_name);
void gh_screen_ui_set_pointer_note(GHScreenUI *ui, const char *note_or_null);
void gh_screen_ui_set_viewer_pill(GHScreenUI *ui, const char *text_or_null);
void gh_screen_ui_set_stats(GHScreenUI *ui, bool visible, const char *text_or_empty);
typedef struct {
    uint64_t cpu_busy, cpu_total, memory_used, memory_total;
    double gpu_percent;
} GHHostResources;

void gh_screen_host_resources(GHHostResources *out);
void gh_screen_ui_set_resource_readings(GHScreenUI *ui, const char *mac_gpu, const char *guest_gpu,
    const char *mac_cpu, const char *guest_cpu, const char *mac_ram, const char *guest_ram, int fps);

void gh_screen_ui_set_toolbar_state(
    GHScreenUI *ui,
    bool has_input,
    bool pointer_taken,
    bool running,
    bool stats_on,
    bool sound
);
void gh_screen_ui_set_send_keys(GHScreenUI *ui, const char *titles_tsv);
void gh_screen_ui_wake_display_link(GHScreenUI *ui);
void gh_screen_ui_query_view_metrics(GHScreenUI *ui, double *width, double *height, int *refresh_hz, double *scale);
void gh_screen_ui_enter_fullscreen(GHScreenUI *ui, const char *monitor_name);
void gh_screen_ui_alert(GHScreenUI *ui, const char *title, const char *message);
void gh_screen_ui_capture_pointer(GHScreenUI *ui, bool take);
void gh_screen_ui_set_cursor(
    GHScreenUI *ui,
    int appearance,
    uint32_t width,
    uint32_t height,
    uint32_t hot_x,
    uint32_t hot_y,
    double point_scale,
    const uint8_t *bgra_or_null,
    size_t bgra_len
);
void gh_screen_ui_make_first_responder(GHScreenUI *ui, bool capture);

typedef struct {
    bool fullscreen;
    bool metal_active;
    bool opaque;
    bool edr_active;
    bool scale_1to1;
    uint32_t visible_overlays;
    uint32_t drawables;
    bool vsync;
    bool metal_cursor;
    bool ready;
    float edr_headroom;
    float edr_potential;
} GHDirectDisplayState;

void gh_screen_ui_direct_display_state(GHScreenUI *ui, uint32_t pic_w, uint32_t pic_h, GHDirectDisplayState *out);
void gh_screen_presenter_set_metal_cursor(GHScreenUI *ui, bool enabled);
void gh_screen_presenter_set_cursor_glyph(
    GHScreenUI *ui, uint32_t width, uint32_t height, uint32_t hot_x, uint32_t hot_y,
    const uint8_t *bgra, size_t len);
void gh_screen_presenter_set_cursor_state(GHScreenUI *ui, int32_t x, int32_t y, bool shown);
uint32_t gh_screen_metal_drawable_count(void);
bool gh_screen_metal_vsync_enabled(void);

GHPixelFormat gh_screen_detect_surface_format(IOSurfaceRef surface);
bool gh_screen_presenter_set_shared_event(GHScreenUI *ui, void *retained_shared_event);
GHPixelFormat gh_screen_presenter_update_slots(
    GHScreenUI *ui,
    uint32_t generation,
    uint32_t width,
    uint32_t height,
    uint32_t count,
    IOSurfaceRef const *surfaces
);
void gh_screen_presenter_clear_slots(GHScreenUI *ui);
void gh_screen_presenter_clear(GHScreenUI *ui);
bool gh_screen_presenter_present_layer(GHScreenUI *ui, IOSurfaceRef surface, GHPixelFormat format);
typedef struct {
    uint64_t stream;
    uint64_t sequence;
    void (*notify)(void *ctx, uint64_t host_time, uint64_t stream, uint64_t sequence, double presented_secs);
} GHScreenPresented;

bool gh_screen_presenter_present_metal(
    GHScreenUI *ui,
    uint32_t generation,
    uint32_t slot,
    uint64_t wait_value,
    bool *missing_event,
    uint64_t host_time,
    void (*on_completed)(void *ctx, uint32_t gen, uint32_t slot),
    const GHScreenPresented *on_presented,
    void *cb_ctx
);

/* XPC link to com.ruxn.guesthouse.agent */
typedef void (*gh_screen_xpc_line_cb)(void *ctx, const char *line);
typedef void (*gh_screen_xpc_close_cb)(void *ctx);
typedef void (*gh_screen_xpc_event_cb)(void *ctx, void *retained_shared_event);

void *gh_screen_xpc_open(gh_screen_xpc_line_cb on_line, gh_screen_xpc_close_cb on_close, void *ctx);
void gh_screen_xpc_send(void *xpc, const char *line);
void gh_screen_xpc_fetch_sync_event(void *xpc, const char *service, gh_screen_xpc_event_cb cb, void *ctx);
void gh_screen_xpc_close(void *xpc);

/* Preferences, pasteboard, process/bundle helpers */
bool gh_screen_is_signed_build(void);
bool gh_screen_activate_pid(int32_t pid, const char *bundle_id);
bool gh_screen_open_main_app(const char *app_bundle_path);
void gh_screen_dispatch_main_async(void (*fn)(void *ctx), void *ctx);
void gh_screen_dispatch_after_secs(double secs, void (*fn)(void *ctx), void *ctx);

bool gh_screen_prefs_bool(const char *suite_or_null, const char *key, bool fallback);
void gh_screen_prefs_set_bool(const char *suite_or_null, const char *key, bool value);
int gh_screen_prefs_int(const char *suite_or_null, const char *key, int fallback);
char *gh_screen_prefs_string(const char *suite_or_null, const char *key, const char *fallback);
char *gh_screen_bundle_wording_path(void);

int64_t gh_screen_pasteboard_change_count(void);
unsigned gh_screen_board_formats(void);
uint8_t *gh_screen_read_item(bool rich, bool images, bool imageOnly, int *kind, size_t *len);
bool gh_screen_put_item(int kind, const uint8_t *bytes, size_t len);
void gh_screen_confirm_files(GHScreenUI *ui, int64_t change);
uint64_t gh_screen_drag_id(GHScreenUI *ui);
bool gh_screen_drag_outside(GHScreenUI *ui, uint64_t drag);
bool gh_screen_receive_files(GHScreenUI *ui, const char *json, uint64_t drag);
int gh_screen_test_pasteboard(void);
bool gh_screen_pasteboard_set_string(const char *text);

/* Native self-tests called by Rust cargo test */
int gh_screen_test_rgha_edr_and_metal(void);
int gh_screen_test_cursor_builder(void);
int gh_screen_test_fast_input(void);

#endif
