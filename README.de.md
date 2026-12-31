<div align="center">

<img src="crates/onyxcast/assets/onyxcast.svg" width="96" alt="">

# Onyxcast

**Streamen und Aufnehmen mit einer Oberfläche, die du dir selbst einrichtest.**<br>
Mit libobs, der Technik hinter OBS Studio. Für Windows und macOS, kostenlos und quelloffen.

[English](README.md) · **Deutsch**

[**Download**](https://github.com/D3nisty/onyxcast/releases) · [Funktionen](#funktionen) · [Erste Schritte](#erste-schritte) · [Hilfe](#gut-zu-wissen) · [Selbst bauen (Englisch)](docs/building.md)

<img src="docs/images/onyxcast-de.png" width="900" alt="Onyxcast mit Vorschau, Szenen, Mixer, Aktivität und Chat">

<sub>Das neue Aussehen, ab der nächsten Version dabei</sub>

</div>

> [!NOTE]
> Onyxcast ist eine **Beta**. Bisher wurde es vor allem mit lokalen Servern getestet. Mach also vor einem großen Stream erst einen kurzen Teststream. Die Mac-Version ist viel weniger getestet als die für Windows.

## Download

Lade die neueste Version unter [**Releases**](https://github.com/D3nisty/onyxcast/releases) herunter. Diese Datei brauchst du:

| Dein Computer | Datei |
|---|---|
| Windows 10 oder 11 | `…-setup.exe` (Installationsprogramm, empfohlen) |
| Windows, ohne Installation | `…-win64.zip` |
| Mac mit M-Chip, ab macOS 13 | `…-macos-arm64.dmg` |
| Mac mit Intel, ab macOS 13 | `…-macos-x64.dmg` |

Die Dateien sind nicht signiert, deshalb fragt dein System vor dem ersten Start einmal nach:

<details>
<summary><b>Windows: Installationsprogramm</b></summary>

1. Datei starten. Sie installiert nur für dein Konto und braucht keinen Administrator.
2. Zeigt Windows „Der Computer wurde durch Windows geschützt“, klicke auf **Weitere Informationen** → **Trotzdem ausführen**.

</details>

<details>
<summary><b>Windows: ZIP-Datei</b></summary>

1. Rechtsklick auf die ZIP-Datei → **Eigenschaften** → **Zulassen** ankreuzen → **OK**.
2. In einen eigenen Ordner entpacken.
3. `Onyxcast.exe` starten.

</details>

<details>
<summary><b>Mac</b></summary>

1. Datei öffnen und Onyxcast in **Programme** ziehen.
2. Starten. Beim ersten Mal verweigert macOS das, weil Apple die Version nicht geprüft hat.
3. Systemeinstellungen → **Datenschutz & Sicherheit** öffnen und auf **Dennoch öffnen** klicken.

</details>

## Erste Schritte

1. **Einrichtungsassistent starten:** Einstellungen → Allgemein. Er testet deinen Upload und schlägt gute Werte vor.
2. **Szenen mitbringen:** Einstellungen → Allgemein übernimmt deine Sammlungen aus OBS Studio. Oder du beginnst mit einem fertigen Overlay-Design.
3. **Konten verbinden:** Einstellungen → Konten & Alerts. Dort gibt es für jede Plattform eine Anleitung.
4. **Fenster einrichten:** `Strg+E` drücken und die Panels dorthin ziehen, wo du sie haben willst.

## Funktionen

### 📡 Stream
- Twitch, YouTube, Kick oder ein eigener Server, auch **mehrere gleichzeitig**
- **Hochkant-Bild (9:16)** neben dem normalen, mit eigener Anordnung
- Checkliste vor dem Livegehen und ein Bericht nach jedem Stream
- Automatisches Neuverbinden, Wiederholungspuffer, virtuelle Kamera (Windows)

### 🎬 Bild
- Bildschirm, Fenster, Spiel, Kamera, Browser, Bilder, Videos und Text
- Filter, Übergänge, Studio-Modus, Multiview und Rückgängig
- **Overlay-Designs:** fertige Szenen in einem Look, in deinen Farben
- Ins Streambild zeichnen, aus Replays Videos für TikTok, Shorts und Reels machen

### 🔊 Ton
- Mixer mit Filtern, Spuren, Push-to-Talk und Sprachaktivierung
- Musik, die leiser wird, während du sprichst
- Lautheitsanzeige, die dir sagt, ob du lauter oder leiser stellen solltest
- Soundboard mit Tastenkürzeln

### 💬 Community
- **Ein Chat** für Twitch, YouTube und Kick, mit Moderation für Twitch
- Alerts, Zielleiste und Spenden über Streamlabs oder StreamElements
- Kanalpunkte, Raids, Shoutouts, Verlosungen und ein Chatbot
- Gäste per Link über VDO.Ninja

### ✨ Extras
- Live-Untertitel auf Deutsch und Englisch, direkt auf deinem PC erzeugt
- PNGTuber, VTube Studio, „Läuft gerade“, Glücksrad und weitere Widgets
- League of Legends: Match History und automatische Replays
- Funktioniert mit Stream Deck und anderen Programmen, die obs-websocket sprechen

### 👀 Zuschauen
- Twitch-Kanäle ansehen, auf Wunsch zwei gleichzeitig
- Dort chatten und moderieren, ohne Onyxcast zu verlassen

### 🎨 Dein eigener Look
- Jedes Panel verschieben, vergrößern, abdocken oder schließen und Anordnungen speichern
- Designs mit eigenen Farben und Schriften gestalten
- Kleine [Plugins](examples/plugins) können eigene Panels hinzufügen

## Gut zu wissen

- **Deine Anmeldungen bleiben auf deinem Computer**, im Passwortspeicher des Systems, nie in einer Einstellungsdatei oder einem Log.
- **Twitch, YouTube und Kick** brauchen eine App, die du dort selbst kostenlos anmeldest. Wie das geht, steht unter Einstellungen → Konten & Alerts.
- **Auf dem Mac noch nicht dabei:** virtuelle Kamera und In-Game-Overlay. [Alle Unterschiede (Englisch)](docs/concept.md#86-macos)
- **OBS-Plugins** für Quellen, Filter und Encoder funktionieren: Lege sie in `%ProgramData%\onyxcast\plugins`. Solche, die OBS um Fenster erweitern, gehen nicht.
- **Fehler gefunden?** Schreib ein [Issue](https://github.com/D3nisty/onyxcast/issues), gern auf Deutsch. Beschreibe, was du gemacht hast, und hänge das neueste Log an, unter Windows aus `%APPDATA%\Onyxcast\logs`. Logs enthalten keine Stream-Keys oder Passwörter.

## Für Entwickler

Onyxcast ist in Rust geschrieben, die Oberfläche mit [Slint](https://slint.dev). Die Dokumentation ist auf Englisch.

- **[Bauen](docs/building.md):** Werkzeuge, Befehle, Tests, Pakete und die Teile des Projekts
- **[Konzept](docs/concept.md):** Wie jeder Teil funktioniert und warum
- **[Stand](docs/status.md):** Was fertig ist und was noch fehlt

## Lizenz

Copyright (C) 2026 D3nisty. [GPL-3.0-or-later](LICENSE).

libobs steht unter GPL-2.0-or-later, Slint wird unter der GPLv3 verwendet. Onyxcast gehört nicht zum OBS-Projekt.
