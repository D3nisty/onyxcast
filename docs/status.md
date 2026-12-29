# Where Onyxcast stands

As of 2026-12-29, version 0.2.0-beta.2. [`concept.md`](concept.md) says how each part works; this page only says what is done and what is open. Tick things off here as they are finished.

## Done last

- **macOS** (`0e75b90`, §8.6): Onyxcast builds, runs and is packaged on a Mac.
- **Soundboard** (`51974ef`, §5.54): a panel with a button for each sound, own volume, repeating, global hotkeys and "Stop all".
- **Ducking** (`3e4e154`, §5.55): music and game sound get quieter while the streamer speaks, for each mixer channel.
- **Giveaway** (`2f7995a`, §5.56): viewers write a keyword in the chat, a panel draws the winner, an alert shows them.
- **Loudness** (`1d1a3fd`, §5.57): a line in the mixer shows how loud the stream is in LUFS and says whether to turn the sound up or down.
- **Audio visualizer** (`ae9321d`, §5.58): a source with bars, blocks, mountains, a sound wave or a ring that move with the sound.
- **Stream report** (§5.59): a panel with viewers, chat, dropped frames and loudness of the latest 50 streams, in numbers, words and two charts.

Checked on the Mac: the unit tests (1229 passed), Clippy, and Clippy for the Windows code from the Mac. All libobs tests passed for the port; after the soundboard, those of the core for `soundboard`, `rewards`, `highlights` and `core` ran again. After ducking, its own test ran, and `push`, `core`, `monitoring` and undo again. The giveaway was tried in the app with the stand-ins for Twitch and Kick. The loudness meter has a test on libobs' mix, and showed a test tone right in the app, also over a stream to the local stand-in; `core`, `monitoring` and `soundboard` ran again after it. The visualizer has a test for every shape, and moved to a test melody in the app. The stream report counted a two-minute stream to the local stand-ins right; its long charts were tried with made-up streams. The app was used by hand in the background.

## Open: to try by hand

**On Windows.** None of these was started there by hand; from the Mac their code was only checked.

- [ ] The libobs tests (`-- --ignored`); CI runs only the others
- [ ] Start the app, stream or record for a moment, browser source, quit
- [ ] Soundboard: add files, play, hotkeys
- [ ] Ducking: speak while music plays
- [ ] Giveaway: start one, draw a winner
- [ ] Loudness: play music, compare with another LUFS meter
- [ ] Audio visualizer: every shape once, as Direct3D has not painted it yet
- [ ] Stream report: open it after a stream

**On the Mac.** These need the app in front, a device or somebody's OK:

- [ ] Soundboard: add files with the plus sign, set a hotkey and press it, hear a sound yourself
- [ ] Ducking with a real voice: so far files stood in for the mic. Is 12 dB right, does it come back at the right pace, do key presses leave it alone?
- [ ] Loudness: choose another target from the list
- [ ] Audio visualizer: choose shape and sound from the lists, try it with real music
- [ ] Stream report: choose an older stream from the list
- [ ] Right-click menus, the ⌘ shortcuts, mini mode
- [ ] The finished package: open the `.dmg`, allow the first start, macOS' questions for camera, microphone and screen
- [ ] Projectors, floating panels, window capture, a camera
- [ ] "Now playing" with Music and Spotify

**With real services and games.** So far there were only stand-ins:

- [ ] A stream to a real platform, first to Twitch
- [ ] Twitch: channel points, sub train, chat bot, watching other channels
- [ ] A giveaway with real viewers, also on YouTube and Kick
- [ ] The stream report after a real stream: do viewers and chat match what Twitch says?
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

Not decided:

1. **Drawing** on the stream's picture
