<div align="center">

<img src="crates/onyxcast/assets/onyxcast.svg" width="96" alt="">

# Onyxcast

**Stream and record with an interface you arrange yourself.**<br>
Built on libobs, the engine of OBS Studio. For Windows and macOS, free and open source.

**English** · [Deutsch](README.de.md)

[**Download**](https://github.com/D3nisty/onyxcast/releases) · [Features](#features) · [First steps](#first-steps) · [Help](#good-to-know) · [Build it yourself](docs/building.md)

<img src="docs/images/onyxcast-en.png" width="900" alt="Onyxcast with preview, scenes, mixer, activity and chat">

<sub>The new look, part of the next version</sub>

</div>

> [!NOTE]
> Onyxcast is a **beta**. It has mostly been tested against local servers so far, so try a short test stream before a big one. The Mac version is much less tested than the one for Windows.

## Download

Get the newest version under [**Releases**](https://github.com/D3nisty/onyxcast/releases) and pick the file for your computer:

| Your computer | File |
|---|---|
| Windows 10 or 11 | `…-setup.exe` (installer, recommended) |
| Windows, without installing | `…-win64.zip` |
| Mac with an M chip, macOS 13 or newer | `…-macos-arm64.dmg` |
| Mac with Intel, macOS 13 or newer | `…-macos-x64.dmg` |

The files aren't signed, so your system asks once before the first start:

<details>
<summary><b>Windows: installer</b></summary>

1. Start the file. It installs for your account only and needs no administrator.
2. If you see "Windows protected your PC", click **More info** → **Run anyway**.

</details>

<details>
<summary><b>Windows: ZIP</b></summary>

1. Right-click the ZIP → **Properties** → tick **Unblock** → **OK**.
2. Unpack it into a folder of its own.
3. Start `Onyxcast.exe`.

</details>

<details>
<summary><b>Mac</b></summary>

1. Open the file and drag Onyxcast into **Applications**.
2. Start it. macOS refuses the first time, as Apple hasn't checked it.
3. Open System Settings → **Privacy & Security** and click **Open Anyway**.

</details>

## First steps

1. **Run the setup wizard:** Settings → General. It tests your upload and suggests good settings.
2. **Bring your scenes:** Settings → General imports your OBS Studio collections, or start with a finished overlay design.
3. **Connect your accounts:** Settings → Accounts & Alerts. Each platform has a guide there.
4. **Arrange the window:** press `Ctrl+E` and drag the panels where you want them.

## Features

### 📡 Stream
- Twitch, YouTube, Kick or your own server, and **several at once**
- **Upright picture (9:16)** alongside the normal one, with its own layout
- Checklist before going live, and a report after each stream
- Automatic reconnect, replay buffer, virtual camera (Windows)

### 🎬 Picture
- Screen, window, game, camera, browser, images, videos and text
- Filters, transitions, studio mode, multiview and undo
- **Overlay designs:** finished scenes in one look, in your colours
- Draw on the stream's picture, turn replays into videos for TikTok, Shorts and Reels

### 🔊 Sound
- Mixer with filters, tracks, push-to-talk and voice activation
- Music that gets quieter while you speak
- Loudness meter that tells you whether to turn up or down
- Soundboard with hotkeys

### 💬 Community
- **One chat** for Twitch, YouTube and Kick, with moderation for Twitch
- Alerts, goal bar and tips from Streamlabs or StreamElements
- Channel points, raids, shoutouts, giveaways and a chat bot
- Guests by link through VDO.Ninja

### ✨ Extras
- Live captions in German and English, made on your own PC
- PNGTuber, VTube Studio, Now Playing, spin wheel and more widgets
- League of Legends: match history and automatic replays
- Works with Stream Deck and other tools that speak obs-websocket

### 👀 Watch
- Watch Twitch channels, two at a time if you like
- Chat and moderate there without leaving Onyxcast

### 🎨 Your own look
- Move, resize, float or close every panel; save layouts
- Themes you can edit, with your own colours and fonts
- Small [plugins](examples/plugins) can add panels of their own

## Good to know

- **Your logins stay on your computer**, in the system's password store, never in a settings file or a log.
- **Twitch, YouTube and Kick** need an app you register there yourself, for free. Settings → Accounts & Alerts shows how.
- **Not on the Mac yet:** virtual camera and the in-game overlay. [All differences](docs/concept.md#86-macos)
- **OBS plugins** for sources, filters and encoders work: put them in `%ProgramData%\onyxcast\plugins`. Those that add windows to OBS don't.
- **Found a problem?** Open an [issue](https://github.com/D3nisty/onyxcast/issues), say what you did, and attach the newest log: `%APPDATA%\Onyxcast\logs` on Windows. Logs contain no stream keys or passwords.

## For developers

Onyxcast is written in Rust with [Slint](https://slint.dev) for the interface.

- **[Building](docs/building.md):** Tools, commands, tests, packages and the crates
- **[Concept](docs/concept.md):** How every part works and why
- **[Status](docs/status.md):** What is done and what is open

## License

Copyright (C) 2026 D3nisty. [GPL-3.0-or-later](LICENSE).

libobs is GPL-2.0-or-later, and Slint is used under the GPLv3. Onyxcast is not affiliated with the OBS Project.
