// A stand-in for YouTube and Twitch clips, to try out video requests
// (docs/concept.md §5.52) without either. Only this PC can reach it.
//
//   node tools/video-mock.mjs [--port 8094]
//   ONYXCAST_VIDEO_MOCK=http://127.0.0.1:8094  (debug builds only)
//
// Addresses of videos to ask for:
//   https://youtu.be/mock0000001   plays for 12 seconds (any id does)
//   https://youtu.be/long0000001   10 minutes
//   https://youtu.be/gone0000001   doesn't exist
//   https://youtu.be/only0000001   only on YouTube, says so at once
//   https://youtu.be/late0000001   only on YouTube, says so when it is to play
//   https://youtu.be/mute0000001   never begins
//   https://clips.twitch.tv/MockClip
//
// GET /log lists the requests that came in.
import http from "node:http";

const at = process.argv.indexOf("--port");
const port = at > 0 ? Number(process.argv[at + 1]) : 8094;
const log = [];

// What YouTube's script gives the page: a player with its events.
const api = `
window.YT = { Player: class {
  constructor(id, o) {
    this.o = o; this.id = o.videoId;
    this.length = this.id.startsWith("long") ? 600 : 12;
    const frame = document.createElement("iframe");
    frame.src = o.host + "/embed/" + this.id + "?start=" + (o.playerVars.start || 0);
    frame.allow = "autoplay";
    document.getElementById(id).replaceWith(frame);
    setTimeout(() => o.events.onReady({ target: this }), 300);
  }
  getDuration() { return this.length; }
  state(data) { this.o.events.onStateChange({ target: this, data }); }
  playVideo() {
    if (this.id.startsWith("late")) return this.o.events.onError({ target: this, data: 150 });
    if (this.id.startsWith("mute")) return;
    this.state(3);
    setTimeout(() => this.state(1), 400);
    setTimeout(() => this.state(0), 400 + 1000 * (this.length - (this.o.playerVars.start || 0)));
  }
} };
onYouTubeIframeAPIReady();`;

// A picture that moves, and a quiet tone.
const player = (id) => `<!doctype html><meta charset=utf-8><style>
body { margin: 0; height: 100vh; background: #2050c0; color: #fff; font: 40px sans-serif;
  display: grid; place-items: center; overflow: hidden }
i { position: fixed; bottom: 0; left: 0; height: 24px; width: 100%; background: #ffd000;
  animation: t 12s linear; transform-origin: left } @keyframes t { from { transform: scaleX(0) } }
</style>${id}<i></i><script>
const c = new AudioContext(), o = c.createOscillator(), g = c.createGain();
g.gain.value = 0.1; o.connect(g).connect(c.destination); o.start();
</script>`;

http
  .createServer((req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    if (url.pathname !== "/log") log.push(`${req.method} ${req.url} (${req.headers.referer ?? "no referer"})`);
    const send = (status, type, body) => {
      res.writeHead(status, { "Content-Type": type });
      res.end(body);
    };
    if (url.pathname === "/log") return send(200, "application/json", JSON.stringify(log));
    if (url.pathname === "/oembed") {
      const id = new URL(url.searchParams.get("url")).searchParams.get("v");
      if (id.startsWith("gone")) return send(404, "text/plain", "Not Found");
      if (id.startsWith("only")) return send(401, "text/plain", "Unauthorized");
      const about = { title: `A video called ${id}`, author_name: "Mock Channel" };
      return send(200, "application/json", JSON.stringify(about));
    }
    if (url.pathname === "/iframe_api") return send(200, "text/javascript", api);
    if (url.pathname === "/embed") return send(200, "text/html", player(`clip ${url.searchParams.get("clip")}`.replace(/[<&]/g, "")));
    if (url.pathname.startsWith("/embed/")) return send(200, "text/html", player(url.pathname.slice(7).replace(/[<&]/g, "")));
    send(404, "text/plain", "Not Found");
  })
  .listen(port, "127.0.0.1", () => console.log(`video mock on http://127.0.0.1:${port}`));
