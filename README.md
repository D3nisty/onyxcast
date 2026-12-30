# Onyxcast

A themeable streaming and recording client for Windows and macOS, written in Rust. It uses libobs, the engine behind OBS Studio, and replaces OBS's Qt interface with its own UI that you can customise with themes, layouts and docking.

## Download

Finished versions for Windows and, since beta 3, for the Mac are under [Releases](https://github.com/D3nisty/onyxcast/releases). So far they are test versions (betas).

On Windows, either run the installer (`…-setup.exe`): it installs Onyxcast for your account only and needs no administrator. If Windows shows "Windows protected your PC", click **More info** → **Run anyway**; the versions are not signed.

Or take the ZIP file:

1. Download the ZIP file of the newest version.
2. Right-click it → **Properties** → tick **Unblock** → **OK**. Otherwise Windows may block the files inside.
3. Unpack it into a folder of its own and start `Onyxcast.exe`.

On a Mac (macOS 13 or newer), take `…-macos-arm64.dmg` for an M chip or `…-macos-x64.dmg` for Intel, open it and drag Onyxcast into Applications. Apple hasn't checked these versions, so macOS refuses the first start: open System Settings → **Privacy & Security** and click **Open Anyway**. The Mac version is much less tested.

**Deutsch:** Fertige Versionen für Windows und seit Beta 3 auch für den Mac stehen unter [Releases](https://github.com/D3nisty/onyxcast/releases). Bisher sind es Testversionen (Betas). Unter Windows ist das Installationsprogramm (`…-setup.exe`) am einfachsten: Es installiert nur für dein Konto und braucht keinen Administrator. Zeigt Windows „Der Computer wurde durch Windows geschützt“, klicke auf **Weitere Informationen** → **Trotzdem ausführen**; die Versionen sind nicht signiert. Oder die ZIP-Datei herunterladen, Rechtsklick → **Eigenschaften** → **Zulassen** ankreuzen → **OK**, in einen eigenen Ordner entpacken und `Onyxcast.exe` starten. Auf dem Mac (ab macOS 13) `…-macos-arm64.dmg` für einen M-Chip oder `…-macos-x64.dmg` für Intel öffnen und Onyxcast in „Programme“ ziehen. Den ersten Start verweigert macOS, weil Apple die Version nicht geprüft hat: Systemeinstellungen → **Datenschutz & Sicherheit** → **Dennoch öffnen**. Die Mac-Version ist viel weniger getestet.

## Status

First version complete (phases 0–6), plus phase 7: Twitch chat, an activity feed with tips, and the stream title and category, and phase 8: on-stream alerts and a goal bar. `onyxcast` opens a window with a live preview rendered by libobs, a scene list, a source list (add, remove, rename, show or hide display capture, game capture, a video capture device, colour or text) and Start/Stop Recording (NVENC or x264 plus AAC desktop audio, to MKV in your Videos folder). The look comes from `theme.toml` themes: four built-in ones (Onyx Night, Base Dark, Base Light, High Contrast) and your own in `%APPDATA%\Onyxcast\themes\<name>\theme.toml`, which reload as soon as you save them. The Theme button switches between them. Every panel, the preview included, can be dragged by its tab to another place or into a tab group, resized with the splitters, floated into its own window, docked back and closed (only in edit mode, Ctrl+E, so nothing moves by accident while live; the panel library groups the panels by category, and besides the docked splits there is a grid arrangement where panels snap to a 24 × 16 raster). Four layout presets (Streaming, Recording, Minimal, Watch; Ctrl+1…4) remember your changes in `%APPDATA%\Onyxcast\layouts\<preset>.toml`, and Reset restores the original. Start Streaming sends the stream to the server in your profile: RTMP/RTMPS, SRT or RIST, or WHIP (an https URL), with reconnects and a readable reason when it fails, and to further destinations at the same time (Settings → Stream). Settings (toolbar or Controls) edits profiles: server, stream key (kept in the Windows Credential Manager, never in a file), encoder and bitrates, recording folder, format and quality, canvas, output size and FPS, plus global hotkeys that work while a game has focus (unbound by default). Settings → Remote control lets Stream Deck plugins, Touch Portal, Streamer.bot and other programs that speak obs-websocket 5 control Onyxcast (off by default, always with a password). The Mixer panel has meters (20 updates a second by default; Settings → Mixer meters sets 10, 30 or off), faders and mute for desktop audio and the microphone, and says how loud the whole stream is (in LUFS) and whether to turn it up or down; the Stats panel shows FPS, render time, CPU, bitrate and dropped frames. Mini mode (Ctrl+M) swaps the window for a small always-on-top one with the stream and recording status, scene buttons, Go Live and Record. Scenes and sources are saved as you change them, in scene collections (`%APPDATA%\Onyxcast\scenes\<name>.json`, in the OBS format); Settings switches, adds and deletes collections and imports OBS Studio's collections. An Audio Visualizer source shows bars, mountains, a sound wave or a ring that move with the stream's sound or with the music alone. UI plugins in `%APPDATA%\Onyxcast\plugins\<id>` add panels that dock like the built-in ones; they are sandboxed Rhai scripts that can show buttons, toggles, sliders and text fields, switch scenes, control outputs and audio, and show or hide sources (see `examples/plugins` and concept §7.2). Twitch: Settings → Accounts takes the Client ID of an app you register at dev.twitch.tv (client type "Public", redirect URL `http://localhost`); Connect then shows a code to enter at twitch.tv/activate. The Chat panel shows and sends chat, Activity lists follows, subs, gifts, cheers, raids and tips (a Streamlabs socket token or StreamElements JWT, also under Accounts), and Stream Info changes the title and category. YouTube and Kick can join in with your own Google Cloud project and Kick app (the guides are under Accounts): their chats show in the same panel, each message with its platform's badge, and you choose where your message goes. Reading Kick's chat needs a tunnel of your own, as Kick only sends it to public addresses. Logins and tokens stay in the Windows Credential Manager. A second, upright picture (9:16) with a layout of its own can be streamed and recorded alongside (Settings → Video, off by default). The Watch layout is for other people's channels: Twitch's player (two streams at once if you like), the channels you follow and moderate, and their chats, which you can moderate as your own. Plugins (API 3; API 5 for YouTube and Kick) receive chat and activity and can send chat. Those events also become on-stream alerts (text, an optional image or video and a sound, one look for all or an own one per kind of event, drawn by libobs over every scene, no browser engine) and can fill a goal bar of follows, subs, bits or tips; Settings → Accounts & Alerts sets them up, and Test alert shows a sample. The Soundboard panel plays sound files in the stream at the press of a button or a global hotkey. The Giveaway panel draws a winner among those who write a keyword in the chat. The Stream Report panel says how a stream went: viewers, chat, dropped frames and loudness, for the latest 50 streams. The VTube Studio panel presses the hotkeys of your model; followers, subs, channel points and moments in a game can press them too. OBS engine plugins you install go in `%ProgramData%\onyxcast\plugins`. No streaming platform has been tested yet (only local servers and connection failures). `onyxcast record` is the headless proof of concept from phase 1. See [`docs/concept.md`](docs/concept.md) for the design and the roadmap (§4 for the theme format), and [`docs/status.md`](docs/status.md) for what is done and what is open.

Onyxcast is not affiliated with the OBS Project.

## Building (Windows)

Prerequisites:

- [Rust](https://rustup.rs) via rustup. `rust-toolchain.toml` selects the toolchain.
- Visual Studio 2022 Build Tools with the C++ workload and a Windows 10/11 SDK.
- LLVM, only if you regenerate the libobs bindings.

```sh
cargo xtask fetch-obs   # download and verify the pinned OBS release (~250 MB, once)
cargo run               # open the Onyxcast window
cargo run -- record     # headless: record 10 s of the primary monitor to Videos\onyxcast-<time>.mkv
cargo run -- help       # options: --seconds, --output, --encoder nvenc|x264,
                        #          --source monitor|game, --no-audio
cargo test --workspace
cargo test -p onyxcast-obs --test record -- --ignored   # full pipeline; needs a GPU
cargo test -p onyxcast-obs --test stream -- --ignored   # meters, a UDP stream, stats; needs a GPU
cargo test -p onyxcast-core --test core -- --ignored    # scenes, sources, recording, streaming, collections; GPU
cargo test -p onyxcast-core --test multistream -- --ignored    # several destinations, on local RTMP servers; GPU
cargo test -p onyxcast-core --test vertical -- --ignored    # the vertical picture, streamed and recorded; GPU
cargo test -p onyxcast-core --test selective_recording -- --ignored    # sources only in the stream or the recording; GPU
cargo test -p onyxcast-core --test enhanced -- --ignored    # several qualities at once, on local RTMP servers; GPU
cargo test -p onyxcast-core --test multiview -- --ignored    # the multiview's clicks and which scenes run for it; GPU
ONYXCAST_GUEST_MOCK=http://127.0.0.1:8198 cargo test -p onyxcast-core --test guests -- --ignored    # guests by link, against a page of the test's own; GPU
cargo test -p onyxcast-core --test remote -- --ignored    # what remote control sees and does; GPU
cargo test -p onyxcast-core --test scene_switching -- --ignored    # automatic scene switching; GPU
cargo test -p onyxcast-core --lib undo_on_libobs -- --ignored    # undo and redo of every kind of change; GPU
cargo test -p onyxcast-core --test captions -- --ignored    # live captions from WAV files (see its head); GPU
```

`fetch-obs` puts the pinned OBS release (see `crates/onyxcast-obs-sys/obs-pin.toml`) into `third_party/obs/<version>/` and checks its SHA-256. The build script makes `obs.dll` and its dependencies available to `cargo run` and `cargo test`, and copies them next to `target/<profile>/onyxcast.exe`.

## Building (macOS)

macOS 13 or newer. Prerequisites: [Rust](https://rustup.rs) via rustup and Xcode's command line tools (`xcode-select --install`).

```sh
cargo xtask fetch-obs   # download and verify the pinned OBS release, once
cargo run               # open the Onyxcast window
cargo test --workspace  # the tests that need a GPU run as on Windows, one by one
ONYXCAST_BACKGROUND=1 cargo run    # keeps its windows under those of other apps, for tests
```

macOS asks for the microphone, the camera and screen recording in the name of the program that started Onyxcast, such as the terminal. The virtual camera, Sony cameras and `onyxcast record` are Windows only; concept §8.6 lists all differences.

## Test versions for testers

```sh
cargo xtask package     # build a release: target/dist/Onyxcast-<version>-win64.zip and -setup.exe,
                        # on a Mac Onyxcast.app and Onyxcast-<version>-macos-<arch>.dmg
```

Testers either run the installer (for their own account, no administrator needed) or unpack the zip anywhere and start `Onyxcast.exe`; the README inside explains the rest (in English and German). For a test version, set a version with a suffix in `Cargo.toml` (`version = "0.2.0-beta.1"`), commit, and push the tag `v0.2.0-beta.1`: the Release workflow then publishes the packages for Windows and both kinds of Mac as a GitHub pre-release. `cargo xtask icon` re-renders the icon from `crates/onyxcast/assets/onyxcast.svg`. With `--camera <folder>` the camera helper for Sony cameras goes in too (`helpers/sony-camera/README.md`). See concept §8.4.

## Updating libobs

1. Change the version, URLs and SHA-256 hashes in `crates/onyxcast-obs-sys/obs-pin.toml`.
2. Run `cargo xtask fetch-obs`, then `cargo xtask bindgen`.
3. Review the diff of `crates/onyxcast-obs-sys/src/bindings.rs`, then build and test.

## Workspace

| Crate | Role |
|---|---|
| `onyxcast-obs-sys` | Raw libobs FFI. The bindings are generated by bindgen and committed, and they link `obs.dll` with `raw-dylib` |
| `onyxcast-obs` | Safe wrapper; the engine boundary |
| `onyxcast-core` | App state on its own thread: commands in, events out. Profiles, scene collections and OBS import, streaming, the mixer and stats |
| `onyxcast-themes` | Theme engine: `theme.toml` parsing, inheritance, references, validation, hot reload |
| `onyxcast-plugins` | UI plugins: `plugin.toml` plus a sandboxed Rhai script that describes a panel |
| `onyxcast-services` | Platform connections: Twitch login, chat, events and channel info; Streamlabs and StreamElements tips |
| `onyxcast-remote` | Remote control: a server for the obs-websocket 5 protocol |
| `onyxcast-camera` | Camera control: talks to the camera helper, a separate program ([helpers/sony-camera](helpers/sony-camera/README.md), MIT, built on its own with Sony's camera library) |
| `onyxcast-ui` | Slint UI: the dock layout model, floating windows, layout presets, mini mode, the embedded native preview, the settings window, global hotkeys, plugin panels and the Chat, Activity and Stream Info panels |
| `onyxcast-ui-slint` | The windows in `onyxcast-ui/ui`, compiled by Slint into some 600,000 lines of Rust. On its own, so a change to other code doesn't compile them again; split with `onyxcast-ui-base`, `onyxcast-ui-settings`, `onyxcast-ui-sources` and `onyxcast-ui-live`, so a build needs less memory |
| `onyxcast` | The application binary |
| `onyxcast-launcher` | `Onyxcast.exe` at the top of a tester package: starts `bin\64bit\onyxcast.exe` without a console |
| `xtask` | Dev tasks: `fetch-obs`, `bindgen`, `i18n`, `icon`, `package` |

## License

Copyright (C) 2026 D3nisty. Made by D3nisty.

GPL-3.0-or-later. See [LICENSE](LICENSE). libobs is GPL-2.0-or-later, and Slint is used under GPLv3.
