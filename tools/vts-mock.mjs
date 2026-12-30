// A stand-in for VTube Studio, for testing its hotkeys without the program
// (docs/concept.md §5.60). It speaks the part of the documented plugin API
// that Onyxcast uses. Nothing leaves this PC, and the real VTube Studio on
// port 8001 isn't touched.
//
//   node tools/vts-mock.mjs [--port 8097]
//
// Then start a debug build of Onyxcast with
//   ONYXCAST_VTS_MOCK=http://127.0.0.1:8097
//
// The question whether Onyxcast may connect counts as answered with yes 3 s
// after it was asked. Change what is played with GET or POST /mock/set:
//   ?permission=yes|no|wait   the answer to the question; wait: none
//   ?revoke=1                 tokens given out so far no longer count
//   ?model=NAME               another model is loaded; empty: none
//   ?hotkeys=A,B,C            the hotkeys of the model
//   ?fail=N                   pressing answers with error N (0: works again)
//   ?drop=1                   the connections are cut
// GET /mock/log lists the hotkeys pressed.

import { createHash, randomUUID } from "node:crypto";
import { createServer } from "node:http";

const at = process.argv.indexOf("--port");
const PORT = at < 0 ? 8097 : Number(process.argv[at + 1]);

const state = {
  permission: "yes",
  model: "Fox",
  hotkeys: ["Wave", "Blush", "Take glasses off", "Party hat", "Reset"],
  fail: 0,
};
let tokens = new Set();
const sockets = new Set();
const pressed = [];

class Fault extends Error {
  constructor(id, message) {
    super(message);
    this.id = id;
  }
}

function frame(text) {
  const body = Buffer.from(text);
  const head =
    body.length < 126
      ? Buffer.from([0x81, body.length])
      : Buffer.from([0x81, 126, body.length >> 8, body.length & 0xff]);
  return Buffer.concat([head, body]);
}

const wait = (ms) => new Promise((done) => setTimeout(done, ms));

async function answer(socket, type, data) {
  if (type === "AuthenticationTokenRequest") {
    if (!data.pluginName || !data.pluginDeveloper) throw new Fault(52, "Name missing");
    console.log(`asks: may "${data.pluginName}" by ${data.pluginDeveloper} connect?`);
    await wait(3000);
    while (state.permission === "wait") await wait(200);
    if (state.permission === "no") throw new Fault(50, "User has denied API access");
    const token = randomUUID();
    tokens.add(token);
    return ["AuthenticationTokenResponse", { authenticationToken: token }];
  }
  if (type === "AuthenticationRequest") {
    socket.known = tokens.has(data.authenticationToken);
    const reason = socket.known ? "Token valid." : "Token invalid or has been revoked by user.";
    return ["AuthenticationResponse", { authenticated: socket.known, reason }];
  }
  if (!socket.known) throw new Fault(8, "Authentication required");
  if (type === "HotkeysInCurrentModelRequest") {
    const availableHotkeys = state.hotkeys.map((name, i) => ({
      name,
      type: "TriggerAnimation",
      description: "",
      file: "",
      hotkeyID: `id-${i}`,
      keyCombination: [],
      onScreenButtonID: -1,
    }));
    const modelLoaded = state.model !== "";
    return [
      "HotkeysInCurrentModelResponse",
      {
        modelLoaded,
        modelName: state.model,
        modelID: modelLoaded ? "model" : "",
        availableHotkeys: modelLoaded ? availableHotkeys : [],
      },
    ];
  }
  if (type === "HotkeyTriggerRequest") {
    if (state.fail) throw new Fault(state.fail, "Asked to fail");
    if (!state.model) throw new Fault(201, "No model loaded");
    const wanted = String(data.hotkeyID).toLowerCase();
    const at = state.hotkeys.findIndex((h, i) => h.toLowerCase() === wanted || `id-${i}` === wanted);
    if (at < 0) throw new Fault(202, "Hotkey not found");
    pressed.push(state.hotkeys[at]);
    console.log(`pressed: ${state.hotkeys[at]}`);
    return ["HotkeyTriggerResponse", { hotkeyID: `id-${at}` }];
  }
  throw new Fault(7, "Unknown request");
}

async function receive(socket, text) {
  const request = JSON.parse(text);
  let kind, data;
  try {
    [kind, data] = await answer(socket, request.messageType, request.data ?? {});
  } catch (e) {
    [kind, data] = ["APIError", { errorID: e.id ?? 0, message: e.message }];
  }
  if (socket.destroyed) return;
  socket.write(
    frame(
      JSON.stringify({
        apiName: "VTubeStudioPublicAPI",
        apiVersion: "1.0",
        timestamp: Date.now(),
        requestID: request.requestID,
        messageType: kind,
        data,
      }),
    ),
  );
}

function upgrade(request, socket) {
  const key = request.headers["sec-websocket-key"];
  if (!key) return socket.destroy();
  const accept = createHash("sha1")
    .update(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11")
    .digest("base64");
  socket.write(
    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n" +
      `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
  );
  sockets.add(socket);
  const gone = () => sockets.delete(socket);
  socket.on("close", gone).on("error", gone);
  let rest = Buffer.alloc(0);
  socket.on("data", (chunk) => {
    rest = Buffer.concat([rest, chunk]);
    // The client's frames are masked and short.
    while (rest.length >= 6) {
      const code = rest[0] & 0x0f;
      let length = rest[1] & 0x7f;
      let start = 2;
      if (length === 126) {
        length = rest.readUInt16BE(2);
        start = 4;
      }
      if (rest.length < start + 4 + length) return;
      const mask = rest.subarray(start, start + 4);
      const body = Buffer.from(rest.subarray(start + 4, start + 4 + length));
      for (let i = 0; i < length; i++) body[i] ^= mask[i % 4];
      rest = rest.subarray(start + 4 + length);
      if (code === 8) return socket.end();
      if (code === 1) receive(socket, body.toString());
    }
  });
}

const server = createServer((request, response) => {
  const url = new URL(request.url, "http://mock");
  const reply = (body) => {
    response.setHeader("Content-Type", "application/json");
    response.end(JSON.stringify(body));
  };
  if (url.pathname === "/mock/log") return reply(pressed);
  if (url.pathname !== "/mock/set") return response.writeHead(404).end();
  for (const [name, value] of url.searchParams) {
    if (name === "permission" || name === "model") state[name] = value;
    else if (name === "hotkeys") state.hotkeys = value.split(",").filter(Boolean);
    else if (name === "fail") state.fail = Number(value);
    else if (name === "revoke") {
      tokens = new Set();
      for (const socket of sockets) socket.known = false;
    } else if (name === "drop") for (const socket of sockets) socket.destroy();
  }
  reply(state);
});
server.on("upgrade", upgrade);
server.listen(PORT, "127.0.0.1", () => console.log(`VTube Studio mock on http://127.0.0.1:${PORT}`));
