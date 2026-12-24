// Plays GitHub's list of releases on this PC, for testing the notice about a
// new version without the internet (docs/concept.md §8.5).
//
//   node tools/update-mock.mjs [--port 8092] [--version 9.0.0-beta.1]
//
// Then start a debug build of Onyxcast with
//   ONYXCAST_UPDATE_MOCK=http://127.0.0.1:8092
// It asks some 20 seconds after the start, once a day (`last_check` under
// [updates] in settings.toml), or with Settings > General > Check now.
//
// While it runs, change what it plays with GET or POST /mock/set:
//   ?version=9.1.0     the newest release; with a suffix it is a test version
//                      ("none": nothing published yet, an empty list)
//   ?fail=404          answers with this HTTP status (0: works again)
//   ?slow=5            answers after so many seconds
//   ?notes=long        very long notes ("odd": markup and control characters,
//                      "none": none, "short": a few lines)
// GET /mock/log lists the requests with their headers.

import { createServer } from "node:http";
import { setTimeout as sleep } from "node:timers/promises";

const args = process.argv.slice(2);
const option = (name, fallback) => {
  const at = args.indexOf(name);
  return at < 0 ? fallback : args[at + 1];
};
const port = Number(option("--port", 8092));
const state = { version: option("--version", "9.0.0-beta.1"), fail: 0, slow: 0, notes: "short" };
const log = [];
const RELEASES = "/repos/D3nisty/onyxcast/releases";

const NOTES = {
  short: "## New\r\n- Groups of sources\r\n- The sound can be delayed\r\n\r\n## Fixed\r\n- The clock ran backwards",
  long: Array.from({ length: 400 }, (_, i) => `- Change number ${i + 1}, told at some length`).join("\r\n"),
  odd: "<b>bold</b> <script>alert(1)</script>\r\n[link](https://evil.example/)\u202Ereversed\u0007\r\n\tTab",
  none: null,
};

function release(version) {
  return {
    // A link that must never be opened: the app builds its own.
    html_url: "https://evil.example/onyxcast",
    tag_name: `v${version}`,
    name: `Onyxcast ${version}`,
    draft: false,
    prerelease: version.includes("-"),
    body: NOTES[state.notes] ?? null,
    assets: [],
  };
}

createServer(async (request, response) => {
  const url = new URL(request.url, "http://127.0.0.1");
  const json = (status, value) => {
    response.writeHead(status, { "Content-Type": "application/json" });
    response.end(JSON.stringify(value, null, 2));
  };
  if (url.pathname === "/mock/set") {
    for (const [name, value] of url.searchParams) {
      if (name in state) state[name] = typeof state[name] === "number" ? Number(value) : value;
    }
    return json(200, state);
  }
  if (url.pathname === "/mock/log") return json(200, log);
  log.push({ at: new Date().toISOString(), url: request.url, headers: request.headers });
  console.log(request.method, request.url, request.headers["user-agent"]);
  if (state.slow > 0) await sleep(state.slow * 1000);
  if (state.fail) return json(state.fail, { message: "Not Found" });
  if (url.pathname !== RELEASES) return json(404, { message: "Not Found" });
  json(200, state.version === "none" ? [] : [release(state.version), release("0.1.0")]);
}).listen(port, "127.0.0.1", () => console.log(`GitHub's releases on http://127.0.0.1:${port}`));
