---
name: Onyxcast
description: "A streaming app for the desktop whose panels are cards: colour says what each one is for."
colors:
  bg-app: "#1F1436"
  bg-panel: "#150C27"
  bg-raised: "#322256"
  border: "#432F70"
  fg-primary: "#F5F0FF"
  fg-muted: "#B3A4D3"
  fg-on-accent: "#FFFFFF"
  accent: "#7C4FE8"
  accent-text: "#A07FEF"
  kind-stream: "#E5DBFC"
  kind-picture: "#A486FD"
  kind-sound: "#5BD0CF"
  kind-community: "#EC86E4"
  kind-extras: "#FA9BAC"
  kind-watching: "#86AEF7"
  live: "#DC2743"
  live-text: "#E87287"
  rec: "#FF9D73"
  meter-green: "#5BD0CF"
  meter-yellow: "#FF9A3C"
  meter-red: "#FF4D61"
  meter-trough: "#432F70"
typography:
  title:
    fontFamily: "Sofia Sans Semi Condensed"
    fontSize: "19px"
    fontWeight: 700
  plate:
    fontFamily: "Sofia Sans Semi Condensed"
    fontSize: "15px"
    fontWeight: 700
  body:
    fontFamily: "Sofia Sans Semi Condensed"
    fontSize: "15px"
    fontWeight: 400
  button:
    fontFamily: "Sofia Sans Semi Condensed"
    fontSize: "15px"
    fontWeight: 500
  label:
    fontFamily: "Sofia Sans Semi Condensed"
    fontSize: "13px"
    fontWeight: 400
  status:
    fontFamily: "Sofia Sans Semi Condensed"
    fontSize: "13px"
    fontWeight: 700
    letterSpacing: "1px"
  numbers:
    fontFamily: "Cascadia Mono"
    fontSize: "13px"
    fontWeight: 400
rounded:
  sm: "6px"
  md: "9px"
  lg: "12px"
spacing:
  xs: "4px"
  sm: "8px"
  md: "12px"
  lg: "16px"
components:
  button:
    backgroundColor: "{colors.bg-raised}"
    textColor: "{colors.fg-primary}"
    typography: "{typography.button}"
    rounded: "{rounded.md}"
    padding: "0 12px"
    height: "34px"
  button-primary:
    backgroundColor: "{colors.accent}"
    textColor: "{colors.fg-on-accent}"
    rounded: "{rounded.md}"
    padding: "0 12px"
    height: "34px"
  button-end-stream:
    backgroundColor: "{colors.bg-app}"
    textColor: "{colors.live-text}"
    rounded: "{rounded.md}"
    padding: "0 12px"
    height: "34px"
  button-icon:
    backgroundColor: "{colors.bg-raised}"
    textColor: "{colors.fg-muted}"
    rounded: "{rounded.md}"
    size: "34px"
  panel-card:
    backgroundColor: "{colors.bg-panel}"
    textColor: "{colors.fg-primary}"
    rounded: "{rounded.lg}"
  name-plate:
    backgroundColor: "{colors.kind-picture}"
    textColor: "{colors.bg-app}"
    typography: "{typography.plate}"
    height: "32px"
  rail-button-open:
    backgroundColor: "{colors.kind-picture}"
    textColor: "{colors.bg-app}"
    rounded: "{rounded.md}"
    height: "58px"
  shelf-chip:
    backgroundColor: "{colors.bg-raised}"
    textColor: "{colors.fg-primary}"
    rounded: "{rounded.md}"
    padding: "0 8px"
    height: "32px"
  scene-card:
    backgroundColor: "{colors.bg-raised}"
    textColor: "{colors.fg-primary}"
    rounded: "11px"
  scene-card-live:
    backgroundColor: "{colors.live}"
    textColor: "{colors.fg-on-accent}"
    rounded: "11px"
  list-row-selected:
    backgroundColor: "{colors.accent}"
    textColor: "{colors.fg-on-accent}"
    rounded: "{rounded.md}"
    height: "32px"
  text-field:
    backgroundColor: "{colors.bg-app}"
    textColor: "{colors.fg-primary}"
    rounded: "{rounded.sm}"
    padding: "0 8px"
    height: "34px"
---

# Design System: Onyxcast

## Overview

**Creative North Star: "The Card Table"**

Onyxcast is a table of cards on a dark purple playmat. Each panel is a card. A solid name plate in its top left corner says what it is, and the colour of the plate says what it is for. There are more than 25 panels, so people find them by colour and task first and by name second.

The app usually sits on a second monitor beside a bright game, in a dim room, for hours. So the ground is dark and calm, and strong colour is kept for the plates and for things that are on. Being live is the loudest state in the window: a red lamp and a red scene card.

This file describes the default theme, Onyx Cards. Users can switch themes, change every colour, font and size, and arrange the panels as they like. The hex values here are the values of that one theme. Components never contain them; they read tokens.

The other built-in themes follow the same pattern with their own ground: Base Dark is graphite with a blue accent, Onyx Night is midnight blue, Base Light has white cards on pale lilac and deep plates with white text, and High Contrast is black with bright plates and full-colour frames. The six kinds keep their hue in every theme (violet is always picture, teal is always sound); only the shade changes.

**Key Characteristics:**
- Dark purple ground, near-black purple cards, six bright plate colours.
- One plate colour for each task, the same on the rail, the shelf, the panels and the settings.
- Red is the sign for live.
- A narrow, friendly typeface that fits long labels into small panels.
- Compact controls, mostly icon buttons.
- Flat and still: no gradients or glows on the controls, and hardly any motion.

## Colors

Jewel tones on dark purple: the ground stays quiet so the plates can speak.

### Primary
- **Playing Violet** (`accent`, #7C4FE8): the main button of a panel, a selected row, a ticked box, a slider's filled part, the focus ring. White text on it reads at 5.1:1.
- **Light Violet** (`accent-text`, #A07FEF): the accent as text or as a small icon. The app works it out from the accent: it moves towards the main text colour just far enough to reach 4.5:1 on all three backgrounds.

### Secondary: the six kinds of panel

| Kind | Token | Plate colour | Panels |
|---|---|---|---|
| Stream | `kind-stream` | **Pale Lilac** #E5DBFC | Controls, Stats, Stream Info, Captions, Stream Report |
| Picture | `kind-picture` | **Lavender** #A486FD | Preview, Scenes, Sources, Transitions, Vertical Preview, Camera, Multiview, Guests, Drawing, Highlights |
| Sound | `kind-sound` | **Teal** #5BD0CF | Mixer, Soundboard |
| Community | `kind-community` | **Orchid** #EC86E4 | Chat, Activity, Twitch Actions, Video Requests, Giveaway |
| Extras | `kind-extras` | **Rose** #FA9BAC | VTube Studio, In-Game Overlay, plugin panels, browser docks |
| Watching | `kind-watching` | **Sky Blue** #86AEF7 | the channel list, player and chat for other people's channels |

The app picks the text on a plate: white, the window background or the main text colour, whichever reads best. In this theme that is dark purple on all six plates, at 6.1:1 or better.

### Tertiary: states
- **Live Red** (`live`, #DC2743): the live lamp and the live scene card are filled with it. The button that ends the stream and a muted channel's button only have a frame in it. The app also uses it for errors, invalid fields and a spot where a panel does not fit. White text on it reads at 4.8:1.
- **Light Red** (`live-text`): the live red as text or as a small icon, worked out from it in the same way as Light Violet.
- **Recording Peach** (`rec`, #FF9D73): the recording lamp and button, reconnecting, and warnings that are not errors.
- **Meter colours** (`meter-green` #5BD0CF, `meter-yellow` #FF9A3C, `meter-red` #FF4D61): level meters, with changes at -20 dB and -9 dB. The token kept its old name, the colour is orange.

### Neutral
- **Playmat** (`bg-app`, #1F1436): the window behind the cards, and the inside of text fields.
- **Card Ground** (`bg-panel`, #150C27): panels, the task rail, the settings list, the area around the preview picture.
- **Raised Purple** (`bg-raised`, #322256): buttons, cards at rest, hovered rows, tooltips.
- **Line Purple** (`border`, #432F70): outlines, dividers, slider tracks. The empty part of a meter has the same colour in a token of its own (`meter-trough`).
- **Lilac White** (`fg-primary`, #F5F0FF): main text.
- **Muted Lilac** (`fg-muted`, #B3A4D3): labels, hints, quiet icons. It keeps at least 6:1 on every background.

### Named Rules
**The Six Kinds Rule.** Every panel belongs to one of the six kinds and wears that kind's colour. A new panel picks a kind; it does not get a colour of its own.

**The Red Means Live Rule.** On plates, buttons and lamps, red means live, ending the stream or muted. The lamp and the live scene card are the only solid red, so the state is louder than the button that ends it. Never use it as decoration, and never as the colour of a kind.

**The No Yellow Rule.** No yellow anywhere in the interface. The warning part of a level meter is orange.

**The Tokens Only Rule.** Components read colours, fonts, sizes, spacing and corners from the `Theme` global. A hex value in a component breaks every other theme.

**The 4.5 Rule.** Text needs a contrast of at least 4.5:1 on its background, in every built-in theme; High Contrast needs 7:1. Use `fg-primary`, `fg-muted`, `accent-text` or `live-text` for text, never `accent` or `live`. A test checks this for every built-in theme.

## Typography

**Text font:** Sofia Sans Semi Condensed, shipped with the app
**Number font:** Cascadia Mono

The text font is narrow but round, so German and English labels fit into small panels without looking squeezed. Its digits all have the same width, so running times do not jump.

### Hierarchy
- **Title** (700, 19px): the few large headings, for example a panel's name on its box in edit mode.
- **Plate** (700, 15px): the name plate of a panel. Plates on settings cards use 600.
- **Body** (400, 15px): rows, chat, form text. 600 marks something important, 700 a selected row.
- **Button** (500, 15px): button text; 600 on filled buttons.
- **Label** (400, 13px): hints, tooltips, small captions. Rail names use 600, or 700 when open.
- **Status** (700, 13px, 1px letter spacing): lamps such as LIVE and REC. Only there.
- **Numbers** (400, 13px, Cascadia Mono): times, bitrate, lost frames, dB values, hotkeys.

### Named Rules
**The Three Sizes Rule.** Text uses the three theme sizes, small, normal and large (13, 15 and 19px here). Small steps from them are written as a sum on the token, so everything grows together when a user changes the size.

**The Room Rule.** Text that may be too long is cut with an ellipsis or wraps. A cut button label shows whole in a tooltip.

## Layout

The main window has fixed parts and free parts. Fixed: the task rail on the left (84px wide) and the status bar on top (38px high). Between and below them, the user places the panels.

- **Task rail:** the six kinds on top; Mini, Arrange and Options at the bottom. A click on a kind opens the shelf.
- **Shelf:** a column beside the rail (320px at first, from 240 to 640px). Chips on top list the panels of that kind, and the chosen one opens below. The shelf works while the layout is locked, and does not change it. Panels that already have a place in the layout carry a tick.
- **Status bar:** always in the same order: the live lamp with its time, recording, viewers, title and stream health, layout presets, Record, Go live or End stream.
- **Panel area:** panels can be docked, stacked as tabs, floated in windows of their own, or placed on a grid of 24 by 16 cells.
- **Spacing:** steps of 4, 8, 12 and 16px. 8px is the normal gap around the window and inside a panel, 4px sits between buttons that belong together, 12px pads settings cards. Docked panels are 6px apart.
- **Row and control height:** both follow the text size (32px and 34px at normal text).

**Small windows.** The window is designed for 1280 by 820px. In a smaller one the whole interface shrinks evenly, down to 0.6, instead of squeezing the panels. Below 1100px of width, Record, Go live and the edit bar show only icons. The settings window (780px wide at first) shows only icons in its list below 620px.

### Named Rules
**The Locked Table Rule.** Panels only move in edit mode, which has a button to start and one to finish. Outside it, a slip of the mouse changes nothing.

**The Clear Preview Rule.** The preview is a native window that the graphics engine draws into. It covers everything the interface draws in the same place. So put controls beside it, never on it, and open choices inline or in a window of their own. In edit mode the picture steps aside, so the drop marks and the panel library can be seen.

## Elevation & Depth

Depth comes from tone: Card Ground is darker than the playmat, Raised Purple is lighter. Panels, buttons and cards at rest have no shadow. The live scene card is raised by position alone: it sits 3px higher than the others.

### Shadow Vocabulary
- **Popup** (`0 10px 24px #07031099`): the theme's shadow token for things that float. Today's floating parts still use fixed black shadows; new ones should use the token.

### Named Rules
**The Only When Lifted Rule.** A shadow means that something floats above the table right now: a dragged panel, a row's menu, the panel library. Nothing that lies on the table has one.

## Shapes

- **Large corners** (12px): panels and settings cards.
- **Medium corners** (9px): buttons, chips, list rows, rail buttons.
- **Small corners** (6px): text fields, tick boxes, tooltips, small badges.
- **The name plate** lies flush in the card's top left corner. That corner follows the card, the opposite one at the bottom right is medium, and the other two are square.
- **Card frames** are 2px wide, in the plate's colour mixed with Card Ground (36% colour). In a theme with strong borders of its own (High Contrast) they show the full colour.
- **Hairlines** (1px) are for dividers and fields. They have a token of their own, which keeps them visible when the interface is scaled down.

Icons are the system's own line icons (Segoe Fluent Icons), always from the shared `Icons` list. They sit in one tone and are never drawn by hand.

## Components

### Buttons
Compact and solid, with a clear state.
- **Shape:** 34px high, medium corners, 12px of padding on both sides.
- **Normal:** Raised Purple with Lilac White text; an icon alone is Muted Lilac until hovered.
- **Main action:** Playing Violet with white text, for the main thing to do in a panel or dialog.
- **Recording:** filled with Recording Peach while it is on.
- **End stream, muted:** a frame and text in red, filled only while the mouse is on it.
- **Flat:** no fill until hovered, for toolbars.
- **Hover, press:** the fill gets lighter, then darker.
- **Focus:** a 2px ring in the accent colour.
- **Disabled:** 45% opacity. The tooltip still works and can say why.
- **Icon buttons:** the normal form for common actions. Each has a name for screen readers and needs a tooltip that says what it does; some buttons still lack the tooltip.
- **Mode buttons:** a mode, such as Resize or Crop, stays on until it is clicked again. It is tinted violet with a thin light outline. No mode depends on holding a key.

### Name plates and panel cards
The signature of the system.
- The shown tab is the plate: solid colour, an icon and the panel's name.
- Other tabs in the same group have no fill; their name is written in their kind's colour.
- The frame of the card follows the shown tab.
- In edit mode the frames get stronger, tabs get a close button, and the header gets a button to float the group.
- The preview's toolbar stands beside its plate, in the same row, so the picture gets the height.
- Actions for the whole panel, such as clearing the activity list, are icon buttons at the right end of the plate's row.
- All built-in themes have plates. An own theme can switch them off (`panel.plates = false`); then the shown tab has a line under it. Every component has to look right both ways.

### Task rail and shelf chips
- **Rail button:** an icon in its kind's colour over its name. Open, the whole button becomes a plate. Up to 58px high; in a low window only the icon stays.
- **Chip:** 32px high with an icon in the kind's colour. Open: a solid plate. In the layout already: an outline and a tick. Otherwise: Raised Purple.

### Scene cards
- A 16:9 picture of the scene with its name below, 11px corners, at most 220px wide. The picture is a still, not a live view, so it costs nothing while idle.
- **Selected:** the card is filled with Lavender, the colour of the Picture kind.
- **Live:** filled with Live Red, 3px higher, with a LIVE badge on the picture.
- The user can switch to a plain list.

### Status lamps
Like the light above a studio door.
- **Off:** Card Ground with a thin outline and Muted Lilac text.
- **About to change** (connecting, ending, saving): coloured text and a light tint.
- **On:** solid Live Red or Recording Peach, with the running time in the number font.

### Lists
- Rows are 32px high with medium corners. Hover: Raised Purple. Selected: solid Playing Violet with white, bold text; the row's icons and tick box turn white too.

### Fields, tick boxes and sliders
- **Text field:** Playmat fill, thin outline, small corners. Focus: a 2px accent outline. Wrong value: a red outline, with the reason in words.
- **Tick box:** filled violet with a white tick when on.
- **Slider:** a 4px track filled with violet and a round Muted Lilac knob. It works with the mouse, the arrow keys and a screen reader.

### Settings cards
- The same card as a panel: a plate with the card's name in the colour of its kind, and a matching frame.
- Long explanations are hidden behind a round question mark in the top right corner. Warnings and anything the user must know always show.
- The list on the left names the cards of the open tab, and a click goes there. The search field on top finds any option.

### Panel library
- The headings are the six kinds, in the rail's order; users can rename them and add their own. Each panel's icon has the colour of its kind, paler while the panel is hidden.

### Level meters
- Two thin bars (5px) per channel, split into segments of 3 dB, with a mark for the peak. A muted channel dims its bars but keeps the empty track visible. In a very low mixer each channel gets one line with its name, volume and mute button, and a single bar.

### Motion
- State changes are instant. Two things move: the frame that marks a search result in the settings fades out in 450ms, and the window for adding a source shows a small moving sample of what each kind does.

## Do's and Don'ts

### Do:
- **Do** give every new panel one of the six kinds and let the plate, frame, rail and chip take their colour from it.
- **Do** read every colour, font, size and corner from the theme tokens.
- **Do** check a new component in Onyx Cards, Base Light and High Contrast, with plates on and off.
- **Do** keep text at 4.5:1 or better, and use `accent-text` when the accent is needed as text.
- **Do** give every icon button a tooltip and a name for screen readers.
- **Do** say a state in words or with an icon as well as with colour.
- **Do** make it work in a small window: text ends in an ellipsis or wraps, and buttons fall back to their icons.
- **Do** keep an idle window idle: draw again only when something changes.

### Don't:
- **Don't** draw anything over the native preview.
- **Don't** write a hex value into a component.
- **Don't** use red for decoration or for a kind of panel.
- **Don't** use yellow.
- **Don't** add a seventh plate colour for a single panel.
- **Don't** move or resize panels outside edit mode.
- **Don't** hide a mode behind holding a key.
- **Don't** add a shadow to something that is not floating.
