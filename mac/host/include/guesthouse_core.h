/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
/* The C interface of Guesthouse's Mac core, written by hand to match core/src/lib.rs. */

#ifndef GUESTHOUSE_CORE_H
#define GUESTHOUSE_CORE_H

#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>

/* The core's version, such as "0.1.0". Static: do not free it. */
const char *guesthouse_core_version(void);

/* The default machines folder, ~/Library/Application Support/Guesthouse/Machines, or NULL when
 * HOME is not set. Free it with guesthouse_string_free. */
char *guesthouse_machines_folder(void);

/* Lists the machines in `folder`, or in ~/Library/Application Support/Guesthouse/Machines when
 * `folder` is NULL. Returns JSON, {"machines": [...], "skipped": [...]} or {"error": "..."}.
 * Free it with guesthouse_string_free. */
char *guesthouse_machine_list(const char *folder);

/* Finds the program `tool` ("qemu", "rmhost", "pvg-host" or "share") to run. `setting` is what
 * Settings holds (NULL or empty for nothing), `bundled` where the app bundle keeps its own copy (NULL for none). Returns
 * JSON, {"path", "source", "why"} (source: setting, environment, bundled or lab) or
 * {"error": "..."}. With signed_build (the app's code carries a Developer ID signature) only
 * `bundled` is looked at. */
char *guesthouse_tool_locate(const char *tool, const char *setting, const char *bundled, bool signed_build);

/* Adding a machine. `request` is JSON: name, cores, memory_mb, disk, firmware_code,
 * firmware_vars, host_memory_mb, host_cores. _check answers
 * {"problems": [...]} (empty when it can be made); _create makes it and answers {"id": "..."}
 * or {"problems": [...]}, and may take long when the files cannot be cloned. */
char *guesthouse_machine_check(const char *request);
char *guesthouse_machine_create(const char *request);

/* Changes a stopped machine's processors and memory: `request` is JSON, {"cores", "memory_mb",
 * "host_cores", "host_memory_mb"}. Answers {"ok": true} or {"problems": [...]}. */
char *guesthouse_machine_set_hardware(const char *id, const char *request);

/* Grows stopped machine `id`'s raw disk image to `size_gb` GiB.
 * Answers {"ok": true, "size_bytes": N} or {"error": "..."}. */
char *guesthouse_machine_grow_disk(const char *id, uint64_t size_gb);

/* Machine `id`'s snapshots, oldest first: {"snapshots": [{"id", "name", "taken", "own_bytes"}],
 * "most": N, "longest_name": N}, `taken` in seconds since 1970 and `own_bytes` what deleting one
 * frees (null where the volume doesn't say), or {"error": "..."}. */
char *guesthouse_snapshot_list(const char *id);

/* Takes a snapshot of stopped machine `id` called `name`, as APFS clones of its disk and firmware
 * settings. {"ok": true, "id": N} or {"error": "..."}. */
char *guesthouse_snapshot_take(const char *id, const char *name);

/* Puts stopped machine `id` back as its snapshot `snapshot` has it. {"ok": true} or {"error"}. */
char *guesthouse_snapshot_go_back(const char *id, uint64_t snapshot);

/* Deletes machine `id`'s snapshot `snapshot`. {"ok": true} or {"error": "..."}. */
char *guesthouse_snapshot_delete(const char *id, uint64_t snapshot);

/* Makes a bug report and writes it in the Reports folder, without sending it. `request` is JSON
 * ({"machine", "kind", "description", "contact", "include_serial", "machine_running",
 * "app_version", "driver_version"}, each optional). Answers {"archive", "folder", "files",
 * "missing", "notes", "summary", "summary_header", "bytes", "warning"} or {"error"}. */
char *guesthouse_report_prepare(const char *request);

/* Sends a report made by guesthouse_report_prepare. Only for the Send button, after the person
 * has seen what is in it. Answers {"id", "issue_link"} or {"error"}. */
char *guesthouse_report_send(const char *archive, const char *summary_header, const char *summary_json);

/* Where new issues are opened: {"page": "..."}. */
char *guesthouse_report_issue_page(void);

/* Looks once for a newer Mac release (the shared update check): {"state": "newer", "version",
 * "where"}, {"state": "latest"} or {"state": "cant_tell"}. With `nightly` it reads the nightly
 * build's file, not the release's. May wait for the network, so not on the main thread.
 * Downloads nothing. */
char *guesthouse_update_check(const char *current, bool nightly);

/* Whether machine `id`'s graphics driver is the released one: {"state": "unknown"|"current"} or
 * {"state": "old", "reported", "released"} or {"state": "missing", "released"}. */
char *guesthouse_driver_state(const char *id);

/* Keeps the driver version machine `id` reported: {"ok": true} or {"error"}. */
char *guesthouse_driver_record(const char *id, const char *version);

/* What machine `id`'s page shows about its graphics driver after the install: {"installed",
 * "published" (each a version or null), "offers": [{"action", "title", "enabled", "reason"}],
 * "pending": null | {"action", "version", "stage": "waiting"|"restart"}, "message", "command"}.
 * `running` is whether its process is or may be there; when it is not, a request whose result is
 * in is ended and its stick taken off. */
char *guesthouse_driver_update_status(const char *id, bool running);

/* Asks for `action` ("install", "update" or "reinstall") on machine `id`: downloads and checks the
 * newest package and attaches it on a stick to the next start. {"ok": true, "version"} or
 * {"error"}. Downloads, so not on the main thread. */
char *guesthouse_driver_update_ask(const char *id, const char *action, bool running);

/* Takes machine `id`'s waiting request back: {"ok": true} or {"error"}. */
char *guesthouse_driver_update_cancel(const char *id, bool running);

/* Looks at the file site for the newest driver for machine `id`'s guest and keeps its version:
 * {"version"} or {"error"}. Waits for the network, so not on the main thread. */
char *guesthouse_driver_update_look(const char *id);

/* Judges one check before a start or a new machine from facts the app read (memory against other
 * machines and what is free now, disk against what it can grow by, advice for a new machine).
 * `request` is JSON with "check" and its numbers; the answer is {"problem": null|{...}},
 * {"warning": ...} or {"error"}. */
char *guesthouse_start_check(const char *request);

/* Answers one rule of a machine's page: "rule" is next_step, is_alive, can_force_off,
 * can_open_screen, can_start, shows_install or start_check_order, with that rule's facts; the
 * answer is {"step"}, {"yes"}, {"order"} or {"error"}. States are the shared names. */
char *guesthouse_rule(const char *request);

/* Records the pixels, scaling (100 or 200) and refresh rate (`refresh_hz`, 0 for 60 Hz)
 * machine `id`'s screen should have to fill its window, and for a running machine sends it to
 * the graphics process as its display mode, at most one a second, the last one
 * winning. May wait a second or more: call it off the main thread. {"ok": true, "applied": true,
 * "mode": "WxH@R"} when the graphics process took it, {"ok": true, "applied": false, "why": "..."}
 * when nothing was sent, {"error": "..."}. */
char *guesthouse_machine_set_wanted_screen(const char *id, uint32_t width_px, uint32_t height_px,
                                           uint32_t scaling_percent, uint32_t refresh_hz);

/* Asks machine `id`'s graphics process for its status over its control socket: the numbers of
 * its line as JSON ({"published", "refused", ...}) or {"error": "..."}. */
char *guesthouse_graphics_status(const char *id);

/* Renames machine `id` (its folder's name). Answers {"ok": true} or {"error": "..."}. */
char *guesthouse_machine_rename(const char *id, const char *name);

/* Allows or forbids viewing machine `id`'s screen from other devices (its `allow_remote_view`),
 * choosing a port the first time. Answers {"port": N} or {"error": "..."}. Nothing listens
 * because of this alone: the agent shares the screen of a running machine. */
char *guesthouse_machine_set_remote_view(const char *id, bool on);

/* Turns sharing copied text with machine `id` on or off (its `clipboard`, off unless turned on).
 * Answers {"ok": true} or {"error": "..."}. The core passes no text while it is off. */
char *guesthouse_machine_set_clipboard(const char *id, bool on);

/* Whether sharing copied text with machine `id` is on. */
bool guesthouse_machine_clipboard_shared(const char *id);

/* Turns the sound of machine `id` on or off (its `sound`, on unless turned off). Answers
 * {"ok": true} or {"error": "..."}. A running machine keeps its sound as it started. */
char *guesthouse_machine_set_sound(const char *id, bool on);

/* Whether the sound of machine `id` is on. */
bool guesthouse_machine_sound(const char *id);

/* Turns starting machine `id` when Guesthouse opens at login on or off (`start_with_pc`).
 * Answers {"ok": true} or {"error": "..."}. */
char *guesthouse_machine_set_start_with_pc(const char *id, bool on);

/* Turns local MCP control of machine `id` (`allow_mcp`, off by default) on or off.
 * Answers {"ok": true} or {"error": "..."}. */
char *guesthouse_machine_set_allow_mcp(const char *id, bool on);

/* Sets machine `id`'s shared folder and read-only mode (NULL or empty `folder` clears it).
 * Answers {"ok": true} or {"error": "..."}. */
char *guesthouse_machine_set_shared_folder(const char *id, const char *folder, bool read_only);

/* Checks whether `folder` can be safely shared with a guest.
 * Answers {"problem": null | "..."} or {"error": "..."}. */
char *guesthouse_share_folder_problem(const char *folder);

/* Duplicates stopped machine `id` under `name`. If `throwaway_copy` is true, marks it to delete
 * itself when stopped. Answers {"id": "..."} or {"error": "..."}. */
char *guesthouse_machine_duplicate(const char *id, const char *name, bool throwaway_copy);

/* Turns throwaway mode on or off for stopped machine `id`. Answers {"ok": true} or {"error": "..."}. */
char *guesthouse_machine_set_throwaway(const char *id, bool on);

/* Exports stopped machine `id` into a `.guesthouse` archive at `destination`.
 * Answers {"ok": true} or {"error": "..."}. */
char *guesthouse_machine_export(const char *id, const char *destination);

/* Imports a `.guesthouse` archive, using `name_override` and fallback `firmware_dir` when non-null.
 * Answers {"id": "..."} or {"error": "..."}. */
char *guesthouse_machine_import(const char *archive, const char *name_override, const char *firmware_dir);

/* Enables or disables automatic pre-change snapshots for machine `id`.
 * Answers {"ok": true} or {"error": "..."}. */
char *guesthouse_machine_set_auto_snapshot(const char *id, bool on);

/* Returns {"snapshot": {...}|null} for machine `id`'s latest automatic snapshot, or {"error": "..."}. */
char *guesthouse_machine_latest_auto_snapshot(const char *id);

/* Creates a sparse raw extra disk of `size_gb` GiB (`disk_folder` and `label` may be NULL)
 * and attaches it to stopped machine `id`. Answers {"disk": {...}} or {"error": "..."}. */
char *guesthouse_machine_extra_disk_create(const char *id, uint64_t size_gb,
                                           const char *disk_folder, const char *label);

/* Attaches existing raw disk `path` to stopped machine `id` (`label` may be NULL).
 * Answers {"disk": {...}} or {"error": "..."}. */
char *guesthouse_machine_extra_disk_attach(const char *id, const char *path, bool read_only, const char *label);

/* Detaches the extra disk at `index` from stopped machine `id`, optionally deleting owned files.
 * Answers {"ok": true} or {"error": "..."}. */
char *guesthouse_machine_extra_disk_detach(const char *id, uint32_t index, bool delete_file);

/* Validates and saves `network_json` for stopped machine `id`.
 * Answers {"ok": true}, {"problems": [...]}, or {"error": "..."}. */
char *guesthouse_machine_set_network(const char *id, const char *network_json);

/* Returns {"interfaces": [...]} listing active non-loopback host interfaces for bridging. */
char *guesthouse_network_interfaces(void);

/* Returns {"mac": "52:54:00:..."} with a fresh unused unicast MAC address. */
char *guesthouse_network_new_mac(void);

/* Phase 4 guest channel, file transfer, idle detection, remote/account updates, Lean Windows,
 * and Defender scan exclusions. All returned strings must be freed with guesthouse_string_free. */
char *guesthouse_guest_ping(const char *id);
char *guesthouse_guest_drop_files(const char *id, const char *paths_json);
char *guesthouse_guest_idle(const char *id);
char *guesthouse_guest_set_remote_access(const char *id, int32_t remote_desktop, int32_t ssh);
char *guesthouse_guest_account(const char *id, const char *action, const char *account, const char *password);
char *guesthouse_machine_lean_status(const char *id);
char *guesthouse_machine_apply_lean(const char *id);
char *guesthouse_machine_scan_exclusions(const char *id);
char *guesthouse_machine_set_scan_exclusions(const char *id, const char *folders_json);

/* Phase 5 USB passthrough, virtual TPM 2.0 / Secure Boot, and host/VM GPU & memory telemetry.
 * All returned strings must be freed with guesthouse_string_free. */
char *guesthouse_usb_list(const char *id);
char *guesthouse_usb_attach(const char *id, uint16_t vendor_id, uint16_t product_id, const char *device_id);
char *guesthouse_usb_detach(const char *id, const char *device_id);
char *guesthouse_machine_security_status(const char *id);
char *guesthouse_machine_set_security(const char *id, bool tpm, bool secure_boot);
char *guesthouse_telemetry(void);

/* Frees a string the core returned. NULL is allowed. */
void guesthouse_string_free(char *text);

/* A machine's input, sent to its QMP socket as input-send-event. Opaque. Use a handle from one
 * thread at a time. No call waits on QEMU; input sent while QEMU is not there is dropped. */
/* USB microphone. A successful open owns a private PCM connection for this viewer.
   Send mono S16LE samples at 48 kHz on a serial queue. Close once after the last write.
   Errors from open/close are released with guesthouse_string_free. */
typedef struct GuesthouseMicrophone GuesthouseMicrophone;
GuesthouseMicrophone *guesthouse_mic_open(const char *id, char **error);
bool guesthouse_mic_write(GuesthouseMicrophone *mic, const uint8_t *bytes, size_t count);
char *guesthouse_mic_close(GuesthouseMicrophone *mic);

/* Each write sends one complete 640 x 480 YUY2 frame (614400 bytes).
 * A failed transport write requires closing the handle before reconnecting. */
typedef struct GuesthouseCamera GuesthouseCamera;
GuesthouseCamera *guesthouse_camera_open(const char *id, char **error);
bool guesthouse_camera_write(GuesthouseCamera *camera, const uint8_t *bytes, size_t count);
char *guesthouse_camera_close(GuesthouseCamera *camera);

typedef struct GuesthouseInput GuesthouseInput;

/* Starts sending input to the QMP socket at `path`, which need not exist yet: it is tried
 * every second. NULL when `path` is NULL or not UTF-8. Close it with guesthouse_input_close. */
GuesthouseInput *guesthouse_input_open(const char *path);

/* The pointer is at (x, y) in a view of view_width by view_height, from its top left, showing
 * a picture of picture_width by picture_height fitted inside it with bars. */
void guesthouse_input_pointer(GuesthouseInput *input, double x, double y,
                              double view_width, double view_height,
                              double picture_width, double picture_height);

/* Button `number` (0 left, 1 right, 2 middle, 3 side, 4 extra) went down or up. */
void guesthouse_input_button(GuesthouseInput *input, uint32_t number, bool down);

/* A scroll, in points when `precise` (a trackpad) and in lines when not (a mouse wheel).
   `gesture` is 1 when a gesture begins, 2 when it (or its momentum) ends, 0 otherwise. */
void guesthouse_input_scroll(GuesthouseInput *input, double dx, double dy, bool precise, uint32_t gesture);

/* The key with macOS key code `code` (NSEvent.keyCode) went down or up. */
void guesthouse_input_key(GuesthouseInput *input, uint16_t code, bool down);

/* The modifier key `code` changed (flagsChanged), and its kind of modifier is now on or off. */
void guesthouse_input_modifier(GuesthouseInput *input, uint16_t code, bool flag_on);

/* Whether the machine has the mouse the pointer is taken with (a machine's second pointer,
 * for games): false until QEMU has said which pointers it has, and for a machine started without
 * one. */
bool guesthouse_input_has_mouse(const GuesthouseInput *input);

/* The window took the pointer for the guest (`taken`), or gave it back. While it is taken, motion
 * goes to the machine's mouse as how far it moved (guesthouse_input_motion), buttons and the wheel
 * go with it, and guesthouse_input_pointer is dropped. Returns whether the pointer is taken
 * afterwards: never for a machine with no mouse. */
bool guesthouse_input_take_pointer(GuesthouseInput *input, bool taken);

/* The pointer moved by (dx, dy) points, right and down being positive. Dropped unless taken. */
void guesthouse_input_motion(GuesthouseInput *input, double dx, double dy);

/* Lets go of every key and button the guest was told is held. */
void guesthouse_input_release_all(GuesthouseInput *input);

/* Lets go of everything held, gives the pointer back and closes the socket. NULL is allowed. */
void guesthouse_input_close(GuesthouseInput *input);

/* A Linux or Windows machine's clipboard port: text shared between the Mac's clipboard and the
 * guest's while a window shows the machine. Opaque. No call waits on QEMU or on the guest. */
typedef struct GuesthouseClipboard GuesthouseClipboard;

/* Starts sharing with machine `id` through the socket at `path` (its `clipboard`), which need
 * not exist yet: it is tried every second. While the machine's `clipboard` setting is off the
 * core passes nothing either way. NULL when an argument is NULL, not UTF-8 or not known. */
GuesthouseClipboard *guesthouse_clipboard_open(const char *path, const char *id);

/* The Mac's clipboard holds `text` (UTF-8). It goes to the guest unless both ends have it
 * already, or it is empty or longer than 1 MiB. */
void guesthouse_clipboard_offer(const GuesthouseClipboard *clipboard, const char *text);

/* What the guest copied since the last call, or NULL. Free it with guesthouse_string_free. */
char *guesthouse_clipboard_take(const GuesthouseClipboard *clipboard);

/* Closes the socket. NULL is allowed. */
void guesthouse_clipboard_close(GuesthouseClipboard *clipboard);

/* The agent and its socket. A request or an answer or an event is one line of JSON, as in
 * core/src/protocol.rs. Strings returned are freed with guesthouse_string_free. */

/* The agent's Unix socket, agent.sock in the support folder (GUESTHOUSE_SUPPORT_DIR moves it).
 * NULL when HOME is not set. */
char *guesthouse_agent_socket_path(void);

/* Sends the agent's standard output and error to Run/agent.log in the support folder, for an agent
   launchd started. `build` goes on the log's first line. False when it could not be opened. */
bool guesthouse_agent_log_to_file(const char *build);

/* The agent itself, for the agent's own process. */
typedef struct GuesthouseAgent GuesthouseAgent;

/* Makes the agent for this user and finds the machines still running from before. Its settings
 * come from GUESTHOUSE_QEMU and the two GUESTHOUSE_*_TIMEOUT_MS variables, unless signed_build
 * (its code carries a Developer ID signature): it then runs the programs of its own bundle, takes no
 * path from the environment or a request, and does not answer on a socket. NULL without HOME. */
GuesthouseAgent *guesthouse_agent_new(bool signed_build);

/* Delivers an IOKit system power message. The core acknowledges sleep on root with token. */
void guesthouse_agent_power(const GuesthouseAgent *agent, uint32_t message, uint32_t root, intptr_t token);

/* macOS memory-pressure levels delivered to guesthouse_agent_memory_pressure. */
#define GUESTHOUSE_MEMORY_PRESSURE_WARNING  1u
#define GUESTHOUSE_MEMORY_PRESSURE_CRITICAL 2u

/* Delivers a macOS memory-pressure notification (WARNING=1, CRITICAL=2). Never blocks the caller:
 * dispatches guest cache trimming asynchronously to running Linux VMs with memory_give_back. */
void guesthouse_agent_memory_pressure(const GuesthouseAgent *agent, uint32_t level);

/* Answers one request line with one answer line. */
char *guesthouse_agent_handle(const GuesthouseAgent *agent, const char *line);

/* Tells the agent which build it is: the bundle's version and build number. It makes its identity
 * from them, its own program's path, size and time of change, and says it in every listing. */
void guesthouse_agent_set_build(const GuesthouseAgent *agent, const char *version, const char *build);

/* A question about agent builds, as JSON: {"what":"identity","program","version","build"} answers
 * {"identity": {...}|null}; {"what":"judge","expected","answer"} answers what to do about the agent
 * that gave a listing ("own", "replace" or "busy", with the machines running in it). */
char *guesthouse_agent_build(const char *request);

/* True when nothing is running and nobody is listening. */
bool guesthouse_agent_is_idle(const GuesthouseAgent *agent);

/* Answers on the socket at `path` until the agent is idle. Returns 0 when it ended idle, 1 when
 * another agent already holds the socket, -1 on an error (printed to standard error). */
int32_t guesthouse_agent_serve(const GuesthouseAgent *agent, const char *path);

/* State changes for one listener (the XPC form of the agent uses this). */
typedef struct GuesthouseEvents GuesthouseEvents;
GuesthouseEvents *guesthouse_agent_events(const GuesthouseAgent *agent);
/* The next state change line, or NULL after `timeout_ms` with none. */
char *guesthouse_events_next(GuesthouseEvents *events, uint32_t timeout_ms);
void guesthouse_events_close(GuesthouseEvents *events);

/* The app's end of the socket. Receiving and sending may be done from different threads. */
typedef struct GuesthouseConnection GuesthouseConnection;

/* Connects to the agent's socket at `path`; NULL when there is no agent there. */
GuesthouseConnection *guesthouse_connection_open(const char *path);
/* Sends one request line; false when the agent is gone. */
bool guesthouse_connection_send(GuesthouseConnection *connection, const char *line);
/* The next line from the agent, or NULL after `timeout_ms` with none; `*closed` is set when
 * the agent hung up. */
char *guesthouse_connection_receive(GuesthouseConnection *connection, uint32_t timeout_ms, bool *closed);
void guesthouse_connection_close(GuesthouseConnection *connection);

/* The process id of the agent at the other end of an open connection, or 0. */
int32_t guesthouse_connection_peer_pid(const GuesthouseConnection *connection);

/* Downloads, verifies SHA-256 & signature, stages the update beside `app_bundle`, and launches a
 * detached swapper waiting on `current_pid`. Answers {"version","app_bundle","relaunching"} or
 * {"error"}. Runs network & hdiutil calls synchronously, so call off the main thread. */
char *guesthouse_update_install(const char *current, bool nightly, const char *app_bundle, uint32_t current_pid);

#endif
