The native iPhone app was removed on 2026-12-28 after the PWA was confirmed.

# T3 plan: bridge logic moved to a shared crate

This is the historical plan, not the current interface. The shared bridge and browser sessions now exist; the gateway runs with core. The comparison found all 66 current commands present, not 68. Push commands and files still need gateway wiring. Browser audio uses the implemented binary protocol, not the proposed `AudioIo` trait below; its last-flag layout was corrected in bd68bcc6. iOS chooses audio devices, and only one window per device is active.

Line numbers are for `apps/nova-control/src-tauri/src/` (`b` is bridge.rs, `l` is lib.rs, `v` is voice.rs, `s` is settings.rs). I did not run any build or test, so everything below comes from reading the code.

## 0. Starting point

- `crates/nova-control-core` and `crates/nova-control-app` have no Tauri dependency. They are members of the root workspace. `Transcript` and `TurnTranscript` already live in `nova-control-app`.
- The new crate is `crates/nova-control-bridge`, a root workspace member. It depends on core, app, serde_json, tokio and futures-util. Tauri depends on it by path, the same way it depends on core and app today.
- `quiet.rs` (97 lines) and `transcript.rs` (90 lines, `Gate` and `Choices`) have no Tauri code. They move unchanged.
- There is one real obstacle outside the Rust code. The Node tests read the source text:
  - `tools/test-quiet-bridge.cjs:8-9` and `tools/test-avatar-permissions.cjs:34-39` match regexes against `bridge.rs` and `lib.rs`.
  - `tools/test-files-panel.cjs:120` does the same.
  - These tests expect `pub async fn quiet_get(`, `publish(&handle, "secrets-changed"`, the `tauri::async_runtime::spawn` block and so on. Each slice that moves code has to update these tests in the same change.
  - The tests also compare the `generate_handler!` list in `l:~255` against `permissions/commands.toml`. The Tauri command wrappers must stay in `bridge.rs` or `voice.rs`, so `bridge::name` and `voice::name` keep resolving.

## 1. Tauri uses in bridge.rs and the `Host` trait

| Group | Where | Gateway difference |
|---|---|---|
| **Event emit and snapshot.** `publish` (b:730) stores the event in `snapshot[event]` and then calls `app.emit`. About 25 direct `app.emit` calls (b:1174-1205, 1368-1400, 1434-1555). | b:730; `emit_to("main"/"avatar","nova-push")` at b:1605-1606 | Sends over the WebSocket. There is no avatar window, so `emit_to` becomes `emit`. |
| **Managed state.** `app.state::<Bridge>()` appears about 30 times. `client(app)` (b:1232) reads `Bridge.client`. | b:543, 1232 | One `Bridge` per session, owned by the session object. |
| **Path.** `files_dir` (b:103) uses `app.path().app_data_dir()/files`. `init_state_dir` (b:735, mobile) uses the same call. `state_dir()` (b:747, desktop) reads env vars. | b:103, 735-760 | A directory per browser, for example `<gateway>/<browser-id>/{state,files}`. |
| **Dialog and blocking spawn.** `files_pick` (b:228) and `file_save_as` (b:329) use `dialog()...blocking_*` inside `spawn_blocking`. | b:228, 329 | Not applicable. The browser uploads and downloads itself. The shared crate keeps `PickedFiles` and the token. The gateway fills it from the upload. |
| **Notification.** Desktop proactive notice (b:881), mobile attention (b:1094), mobile quiet summary (b:1140), push notice (b:1614). | b:881, 1094, 1140, 1614 | Nothing is sent. Web Push (T4) sends from core. The `Host` call is a no-op, or the gateway forwards the event only. |
| **Window state.** `get_webview_window("main")` for visible and minimized (b:1596-1602), `mobile_focused` (b:1211), badge (b:1219-1224). | b:1211, 1219, 1596 | Visibility comes from the page through `presence`. The badge becomes the event `badge {count}`. |
| **Tray and widget.** `update_tray` (b:1216) calls `super::set_pending_attention` (l:~150), `tray_by_id` and `set_tooltip`. `super::WIDGET_ENABLED`, `set_unseen` and `show_main` are also used. | b:1216-1230, 875 | Not applicable. The gateway only receives `tray_state(count)` as an event. |
| **Async runtime.** `tauri::async_runtime::spawn`, about 19 times. `block_on` is used in a test (b:1741). | b:871-1039, 1364, 1526 | The shared crate uses `tokio::spawn`. Tauri's runtime is tokio, so this is equivalent. |

**Smallest trait.** Everything in the shared crate takes `&Arc<impl Host>`, or `Arc<dyn Host>` to avoid generic noise:

```rust
pub trait Host: Send + Sync + 'static {
    /// Event to the UI. `publish` stores it in the snapshot first.
    fn emit(&self, event: &str, payload: serde_json::Value);
    /// Targeted event for the avatar window. Default: nothing.
    fn emit_avatar(&self, _event: &str, _payload: serde_json::Value) {}
    /// Directory with the identity, certificates and voice.json, one per identity.
    fn state_dir(&self) -> Result<std::path::PathBuf, String>;
    /// Received files root; contains enviados/ and cache/.
    fn files_dir(&self) -> Result<std::path::PathBuf, String>;
    /// System notification. Default: none (the PWA uses Web Push).
    fn notify(&self, _body: &str, _silent: bool) {}
    /// Hooks that only the device implements.
    fn set_attention_count(&self, _count: u64) {}
    fn set_unseen(&self) {}
    fn window_state(&self) -> WindowState { WindowState::default() }
    fn widget_enabled(&self) -> bool { false }
    fn show_main(&self) {}
}
pub struct WindowState { pub visible: Option<bool>, pub minimized: bool, pub focused: bool }
```

`pick_files` and `save_as` are not in the trait. They are not events. The command wrapper in Tauri calls the dialog and then calls `bridge.register_picked(path)`.

Two points about the `cfg` branches:
- `#[cfg(mobile)]` and `#[cfg(desktop)]` at b:875, 1073-1098, 1153-1156, 1596-1608 become runtime methods of `Host`: `notify` and `set_unseen`.
- To keep the Windows behaviour exactly, the Tauri `Host` must reproduce these rules:
  - Desktop notifies on the `nova-push` final only when `proactive_delivery(...).notify` is true.
  - Desktop notifies a desktop request unless quiet mode is active.
  - Mobile notifies attention through `QuietNow::plan`.
- The shared logic should compute the decision and call `host.notify`. The `cfg` only chooses which decision applies. Before moving it, write a test table of "visible/minimized/widget → emit_avatar/notify".

## 2. Global state that would mix two browsers

| State | Where | What to do |
|---|---|---|
| `PRUNE_LOCK` (static Mutex) | b:109 | Harmless: it only serialises pruning. Safer to keep it inside `FilesCtx`, or per directory. |
| `MOBILE_STATE_DIR` (OnceLock) | b:736 | Mobile only. Replace it with `Host::state_dir`. |
| `MOBILE_PENDING` (AtomicU64) | b:1209 | Mobile only. Move it into the per-session `Bridge`. |
| `WIDGET_ENABLED`, `PENDING`, `UNSEEN` (statics) | l:~120, 140-141 | Device state: stays in Tauri. Reaches the shared crate only through `Host`. |
| `VOICE_SETTINGS_LOCK`, `CORE_ALTERNATIVE_LOCK` (statics) | s:82, 143 | Per-process lock around a file read-modify-write. Keep it, but move it into a `Settings { dir }` struct. Two browsers write to different directories, so a shared lock is only unneeded contention, not a bug. |
| `settings::get()` | s:138 | Uses `super::WIDGET_ENABLED` and `cfg!(mobile)`. Receive both as arguments. |
| `voice_log` LOCK (static) | v:61 | Writes the log with the directory as parameter (v:41). Pass the directory. |
| `GEOMETRY` (static in `avatar_resize`) | l:~85 | Avatar only. Stays in Tauri. |
| `Bridge`, `VoiceState` (`.manage`) | l:~250 | One instance per session. `Bridge::default()` is already constructible with no global state. |

Tauri keeps `app.manage(Bridge)`, because commands look it up through `State`. The gateway creates `Arc<Session>` holding `Bridge`, `Arc<dyn Host>` and the optional `VoiceState`.

## 3. Command table (68 commands, `generate_handler!` at l:~255-330)

I did not find a final count in the code. The list has 59 commands in bridge/voice plus `avatar_resize` and `avatar_open_main`; the other 7 of the 68 I could not match, and T9 should reconcile them. Result type is `Result<T,String>`; JSON is `serde_json::Value`.

**Move as is** (they only do `client(app)?.method(...).await.map(json!)`; a mechanical `call(session, name, args)` dispatcher):
- `attention_list`, `attention_answer(i64,String)`, `attention_dismiss(i64)`.
- `desktop_answer(u64,bool)`, `desktop_dequeue(u64)`, `desktop_stop(Option<String>)`, `desktop_snapshot`.
- `mcp_list`, `mcp_upsert(Value)`, `mcp_delete(String)`, `mcp_test(String)`.
- `secret_list`, `secret_upsert(bool,String,Option<String>,Vec<String>)`, `secret_delete(String)`.
- `email_accounts`, `email_upsert`, `email_delete`, `email_test`.
- `schedule_list`, `schedule_upsert`, `schedule_delete`, `schedule_enable(String,bool)`, `schedule_run_now`, `schedule_runs(String,Option<u32>)`.
- `files_targets`, `files_sessions(String)`, `files_outgoing`.
- `persona_get`, `persona_set` (validates), `style_get`, `style_set` (validates), `brain_options_get`, `brain_model_set` (validates).
- `quiet_get`, `quiet_set(Value,bool)`, `quiet_schedule_save`, `quiet_schedule_remove`.
- `conversation_list(Option<String>)`.
- `bridge_snapshot`.
- `settings_set_core_alternative`.

**Move with Host** (use `files_dir`, `emit` or `state_dir`):
- `chat_send(String,Option<Vec<String>>) -> String`, `chat_cancel`, `answer_ask`, `resolve_ask`.
- `conversation_new` and `conversation_switch` (use `MutationGuard`, which spawns in `Drop`).
- `presence(bool,Option<bool>)`.
- `file_send` (emits `file-progress`), `attachment_preview`, `files_received`, `file_delete`.
- `schedule_list` (reads `state_dir` to add `control_id`).
- `settings_get`, `settings_set_voice`.

**Tauri-only (device):**
- `files_pick`, `file_save_as` (dialog).
- `settings_set_widget`, `settings_set_autostart` (registry).
- `avatar_resize`, `avatar_open_main`.
- `voice_devices`, `voice_test_tone`, `voice_test_microphone`, `settings_set_voice_input`, `settings_set_voice_output`. These select cpal devices.

**Voice, what moves.** `voice_state.rs` (252 lines: `Phase`, `Event`, `CaptureGate`, `OutputAvailability`, `PlaybackStatus` and the diagnostics) is already pure. Also moving:
- `VoiceState` and `CaptureSlot`.
- The `listen_start` handshake (v:192-295): finishing wait, `gate.reserve`, `speak_cancel`, `listen_start`, `take_end`.
- `finish_capture`, `offline`, `voice_desync`, `cleanup_error`.
- `voice_event` (v:480-610): playback state, `speak_done`, rejections.
- `transition`, which emits `voice-state`.
- `client_error_message`.

What stays: `input_thread`, `output_thread`, `fill_output`, `DeviceInfo`, `JitterBuffer` fill and device selection (v:81-110, 326-385, 614-625, 708-750). `capture_worker` (v:395) mixes both. Its resampling and chunking use `nova_control_app::audio` and are device-free, but it reads `mpsc::Receiver<Vec<i16>>` from the cpal thread.

**Interface for a browser sending 16 kHz PCM:**

```rust
pub trait AudioIo: Send + Sync {
    /// Playback: where speak PCM goes. None means no speaker.
    fn play_start(&self, id: u32, sample_rate: u32) -> Result<(), String>;
    fn play_pcm(&self, id: u32, pcm: &[i16], last: bool);
    fn play_stop(&self, id: u32);
}
// Capture from the browser: ingress, not a trait.
impl Voice { pub async fn listen_start(...); pub async fn feed_pcm(&self, id: u32, pcm: &[i16]); pub async fn listen_stop/cancel(...) }
```

The browser already sends 16 kHz mono, so `feed_pcm` skips `StreamingResampler` and goes straight to `Chunker::push` then `client.send_audio(id, seq, chunk, false)`. The device keeps its sample-rate resampler in front. The `Chunker` must stay: the core expects 20 ms frames (`frame_ms:[20]`, client.rs hello). Playback goes out as the `speak-audio` event with PCM, since the browser resamples. Voice, by its nature, needs the part that decides "who ends the stream" kept intact: `core_ended` and `CaptureAction` ordering (see §5).

## 4. Slices (≤ ~400 lines, each green on Linux, Windows unchanged)

**Check on Linux.** The Tauri package cannot build there, so each slice checks like this:
1. `cargo test -p nova-control-bridge` in the root workspace.
2. Moved tests run in the new crate.
3. The shell wrapper compiles only on Windows.
4. The Node tests run with `node --test apps/nova-control/tools/*.cjs`.

The Windows check is done by the parent on a copy, as phase-5 L8/L38 describe. The docs I read (`docs/*.md`, `odd/tasks/phase-5.md:86,150,153`) never give literal `cargo.exe` commands. They only say "Windows cargo tests N/N and release build, from a copy". So the commands below are my inference and the parent should check them:

```
cd <copy>\apps\nova-control\src-tauri
cargo.exe test --locked
cargo.exe build --release --locked     # tauri-build needs the dist/ folder
```

The lockfile is tracked. For a Windows check, the test copy should sit on the Windows disk.

| # | Slice | Contents |
|---|---|---|
| **S1** (~120) | New crate `nova-control-bridge`, with `quiet.rs`, `transcript.rs` (Gate, Choices) moved unchanged, along with their tests. Tauri adds the dependency. `use nova_control_bridge::{quiet, transcript}` replaces `super::quiet`. | Existing tests: `quiet::tests` (2), `transcript::tests` (2). Add none. Safe: the code has no side effects. Edit the `cfg_attr(desktop, allow(dead_code))` line at l:5. |
| **S2** (~350) | `Chats` and `PickedFiles` move with the **entire** `Chats` struct (b:556-728), unchanged. | Move all of `mod tests` (b:1710-1960, 10 tests) and `picked_file_tests`. They already use no Tauri, apart from `tauri::async_runtime::block_on` at b:1741, which becomes `tokio::runtime::Builder`. |
| **S3** (~300) | Pure files code: `prune_dir_set`, `copy_sent_image`, `contained_file`, `file_mime`, `is_partial_name`, `received_snapshot(dir, snapshot)`, `sent_component`. They take `&Path`, not `AppHandle`. The `#[cfg(unix)]` tests keep their `cfg`. | Tests exist (b:361-460). Add `received_snapshot` against a temp dir; today it is untested. Update `test-files-panel.cjs:120` and the `test-avatar-permissions.cjs` regex. |
| **S4** (~200) | `settings.rs` takes `dir: &Path` instead of `super::bridge::state_dir()`. The registry code stays as `autostart_*`. `get()` receives `widget` and `mobile`. | Tests s:153-282 move over. |
| **S5** (~400) | `Host` trait, `Session { bridge, host }` and `publish`. The Tauri `TauriHost` implements it. Only `publish`, `client()`, `state_dir` and `files_dir` change. The 30 `app.state::<Bridge>()` calls become `session.bridge`. | **Add first (characterisation):** a `FakeHost` that records `(event, payload)` and tests of `turn_event`, `chat_event`, `own_turn_reply` and `push_event` with expected event order (see §5). The logic is not testable without `Host`. |
| **S6** (~400) | The `run()` function (b:823-1130): `connect`, the 16 subscribers and the connection supervisor. The `ControlClient` is injected. | Test with a fake source of events. That requires a seam: today `run` calls `ControlClient::connect_with_config`. Ask for a `connect` closure. |
| **S7** | The generic dispatcher `call(session, name, args)`, 68 arms, with a test that compares the arm list to `generate_handler!` (copy of the Node check in Rust). | |
| **S8** | `voice` (`VoiceState` and the `AudioIo` interface). Staying cpal threads. | Test `finish_capture` and `wait_for_finishing` (test at v:779). |

## 5. Hidden traps

- **Event order.**
  - In `publish`, the snapshot is written *before* `emit`. A page that calls `bridge_snapshot` after an event must find that event stored.
  - The chat events `emit` while the `chats` mutex is held (b:1429, 1459, 1520, 1605). `push_event` drops it only after `emit_to`. If the gateway `emit` blocks on a full WebSocket while holding a std `Mutex`, it freezes every command. The gateway `emit` must be a non-blocking `try_send` into an unbounded queue.
  - `conversation_mutation` emits `conversation-uncertain` while holding the lock (b:1380), and again after `apply_conversation`.
  - The counter `version % 64` (b:566) lets deltas skip `messages`. That keeps the order contract with the page.
- **Lifetimes.** `MutationGuard<'a>` (b:1350) borrows `&Bridge` from `State`. With `Arc<Session>` it must own an `Arc`. Its `Drop` spawns `resync_conversation`, so it needs a tokio runtime in `Drop`. Use `tokio::spawn`, which panics outside a runtime. Dropping the session also drops the `MutationGuard`, so cancel the task on session end. Every spawned subscriber (b:871-1039) holds `handle` forever. Gateway sessions leak 17 tasks each unless they are aborted with an `AbortHandle` or when the broadcast channels close.
- **cfg(mobile) and iOS.** The iOS code `pairing_addresses` (b:779, libc), `ios_audio::set_voice_enabled` (b:~690) and the badge go away with S7 of the task list. The shared crate must not carry `libc` or `objc2`. The dead `cfg(mobile)` arms can be deleted from the shared crate only if the Windows app really does not use them; today mobile uses `plan()`, and `quiet.rs` is `allow(dead_code)` on desktop. After the move there is nothing to gate: both `plan()` and `take_summary` are used by the gateway.
- **Desktop-only `QuietNow` use.** Desktop checks `is_active` (b:881) but never calls `plan()`. Keep both paths.
- **Reconnection differences.**
  - The app reconnects forever in `ControlClient` (connect loop, `Renewer`). The gateway must create one `ControlClient` per browser session. When the browser's WebSocket drops, the gateway should keep the client alive for a grace period, because the `chat_send` stream, the `Gate` and in-flight asks live in `Chats`. After the grace period, drop everything and call `offline`.
  - After a reconnect, the supervisor (b:1039-1075) resends `attention-refresh`, `sync_voice`, and all the resyncs. A re-attached WebSocket needs the same snapshot replay: use `bridge_snapshot` plus the stored events in `snapshot`.
  - The bridge sends `presence` through `Instant::now()` (b:~1985) measured from `Bridge::default()`; it does not survive a session restart.
  - Pairing: `retry_pairing` and `pair()` (b:823-860) listen on a port. Not applicable to the gateway (T6 pairs it). The gateway session starts at `connect_with_config` and returns `Offline` if the directory is not paired.
- **ControlClient and one identity per directory.**
  - `connect_with_clock` opens `PairingClient::open(dir, App::Control, ...)` (client.rs:~482) and takes the `state.lock` file with `try_lock` (nova-pair client.rs:27, 213). A second process on the same directory fails with "state directory is in use by another process". Inside one process, a `Weak` registry keyed by the canonical path shares the lock, so two sessions on one directory share one identity without an error.
  - So one directory per browser is required. D1 says the gateway holds one certificate per browser, so give each browser its own `state_dir`. Never reuse the gateway's own directory.
  - `hello.os = std::env::consts::OS` and `app: "control"` (client.rs:~499). Every browser would present as `linux`. Add a name or device kind to the config, or `installation_id(dir, os)` (b:834) will give no clue which browser is which.
  - `installation_id` takes `installation-id.lock` (lib.rs:98) per directory. That is fine for one directory per browser.
  - `files_dir` goes into `ClientConfig` (b:~859). The same directory must be `Host::files_dir`, otherwise `received_snapshot` lists a different place. Also, `received_snapshot` lists `files/` including other browsers' files if directories overlap.
  - `settings::get` and `voice_settings` today read `state_dir()` from global, so a gateway running S4 must pass the per-session directory. Voice settings (`voice.json`: `speak`, devices) would otherwise be shared between browsers.
- **File paths as identity.** `file_save_as`, `attachment_preview` and `file_delete` accept absolute paths from the page and check containment with `canonicalize`. In the gateway the browser must pass names or tokens, not paths. `files_received` returns `path`, which leaks server paths to a browser. Replace it with an opaque id in the gateway adapter.
- **`call()` with `Value` arguments.** The Tauri command arguments (`token`, `to_kind`, `upload_id`) arrive camelCase from Tauri JS; check the casing used by the existing page when writing the dispatcher.
