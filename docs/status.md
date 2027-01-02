# Where Onyxcast stands

As of 2027-01-02, version 0.2.0-beta.4. [`concept.md`](concept.md) says how each part works; this page only says what is done and what is open. Tick things off here as they are finished.

## Done last

- **macOS** (`0e75b90`, §8.6): Onyxcast builds, runs and is packaged on a Mac.
- **Soundboard** (`51974ef`, §5.54): a panel with a button for each sound, own volume, repeating, global hotkeys and "Stop all".
- **Ducking** (`3e4e154`, §5.55): music and game sound get quieter while the streamer speaks, for each mixer channel.
- **Giveaway** (`2f7995a`, §5.56): viewers write a keyword in the chat, a panel draws the winner, an alert shows them.
- **Loudness** (`1d1a3fd`, §5.57): a line in the mixer shows how loud the stream is in LUFS and says whether to turn the sound up or down.
- **Audio visualizer** (`ae9321d`, §5.58): a source with bars, blocks, mountains, a sound wave or a ring that move with the sound.
- **Stream report** (§5.59): a panel with viewers, chat, dropped frames and loudness of the latest 50 streams, in numbers, words and two charts.
- **VTube Studio's hotkeys** (§5.60): a panel with the hotkeys of the loaded model; channel points, moments in League of Legends, followers, subs, bits, tips, raids and scenes that go live can press them.
- **In-game overlay** (§5.61, Windows only): chat, events and viewers in a window above a borderless game, which mouse clicks pass through. Off at first.
- **Arranging the in-game overlay** (§5.61): chat, activity and viewers are parts of their own, moved and sized with the mouse above the game after a hotkey, or on a small screen in the panel. They snap to the screen and to each other, with a line that shows to what.
- **Song and goal in the in-game overlay** (§5.61), and a text size and background for each part alone.
- **An arrangement per game** (§5.61): a game can have places and sizes of its own for the overlay's parts.
- **Quick buttons in the in-game overlay** (§5.61): mic, marker, clip and scenes while it is arranged.
- **Warnings in the in-game overlay** (§5.61): the mic is muted, the stream lost its connection or pictures, and, if wanted, how long it runs.
- **Theme fonts** (§4.2): a theme can bring its own font files in its folder `fonts`; the theme editor offers them, and a copy of the theme gets them too.
- **Drawing on the stream's picture** (§5.62): with the mouse or a pen in the preview, above every scene: pen, line, arrow, rectangle, ellipse and an eraser. Strokes can disappear by themselves.
- **Checklist before going live** (§5.64): "Go Live" asks first if the microphone is muted, the title is missing or the same as last time, the live scene is empty and the like, and shows the user's own points.
- **Backup** (§5.63): everything set up in Onyxcast in one file, with the scenes' pictures, videos and sounds, and back from it, also on another PC.
- **Upright videos of highlights** (§5.42): the Trim window makes 1080×1920 videos for TikTok, Shorts and Reels: a section of the clip, the whole clip above itself blurred, or the camera on top of the game.
- **Redesign, step 1 of 4: the look** (§4): the theme Onyx Cards, panels as trading cards with a colour for each purpose. Chosen in Settings → Appearance. The other themes look as before.
- **Redesign, step 2 of 4: the order** (§5.2): a rail on the left with six tasks (stream, picture, sound, community, extras, watching). A click opens the shelf beside it with that task’s panels, also while the layout is locked; from there a panel can be dragged into the layout or into a window of its own. One status bar at the top shows live, recording, viewers, title and connection.
- **Redesign, step 3 of 4: scenes as cards** (§5.2): each scene is a small card with its picture and its name; the one on air wears a badge. A button in the panel goes back to the plain list. The mixer sets its channels side by side when there is room, and the Streaming layout is new: preview, scenes and mixer below each other, activity and chat on the right, the sources on the shelf. Layouts somebody has changed stay as they are.
- **All built-in themes as cards** (§4): Base Dark, Base Light, High Contrast and Onyx Night have name plates, frames and one colour per purpose like Onyx Cards, each in its own shades; no theme has yellow in it any more.
- **Narrow panels** (§5.2): tabs show their glyph where the titles don't fit; the Scenes buttons turn to a second page and a mixer channel's buttons move into one menu instead of being cut off; every button with only a glyph says what it does in its tooltip.
- **Redesign, step 4 of 4: the settings** (§5.5): every page is a stack of cards, the open tab lists its cards for jumping to one, and longer explanations wait behind a “?” on the card. Themes are chosen from small pictures. Onyx Cards, by now in dark purple, is the default: settings that name the old default move to it once, and choosing Onyx Night again stays.
- **Points to bet with** (§5.65): viewers collect made-up points in the chat and bet them with `!gamble`; names, chances and limits can be set. Off at first.
- **Videos and music by command** (§5.52): `!video` and `!sr` with an address, beside rewards, bits and tips.
- **Wishes** (§5.66): a chat command can collect what viewers wish for, e.g. games; a panel lists it and picks one by chance.

Checked on the Mac: the unit tests (1229 passed), Clippy, and Clippy for the Windows code from the Mac. All libobs tests passed for the port; after the soundboard, those of the core for `soundboard`, `rewards`, `highlights` and `core` ran again. After ducking, its own test ran, and `push`, `core`, `monitoring` and undo again. The giveaway was tried in the app with the stand-ins for Twitch and Kick. The loudness meter has a test on libobs' mix, and showed a test tone right in the app, also over a stream to the local stand-in; `core`, `monitoring` and `soundboard` ran again after it. The visualizer has a test for every shape, and moved to a test melody in the app. The stream report counted a two-minute stream to the local stand-ins right; its long charts were tried with made-up streams. The app was used by hand in the background.

## Open: to try by hand

**On Windows.** The libobs tests and the app itself ran there on 2026-12-30: a stream to the local stand-in with a browser source and a recording, the soundboard, a giveaway with made-up viewers, the loudness line, every shape of the visualizer (Direct3D paints them right) and the stream report. Still open, as they need somebody's voice, ears or files:

- [ ] Soundboard: add files with the plus sign, press a hotkey, hear a sound yourself
- [ ] Ducking: speak while music plays (its libobs test passes)
- [ ] Loudness: compare with another LUFS meter
- [ ] An upright video of a real replay: do sound and picture fit by ear, does TikTok or YouTube take it?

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

- [ ] VTube Studio: allow the connection, press hotkeys, change the model
- [ ] A stream to a real platform, first to Twitch
- [ ] Twitch: channel points, sub train, chat bot with points, wishes and video commands, watching other channels
- [ ] A giveaway with real viewers, also on YouTube and Kick
- [ ] The stream report after a real stream: do viewers and chat match what Twitch says?
- [ ] Twitch Enhanced Broadcasting: Twitch may refuse a client it doesn't know (§5.31)
- [ ] League of Legends: match history and automation (§5.40, §5.41)
- [ ] The in-game overlay above a real game: does it show, does it cost frames, does the game keep the mouse? After arranging it with the hotkey: is the game in front again, and has it the mouse back?
- [ ] A real SRT and WHIP server, and a delayed stream (§5.5)

**Elsewhere**

- [ ] Moving the window between monitors with different scale factors
- [ ] Memory compared with OBS on the same scene (§6)

## Open: to build or decide

- [ ] Releases: the workflow makes the Windows version without the Sony camera helper. It also makes the Mac's for both chips (tried 2026-12-30 without publishing: all three were built, the unit tests pass on Intel too); nobody has opened the app from the Intel package yet
- [ ] Signing: Windows warns about the unsigned program; on the Mac it is neither signed with a certificate nor notarized, so macOS refuses the first start and forgets permissions with each new build. Both need paid certificates.

**Missing on the Mac:** the virtual camera (needs Apple's paid signature), the Sony camera helper, `onyxcast record`, and "Now playing" from browsers (macOS doesn't tell). Captures in a scene collection from the other system have to be added anew.

## Next, in this order

The redesign (§4), in four steps that are each tried and committed on their own:

- [x] Look: the theme Onyx Cards
- [x] Order: a rail with the tasks, a shelf for panels that are not in the layout, one status bar
- [x] Scenes as cards with pictures, the mixer in columns, a new Streaming layout
- [x] Settings and dialogs; Onyx Cards is the default

After that, what comes next is up to the owner.

Small things known:

- [x] A captured window vanished from the picture while it was minimised. It goes on live now, as if it were only behind others (§5.67); off in the source's right-click menu
- [x] Showing an empty scene flashed what was last painted under the preview (its "Starting libobs…") for one frame. Whatever a hidden preview uncovers is now filled with the theme's colour first
- [x] A window that is shown again or grows was see-through for one frame where nothing was painted yet, e.g. a white patch in Properties. It is filled with the theme's colour first
- [x] Tooltips were cut off where the preview or another native view begins. The view gets a hole where the tooltip is (§3.3); not on the Mac yet
- [ ] Whether the setup assistant opens by itself on a fresh install was never tried
- [ ] The windows of the installer were never looked at, only the silent way was tried
