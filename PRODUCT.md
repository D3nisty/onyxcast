# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

(Inferred note: Onyxcast is a native Windows desktop app built with Rust and Slint, not a web page. "web" is the closest schema value; treat every surface as a desktop app window.)

## Users
One streamer (the developer) who streams games on Twitch from Windows. The app runs on the secondary monitor (1920×1080) while the game runs on the primary one. Two equal jobs:
- **Setup:** build scenes and sources, crop and place captures, set up alerts, the chat overlay and settings.
- **Live:** glance over during a stream to check status, chat, alerts and audio, and only sometimes click.

## Product Purpose
A personal streaming and recording client that works like OBS Studio. It uses the libobs engine with its own UI, which you can fully customise with themes, layout presets, dockable panels and a mini mode. It aims to use few resources: no CPU while idle and redraws only on change. Success means a stream you can set up quickly and trust at a glance while you game.

## Positioning
Twitch is built in natively, with no browser sources: chat with emotes, badges and 7TV, an activity feed, tips, alerts, a goal bar and a chat overlay. It sits on the OBS engine, so OBS engine plugins and scene collections work, but the UI is far lighter than OBS's Qt one and every panel can be moved.

## Operating Context
- Windows 10/11.
- The secondary monitor sits next to a fullscreen game.
- Small windows must work: the UI scales down to 0.6.
- The preview is a native child window that nothing in Slint can draw over.
- OBS-style dialog windows are used for Settings and Properties.

## Capabilities and Constraints
- **Panels:** Preview, Scenes, Sources, Mixer, Controls, Stats, Chat, Activity, Stream Info, and UI plugin panels.
  - All of them are dockable, can be shown as tabs and can float in their own windows.
  - Layout presets: Streaming, Recording, Minimal, Reset.
  - More panels are welcome.
- **Interaction:**
  - Modes are switched with buttons, never by holding keys (e.g. Resize/Crop).
  - Buttons are universal icon buttons.
  - Mouse cursors must be clear.
- **Themes:**
  - Themes are `theme.toml` token files with hot reload.
  - Components read only tokens.
  - User themes and the theme switcher must keep working.
  - The redesigned look becomes the default theme.
- **Technical:**
  - Slint 1.19 uses the software renderer (keep effects cheap).
  - Icons use the Segoe Fluent Icons glyphs.
  - Fonts must be installed fonts.
- **Clunky today (inferred from user feedback):**
  - Opening, closing and moving panels feels clunky.
  - The UI is cramped and busy.
  - Live and recording status is unclear at a glance.
  - Settings, source options and actions are hard to find.
  - It looks generic and dull.

## Brand Commitments
- The name is Onyxcast.
- The violet accent is NOT a commitment; it may change.

## Evidence on Hand
Real app, real panels, real Twitch data at run time. No marketing claims needed.

## Product Principles
1. Status first: live, recording and health are readable from across the desk.
2. Calm until it matters: quiet while idle, loud only for state changes.
3. Everything movable, and obviously so.
4. Find it where you expect it: actions live next to what they act on.
5. Light on resources: no decoration that costs redraws.

## Accessibility & Inclusion
Built-in themes meet WCAG AA, and High Contrast meets AAA (tests enforce this).
