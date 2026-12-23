// Serves the files live captions download from this PC, for testing the
// download without the internet (docs/concept.md §5.33).
//
//   node tools/speech-mock.mjs <folder> [--port 8093] [--mbit N]
//
// The folder holds engine.nupkg, de/ and en/ with each language's four
// files, as crates/onyxcast-services/src/speech.rs names them. Then start a
// debug build of Onyxcast with
//   ONYXCAST_SPEECH_MOCK=http://127.0.0.1:8093
//
// While it runs, change what it plays with GET or POST /mock/set:
//   ?mbit=N          sends only N Mbit/s (0: no limit)
//   ?drop=1          ends every answer half way
//   ?damage=1        changes a byte in every file
//   ?fail=1          answers with HTTP 503

import { createServer } from "node:http";
import { open } from "node:fs/promises";
import { join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

const args = process.argv.slice(2);
const option = (name, fallback) => {
  const at = args.indexOf(name);
  return at < 0 ? fallback : Number(args[at + 1]);
};
if (!args[0] || args[0].startsWith("--")) {
  console.error("usage: node tools/speech-mock.mjs <folder> [--port 8093] [--mbit N]");
  process.exit(1);
}
const folder = resolve(args[0]);
const port = option("--port", 8093);
const state = { mbit: option("--mbit", 0), drop: 0, damage: 0, fail: 0 };
const FILES = /^\/(engine\.nupkg|(de|en)\/(encoder|decoder|joiner)\.onnx|(de|en)\/tokens\.txt)$/;
const CHUNK = 64 * 1024;

createServer(async (request, response) => {
  const url = new URL(request.url, "http://127.0.0.1");
  if (url.pathname === "/mock/set") {
    for (const [name, value] of url.searchParams) {
      if (name in state) state[name] = Number(value);
    }
    response.end(JSON.stringify(state));
    return;
  }
  const range = /^bytes=(\d+)-(\d+)$/.exec(request.headers.range ?? "");
  console.log(url.pathname, request.headers.range ?? "");
  if (state.fail || !range || !FILES.test(url.pathname)) {
    response.writeHead(state.fail ? 503 : 404).end();
    return;
  }
  let file;
  try {
    file = await open(join(folder, url.pathname));
    const from = Number(range[1]);
    const size = Number(range[2]) + 1 - from;
    response.writeHead(206, { "Content-Length": size });
    const end = state.drop ? size / 2 : size;
    for (let at = 0; at < end && !response.destroyed; at += CHUNK) {
      const { buffer, bytesRead } = await file.read(
        Buffer.alloc(CHUNK), 0, Math.min(CHUNK, size - at), from + at);
      if (state.damage && from + at === 0) buffer[0] ^= 1;
      response.write(buffer.subarray(0, bytesRead));
      if (state.mbit > 0) await sleep((bytesRead * 8) / (state.mbit * 1000));
    }
    if (state.drop) response.destroy();
    else response.end();
  } catch (error) {
    console.error(String(error));
    response.destroy();
  } finally {
    await file?.close();
  }
}).listen(port, "127.0.0.1", () => console.log(`http://127.0.0.1:${port} serves ${folder}`));
