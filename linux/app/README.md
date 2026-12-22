# guesthouse: the Linux app

The library of machines, drawn with the shared GPUI window (`shared/ui`, `guesthouse-ui`). Each machine's screen is `guesthouse-screen`. It replaced a GTK app, which some comments still name as `linux/app-gtk`: that app was removed after `acedb42c`, and `git show acedb42c:linux/app-gtk/PATH` reads it.

```sh
cargo build -p guesthouse-app -p guesthouse-screen
target/debug/guesthouse
GUESTHOUSE_APP_PREVIEW=running GUESTHOUSE_APP_SECTION=Display cargo run -p guesthouse-app --features preview
cargo test -p guesthouse-app
```

`GUESTHOUSE_APP_LOOK_ONLY=1` tries a build on a real store: the app does nothing by itself (no tidying of the store, no folder permissions, no HDR note in the preferences, no task a look would start, no pairing closed); what is clicked still happens. A build run from `target/` has no `guesthouse-task` beside it, so Start and Shut Down say they couldn't start it.

## How it fits together

- `main.rs`: the arguments (`args.rs`), one app at a time (`instance.rs`: a lock and a socket in the runtime folder; a second start sends its request and ends), `guesthouse_ui::check_window` before anything of GPUI's, the start over after a lost GPU (`gpu_loss.rs`), then the threads.
- `window.rs`: the main thread. It opens a window when the controller asks, and says when it closed. GPUI's loop ends with the last window.
- `app/`: the controller. One thread owns `App`, takes a `Message` at a time, and after each batch sends `view_model::build(&app)` to the window. Anything slow (reading the store, a task, a socket, the network) is a job (`app/jobs.rs`) on a thread of its own that answers with a message. The look at the machines each second is one (`app/refresh.rs`, `app/library.rs`).
- `view_model/`: `App` to `AppModel`. Reads nothing from disk.
- `actions/`: what each `UiAction` does to `App`.
- What the window shows: a machine's page (`App::tab`), or in its place All Machines (`App::all_machines`) or Settings (`App::settings_open`), which are pages too. Settings opens over either of the others and closing it goes back to the one it was over. Whatever shows a machine calls `App::show_machine`, also where that machine was the chosen one already, or its page stays behind the others. A sheet or a question can be open over any of them: `UiAction::CloseModal` closes it, and Settings only when there is none. What a palette entry turns to is `App::palette_run`'s to do (`app/palette.rs`). The machine bar at the bottom of a machine's page is on or off in `App::machine_bar`, kept in `app.json` with the look.
- What Overview's cards say: `view_model/specs.rs`. What isn't known is left empty and has no row. The memory card is `view_model/memory.rs`: this PC's memory (`App::ram`) and what each machine's QEMU holds, both read by the look each second (`app/refresh.rs`). It is left out where a figure is missing, and for a machine that is off with Automatic memory, as what that will get is not known before it starts.
- `shell/`: the tray (`ksni`), notifications (session bus), start at login, what the app remembers.
- `installer/`: the AppImage's install window, when `GUESTHOUSE_INSTALL_FROM` names the payload (AppRun sets it). Its pages are the Windows installer's, from `guesthouse_ui::setup`; what it does is app-core's `payload_install` (install.sh's dry run, then install.sh). Where no window can open it exits with 75 and AppRun installs in a terminal. To look at it, point the variable at a folder with a stand-in `install.sh` that prints a dry run (`payload_install.rs`'s tests have one).

## How to add a page on Linux

Each area has its own files on both sides:

| Area | `shared/ui/src/areas/` | `linux/app/src/` |
|---|---|---|
| Display and graphics | `display.rs`, `display_view.rs` | `view_model/display.rs`, `actions/display.rs`, `preview/display.rs`, `tests/display.rs` |
| Storage | `storage.rs`, `storage_view.rs` | the same four, `storage` |
| Network and access | `network.rs`, `network_view.rs` | the same four, `network` |
| Devices, apps, advanced | `devices.rs`, `devices_view.rs` | the same four, `devices` |
| New Machine and first run | `new_machine.rs`, `new_machine_view.rs` | the same four, `new_machine` |
| Dialogs | `dialogs.rs`, `dialogs_view.rs` | the same four, `dialogs` |

Every area is already registered in each shared list: `UiAction::AREA`, `TextFieldId::AREA`, `Message::AREA`, `AreaState`, `actions::PathFor::AREA`, the `fill` calls in `view_model/mod.rs`, the stage lists in `preview/mod.rs` and the test modules. Adding to an area touches only its files. Display's Screen Size row is the worked example, end to end.

1. **Window side** (`shared/ui/README.md`, "How to add a page"): what the row shows goes in `AREA.rs` (`DisplayArea::screen: Option<ScreenSizeVm>`), its action in `AREA.rs`'s enum (`DisplayAction::ChooseScreenSize(n)`), how it's drawn in `AREA_view.rs`. An `Option` the host leaves `None` shows nothing.
2. **What it shows**: `view_model/AREA.rs`, `fill(app, entry, area)` for a machine's area or `fill(app, area)` for an app's. It reads `App` only (`entry.machine`, `entry.status`, `app.areas.AREA`). Example: `view_model/display.rs`.
3. **What it does**: `actions/AREA.rs`, `act(app, action)`. To change a machine's file, `app.change_machine(id, "what", |machine| ...)`: it saves on a job's thread with `save_changes`, so a task's change made meanwhile stays, and the window shows the file as saved. Example: `actions/display.rs`.
4. **Slow work of the area's own**: add a variant to `AREA::AREAMsg`, start it with `app.jobs.spawn("what id", move |context| Message::AREA(AREAMsg::...))`, and take the answer in `took`. State to keep between messages goes in `AREAState`.
5. **Text fields and choosers**: `typed(app, field, value)` gets `TextFieldId::AREA(field)`; `app.choose_paths(kind, PathFor::AREA(what))` opens the desktop's chooser and `chosen(app, what, paths)` gets the answer.
6. **A test**: `tests/AREA.rs`. `app_with(&scratch, machines(&scratch))` gives an app over a scratch store; `act(&mut app, UiAction::...)` returns the next `AppModel`; `app.jobs.whats()` says what was started; `run_jobs(&mut app)` runs them against the scratch store. Example: `tests/display.rs`. Plain `cargo test -p guesthouse-app` runs them.
7. **A preview stage**: `preview/AREA.rs`, `STAGES`, each a name and what it does to the app with the made-up machines. `GUESTHOUSE_APP_PREVIEW=NAME cargo run -p guesthouse-app --features preview` shows it; `GUESTHOUSE_APP_THEME` and `GUESTHOUSE_APP_SECTION` as on Windows.
8. Where the GTK app had the page, use its words: `git show acedb42c:linux/app-gtk/src/settings/` lists its files.

What not to touch from an area: `app/mod.rs` (`App`), `app/message.rs`, `actions/mod.rs` and `view_model/mod.rs` beyond a line the area truly needs; another area's files; `shared/ui/src/view/`. The Windows app's own tabs (`tab_*.rs`) are drawn only for Windows (`AppModel::areas_only`). Nothing in a view-model or action reads a file or waits: that is a job.
