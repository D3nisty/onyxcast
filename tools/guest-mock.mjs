// A stand-in for VDO.Ninja, for testing guests without connecting to
// anybody (docs/concept.md §5.32). Nothing leaves this PC, and it uses no
// camera and no microphone.
//
//   node tools/guest-mock.mjs [--port 8097] [--tone]
//
// Then start a debug build of Onyxcast with
//   ONYXCAST_GUEST_MOCK=http://127.0.0.1:8097
// and invite a guest. The source shows a moving picture with what the link
// asked for: the bitrate, whether there is sound, whether the IP address is
// hidden, and the first characters of the stream id, so two guests and an
// old and a new link can be told apart. With --tone the page also plays a
// quiet tone (unless the link has no sound), to see it in the mixer; it can
// be heard when the guest is monitored or goes to the desktop sound.
//
// Opening the guest's link in a browser shows the same for that side.
//
// GET /mock/log lists the requests as they came in. The links' secrets are
// behind the "#", so they must not be in there.

import { createServer } from "node:http";

const HOST = "127.0.0.1";
const args = process.argv.slice(2);
const at = args.indexOf("--port");
const port = at < 0 ? 8097 : Number(args[at + 1]);
const tone = args.includes("--tone");
const log = [];

const page = `<!doctype html>
<meta charset="utf-8">
<title>Guest mock</title>
<style>
  html, body { margin: 0; height: 100%; overflow: hidden; background: #000; }
  canvas { display: block; width: 100vw; height: 100vh; }
</style>
<canvas></canvas>
<script>
  const tone = ${tone};
  const link = new URLSearchParams(location.hash.slice(1));
  const view = link.get("view");
  const id = view ?? link.get("push") ?? "";
  const lines = [
    view ? "GUEST" : id ? "THE GUEST'S PAGE" : "NO LINK",
    "id " + id.slice(0, 4) + "\\u2026, password " + (link.get("password") ? "yes" : "NO"),
    view ? link.get("videobitrate") + " kbit/s" : "quality " + link.get("quality"),
    link.has("noaudio") ? "no sound" : "sound",
    link.has("privacy") ? "IP address hidden" : "IP address visible",
  ];
  let hue = 0;
  for (const c of id) hue = (hue * 31 + c.charCodeAt(0)) % 360;
  const canvas = document.querySelector("canvas");
  const g = canvas.getContext("2d");
  function draw(t) {
    const w = (canvas.width = innerWidth), h = (canvas.height = innerHeight);
    g.fillStyle = "hsl(" + hue + " 60% 30%)";
    g.fillRect(0, 0, w, h);
    g.fillStyle = "hsl(" + hue + " 80% 65%)";
    g.beginPath();
    g.arc(w * (0.5 + 0.4 * Math.sin(t / 900)), h * 0.82, h * 0.08, 0, 7);
    g.fill();
    g.fillStyle = "#fff";
    g.font = "600 " + Math.round(h / 12) + "px sans-serif";
    lines.forEach((line, i) => g.fillText(line, w * 0.06, h * (0.16 + i * 0.12)));
    requestAnimationFrame(draw);
  }
  requestAnimationFrame(draw);
  if (tone && view && !link.has("noaudio")) {
    const audio = new AudioContext();
    const gain = new GainNode(audio, { gain: 0.03 });
    const note = new OscillatorNode(audio, { frequency: 220 + hue });
    note.connect(gain).connect(audio.destination);
    note.start();
  }
  // Another link in the same page, as the service handles it.
  addEventListener("hashchange", () => location.reload());
</script>
`;

const server = createServer((request, response) => {
  const url = new URL(request.url, `http://${HOST}`);
  if (url.pathname === "/mock/log") {
    response.setHeader("content-type", "application/json");
    return response.end(JSON.stringify(log, null, 2));
  }
  log.push({ method: request.method, url: request.url, at: new Date().toISOString() });
  if (url.pathname !== "/") {
    response.statusCode = 404;
    return response.end();
  }
  response.setHeader("content-type", "text/html; charset=utf-8");
  response.setHeader("cache-control", "no-store");
  response.end(page);
});
server.on("error", (error) => {
  console.error(`Port ${port}: ${error.message}`);
  process.exit(1);
});
server.listen(port, HOST, () => {
  console.log(`Guest mock on http://${HOST}:${port}`);
  console.log(`Start Onyxcast with ONYXCAST_GUEST_MOCK=http://${HOST}:${port}`);
});
