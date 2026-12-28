# Where Onyxcast stands

As of 2026-12-28, version 0.2.0-beta.2. [`concept.md`](concept.md) says how each part works; this page only says what is done and what is open. Tick things off here as they are finished.

## Done last

- **macOS** (`ffce9fd`, §8.6): Onyxcast builds, runs and is packaged on a Mac.
- **Soundboard** (`c00dbdf`, §5.54): a panel with a button for each sound, own volume, repeating, global hotkeys and "Stop all".

Checked on the Mac: the unit tests (1185 passed), Clippy, and Clippy for the Windows code from the Mac. All libobs tests passed for the port; after the soundboard, those of the core for `soundboard`, `rewards`, `highlights` and `core` ran again. The app was used by hand in the background.

## Open: to try by hand

**On Windows.** Neither of the two was started there by hand; from the Mac their code was only checked.

- [ ] The libobs tests (`-- --ignored`); CI runs only the others
- [ ] Start the app, stream or record for a moment, browser source, quit
- [ ] Soundboard: add files, play, hotkeys

**On the Mac.** These need the app in front, a device or somebody's OK:

- [ ] Soundboard: add files with the plus sign, set a hotkey and press it, hear a sound yourself
- [ ] Right-click menus, the ⌘ shortcuts, mini mode
- [ ] The finished package: open the `.dmg`, allow the first start, macOS' questions for camera, microphone and screen
- [ ] Projectors, floating panels, window capture, a camera
- [ ] "Now playing" with Music and Spotify

**With real services and games.** So far there were only stand-ins:

- [ ] A stream to a real platform, first to Twitch
- [ ] Twitch: channel points, sub train, chat bot, watching other channels
- [ ] Twitch Enhanced Broadcasting: Twitch may refuse a client it doesn't know (§5.31)
- [ ] League of Legends: match history and automation (§5.40, §5.41)
- [ ] A real SRT and WHIP server, and a delayed stream (§5.5)

**Elsewhere**

- [ ] Moving the window between monitors with different scale factors
- [ ] Memory compared with OBS on the same scene (§6)

## Open: to build or decide

- [ ] Releases: the workflow only makes the Windows version; the Mac's is made by hand with `cargo xtask package`
- [ ] Signing: Windows warns about the unsigned program; on the Mac it is neither signed with a certificate nor notarized, so macOS refuses the first start and forgets permissions with each new build. Both need paid certificates.

**Missing on the Mac:** the virtual camera (needs Apple's paid signature), the Sony camera helper, `onyxcast record`, and "Now playing" from browsers (macOS doesn't tell). Captures in a scene collection from the other system have to be added anew.

## Ideas for next

Not decided, in the order suggested:

1. **Ducking:** music and game sound get quieter while the streamer speaks
2. **Giveaway:** draw a winner from the chat
3. **Loudness meter** (LUFS) for the stream
4. **Audio visualizer** as a source
5. **Stream report** after the stream: viewers, chat, dropped frames
6. **Drawing** on the stream's picture
