// A stand-in for Twitch's ingest servers, for testing the setup wizard, the
// upload test, "Automatic (nearest)" (docs/concept.md §5.28) and Enhanced
// Broadcasting (§5.29) without an account. Nothing leaves this PC.
//
//   node tools/ingest-mock.mjs [--port 8094] [--mbit N]
//
// Then start a debug build of Onyxcast with
//   ONYXCAST_INGEST_MOCK=http://127.0.0.1:8094
// It takes the server list from here; any made-up stream key works.
//
// Four servers are listed: three take a stream on ports 19351 to 19353, the
// fourth (19354) is not there. On one PC they are all about 0 ms away.
//
// While it runs, change what it plays with GET or POST /mock/set:
//   ?mbit=N          the line takes only N Mbit/s upwards (0: no limit)
//   ?down=N          server N (1 to 3) stops listening and drops its streams
//   ?up=N            and is there again
//   ?list=ok|fail    whether the server list answers
//   ?refuse=0|1      publishing is refused, as with a wrong stream key
//   ?answer=...      what the question for the qualities gets:
//                      ok|warning  up to four of them (with a warning)
//                      error       a refusal with a reason
//                      fail        HTTP 503
//                      slow        nothing for 20 s
//                      unknown     an encoder that doesn't exist
//                      gone        a server that isn't there (port 19354)
//   ?encoder=nvenc|x264   which encoder it asks for
//   ?drop=0|1        a stream with several qualities is dropped at once
// GET /mock/log lists the streams that came in: which server, whether the
// key had Twitch's test flag (the key itself is not shown), how much came and
// how many pictures and keyframes each quality had. GET /mock/asked shows the
// last question for the qualities, without the key.
//
// The RTMP side follows Adobe's RTMP 1.0 and AMF0 specifications, as the one
// in crates/onyxcast-core/tests/rtmp does.

import { createServer } from "node:http";
import { createServer as listen } from "node:net";

const HOST = "127.0.0.1";
const args = process.argv.slice(2);
const option = (name, fallback) => {
  const at = args.indexOf(name);
  return at < 0 ? fallback : Number(args[at + 1]);
};
const port = option("--port", 8094);
const first = 19351;
const names = ["Mock: Frankfurt", "Mock: Amsterdam", "Mock: Paris"];

const state = {
  mbit: option("--mbit", 0),
  list: "ok",
  refuse: false,
  answer: "ok",
  encoder: "nvenc",
  drop: false,
};
const log = [];
let asked = null;

// --- RTMP -----------------------------------------------------------------------

/** Reads the exact number of bytes asked for, no faster than `state.mbit`. */
class Reader {
  constructor(socket) {
    this.chunks = [];
    this.length = 0;
    this.total = 0;
    this.wanted = null;
    socket.on("data", (data) => {
      this.chunks.push(data);
      this.length += data.length;
      this.total += data.length;
      if (state.mbit > 0) {
        // Not reading for as long as the bytes would have taken.
        socket.pause();
        setTimeout(() => socket.resume(), (data.length * 8) / (state.mbit * 1000));
      }
      this.serve();
    });
    const end = () => this.wanted?.fail(new Error("closed"));
    socket.on("close", end);
    socket.on("error", end);
    this.closed = () => socket.destroyed;
  }

  serve() {
    if (!this.wanted || this.length < this.wanted.count) return;
    const { count, done } = this.wanted;
    this.wanted = null;
    const all = this.chunks.length === 1 ? this.chunks[0] : Buffer.concat(this.chunks);
    this.chunks = [all.subarray(count)];
    this.length -= count;
    done(all.subarray(0, count));
  }

  take(count) {
    return new Promise((done, fail) => {
      if (this.closed()) return fail(new Error("closed"));
      this.wanted = { count, done, fail };
      this.serve();
    });
  }
}

/** The next whole message (RTMP 5.3). */
async function message(reader, chunks) {
  for (;;) {
    const [head] = await reader.take(1);
    const format = head >> 6;
    let id = head & 0x3f;
    if (id === 0) id = 64 + (await reader.take(1))[0];
    else if (id === 1) id = 64 + (await reader.take(2)).readUInt16LE();
    const stream = chunks.streams.get(id) ?? { parts: [], got: 0 };
    chunks.streams.set(id, stream);
    if (format < 3) stream.extended = (await reader.take(3)).readUIntBE(0, 3) === 0xffffff;
    if (format < 2) {
      const head = await reader.take(4);
      stream.length = head.readUIntBE(0, 3);
      stream.kind = head[3];
    }
    if (format === 0) stream.id = (await reader.take(4)).readUInt32LE();
    if (stream.extended) await reader.take(4);
    const part = await reader.take(Math.min(chunks.size, stream.length - stream.got));
    stream.parts.push(part);
    stream.got += part.length;
    if (stream.got === stream.length) {
      const body = Buffer.concat(stream.parts);
      stream.parts = [];
      stream.got = 0;
      return { kind: stream.kind, stream: stream.id, body };
    }
  }
}

function send(socket, kind, stream, body) {
  const head = Buffer.alloc(12);
  head[0] = 3;
  head.writeUIntBE(body.length, 4, 3);
  head[7] = kind;
  head.writeUInt32LE(stream, 8);
  const out = [head];
  for (let at = 0; at < body.length; at += 128) {
    if (at > 0) out.push(Buffer.from([0xc3]));
    out.push(body.subarray(at, at + 128));
  }
  socket.write(Buffer.concat(out));
}

const text = (value) => {
  const bytes = Buffer.from(value);
  return Buffer.concat([Buffer.from([bytes.length >> 8, bytes.length & 255]), bytes]);
};
const number = (value) => {
  const out = Buffer.alloc(9);
  out.writeDoubleBE(value, 1);
  return out;
};

/** A command: name, transaction, null, then a number or an info object. */
function command(name, transaction, last) {
  const start = [Buffer.from([2]), text(name), number(transaction), Buffer.from([5])];
  if (typeof last === "number") return Buffer.concat([...start, number(last)]);
  const fields = Object.entries({ ...last, description: last.code });
  const object = fields.flatMap(([key, value]) => [text(key), Buffer.from([2]), text(value)]);
  return Buffer.concat([...start, Buffer.from([3]), ...object, Buffer.from([0, 0, 9])]);
}

/** A command's name, transaction and strings; objects are skipped over. */
function values(body) {
  const out = [];
  let at = 0;
  const string = () => {
    const length = body.readUInt16BE(at);
    at += 2 + length;
    return body.toString("utf8", at - length, at);
  };
  const value = () => {
    const marker = body[at++];
    if (marker === 0) return body.readDoubleBE((at += 8) - 8);
    if (marker === 1) return body[at++] !== 0;
    if (marker === 2) return string();
    if (marker === 3 || marker === 8) {
      if (marker === 8) at += 4;
      while (string() !== "") value();
      at++;
    }
    return null;
  };
  while (at < body.length) out.push(value());
  return out;
}

/** Counts a video message for its quality; returns which one it is. Track 0 is
 * a plain FLV tag, the others come as Enhanced RTMP's "one track". */
function count(tracks, body) {
  const enhanced = (body[0] & 0x80) !== 0;
  if (body.length < 7) return 0;
  const track = enhanced && (body[0] & 15) === 6 ? body[6] : 0;
  const header = enhanced ? (body[1] & 15) === 0 : body[1] === 0;
  tracks[track] ??= { pictures: 0, keyframes: 0 };
  if (header) return track;
  tracks[track].pictures++;
  if (((body[0] >> 4) & 7) === 1) tracks[track].keyframes++;
  return track;
}

async function serve(socket, server) {
  const reader = new Reader(socket);
  const hello = await reader.take(1537);
  socket.write(Buffer.concat([Buffer.from([3]), Buffer.alloc(1536), hello.subarray(1)]));
  await reader.take(1536);
  const chunks = { size: 128, streams: new Map() };
  let entry = null;
  for (;;) {
    const { kind, stream, body } = await message(reader, chunks);
    if (entry) entry.megabytes = Math.round(reader.total / 1e4) / 100;
    if (kind === 1) chunks.size = body.readUInt32BE();
    if (kind === 9 && entry && count(entry.qualities, body) > 0 && state.drop) {
      socket.destroy();
      return;
    }
    if (kind !== 20) continue;
    const [name, transaction, , key] = values(body);
    if (name === "connect") {
      const window = Buffer.alloc(4);
      window.writeUInt32BE(2_500_000);
      send(socket, 5, 0, window);
      const ok = { level: "status", code: "NetConnection.Connect.Success" };
      send(socket, 20, 0, command("_result", transaction, ok));
    } else if (name === "createStream") {
      send(socket, 20, 0, command("_result", transaction, 1));
    } else if (name === "publish") {
      const test = /[?&]bandwidthtest=true(&|$)/.test(key ?? "");
      const at = new Date().toISOString();
      entry = { server, at, test, refused: state.refuse, open: true, qualities: [] };
      log.push(entry);
      console.log(`${server}: ${test ? "an upload test" : "a LIVE stream (no test flag)"}`);
      const answer = entry;
      socket.on("close", () => (answer.open = false));
      const status = state.refuse
        ? { level: "error", code: "NetStream.Publish.BadName" }
        : { level: "status", code: "NetStream.Publish.Start" };
      send(socket, 20, stream, command("onStatus", 0, status));
    }
  }
}

const servers = names.map((name, i) => ({ name, port: first + i, open: null, sockets: new Set() }));

function up(server) {
  if (server.open) return;
  server.open = listen((socket) => {
    server.sockets.add(socket);
    socket.on("close", () => server.sockets.delete(socket));
    socket.on("error", () => {});
    // Ends with the connection.
    serve(socket, server.name).catch(() => socket.destroy());
  });
  server.open.listen(server.port, HOST);
}

function down(server) {
  server.open?.close();
  server.open = null;
  for (const socket of server.sockets) socket.destroy();
}

servers.forEach(up);

// --- HTTP -----------------------------------------------------------------------

const ingest = (name, i) => ({
  _id: i + 1,
  availability: 1,
  default: i === 0,
  name,
  url_template: `rtmp://${HOST}:${first + i}/app/{stream_key}`,
  url_template_secure: `rtmps://${HOST}:${first + i}/app/{stream_key}`,
  priority: i + 1,
});

/** The answer to GetClientConfiguration: qualities as high as the question's
 * picture, half the frame rate for the small ones above 30 FPS. */
function qualities(question) {
  const { canvases, maximum_video_tracks, maximum_aggregate_bitrate } = question.preferences;
  const { width, height, framerate } = canvases[0];
  const nvenc = state.encoder !== "x264";
  const type = state.answer === "unknown" ? "nobody_h264" : nvenc ? "obs_nvenc_h264_tex" : "obs_x264";
  const heights = [height, 720, 480, 360].filter((h, i) => i === 0 || h < height);
  const bitrates = { 720: 3000, 480: 1200, 360: 600 };
  let left = maximum_aggregate_bitrate ?? Infinity;
  const tracks = [];
  for (const [i, h] of heights.slice(0, maximum_video_tracks ?? 4).entries()) {
    const bitrate = i === 0 ? Math.min(6000, Math.round((height * height) / 194)) : bitrates[h];
    if (bitrate > left && i > 0) continue;
    left -= bitrate;
    const half = i > 1 && framerate.numerator / framerate.denominator > 30;
    tracks.push({
      type,
      width: Math.round((width * h) / height / 2) * 2,
      height: h,
      framerate: { ...framerate, denominator: framerate.denominator * (half ? 2 : 1) },
      gpu_scale_type: "OBS_SCALE_BICUBIC",
      colorspace: "VIDEO_CS_709",
      range: "VIDEO_RANGE_PARTIAL",
      format: "VIDEO_FORMAT_NV12",
      settings: {
        rate_control: "CBR",
        bitrate,
        keyint_sec: 2,
        profile: i === 0 ? "high" : "main",
        bf: 2,
        preset: nvenc ? "p4" : "veryfast",
      },
      canvas_index: 0,
    });
  }
  const warning = state.answer === "warning";
  return {
    meta: { service: "IVS", schema_version: "2025-01-25", config_id: "mock" },
    status: warning
      ? { result: "warning", html_en_us: "This is only the <b>mock</b>." }
      : { result: "success" },
    ingest_endpoints: [
      {
        protocol: "RTMP",
        url_template: `rtmp://${HOST}:${first + (state.answer === "gone" ? 3 : 0)}/app/{stream_key}`,
        authentication: "v1_made_up_by_the_mock",
      },
    ],
    encoder_configurations: tracks,
    audio_configurations: {
      live: [{ codec: "aac", track_id: 0, channels: 2, settings: { bitrate: 160 } }],
    },
  };
}

/** Takes the question for the qualities and answers as `state` says. */
async function configuration(request, answer) {
  const parts = [];
  for await (const part of request) parts.push(part);
  const question = JSON.parse(Buffer.concat(parts).toString());
  asked = { ...question, authentication: "(not shown)" };
  console.log("asked for the qualities");
  if (state.answer === "slow") await new Promise((done) => setTimeout(done, 20_000));
  if (state.answer === "fail") return answer(503, { error: "Service Unavailable" });
  if (state.answer === "error") {
    const status = { result: "error", html_en_us: "Not for this channel, says the <b>mock</b>." };
    return answer(200, { meta: { config_id: "mock" }, status });
  }
  answer(200, qualities(question));
}

createServer((request, response) => {
  const url = new URL(request.url, `http://${HOST}`);
  const answer = (status, body) => {
    response.writeHead(status, { "Content-Type": "application/json" });
    response.end(JSON.stringify(body, null, 2));
  };
  if (url.pathname === "/ingests") {
    if (state.list === "fail") return answer(503, { error: "Service Unavailable" });
    // The last one's port has no server.
    return answer(200, { ingests: [...names, "Mock: not there"].map(ingest) });
  }
  if (url.pathname === "/api/v3/GetClientConfiguration" && request.method === "POST") {
    configuration(request, answer).catch(() => answer(400, { error: "Bad Request" }));
    return;
  }
  if (url.pathname === "/mock/log") return answer(200, log);
  if (url.pathname === "/mock/asked") return answer(200, asked);
  if (url.pathname === "/mock/set") {
    for (const [key, value] of url.searchParams) {
      const server = servers[Number(value) - 1];
      if (key === "mbit") state.mbit = Number(value) || 0;
      else if (key === "list") state.list = value;
      else if (key === "refuse") state.refuse = value === "1";
      else if (key === "answer") state.answer = value;
      else if (key === "encoder") state.encoder = value;
      else if (key === "drop") state.drop = value === "1";
      else if (key === "down" && server) down(server);
      else if (key === "up" && server) up(server);
      else return answer(400, { error: `unknown: ${key}=${value}` });
    }
    return answer(200, { ...state, up: servers.filter((s) => s.open).map((s) => s.name) });
  }
  answer(404, { error: "Not Found" });
}).listen(port, HOST, () => {
  console.log(`ONYXCAST_INGEST_MOCK=http://${HOST}:${port}`);
});
