// A stand-in for Twitch, for testing the Twitch Actions panel without an
// account (docs/concept.md §5.22). Nothing leaves this PC.
//
//   node tools/twitch-mock.mjs [--port 8099] [--offline] [--not-affiliate] [--old-login]
//
// Then start a debug build of Onyxcast with
//   ONYXCAST_TWITCH_MOCK=http://127.0.0.1:8099
// It logs in by itself with a made-up token.
//
// While it runs, change what it plays with GET or POST /mock/set:
//   ?live=0|1        the channel goes offline or live
//   ?partner=0|1     affiliate or not (from the next login on)
//   ?old=0|1         a login from before the quick actions (next login)
//   ?next_ad=SECONDS when the next scheduled ad comes (0: none)
//   ?snoozes=N       snoozes left
//   ?clip=ok|fail    whether new clips get done
//   ?fail=PATH:STATUS the next request to a path fails, e.g. /polls:429
//   ?drop=1          cuts the EventSub connection
// GET /mock/log lists the requests that came in.
//
// Channels to raid: grace (live), linus (offline); any other is unknown.

import { createHash, randomUUID } from "node:crypto";
import { createServer } from "node:http";

const HOST = "127.0.0.1";
const args = process.argv.slice(2);
const flag = (name) => args.includes(`--${name}`);
const portAt = args.indexOf("--port");
const PORT = portAt >= 0 ? Number(args[portAt + 1]) : 8099;

const OLD_SCOPES = [
  "user:read:chat",
  "user:write:chat",
  "moderator:read:followers",
  "channel:read:subscriptions",
  "bits:read",
  "channel:manage:broadcast",
  "user:read:emotes",
];
const NEW_SCOPES = [
  "clips:edit",
  "channel:edit:commercial",
  "channel:read:ads",
  "channel:manage:ads",
  "channel:manage:raids",
  "channel:manage:polls",
  "channel:manage:predictions",
];

const ME = { id: "1000", login: "mock_streamer", display_name: "Mock_Streamer" };
const CHANNELS = {
  grace: { id: "2000", login: "grace", display_name: "Grace", live: true },
  linus: { id: "3000", login: "linus", display_name: "Linus", live: false },
};
const CATEGORIES = [
  { id: "509658", name: "Just Chatting" },
  { id: "27471", name: "Minecraft" },
];

const state = {
  live: !flag("offline"),
  partner: !flag("not-affiliate"),
  old: flag("old-login"),
  startedAt: Date.now() - 25 * 60_000,
  title: "Testing Onyxcast",
  category: CATEGORIES[0],
  nextAd: seconds() + 120,
  adLength: 60,
  snoozes: 3,
  adReadyAt: 0,
  clip: "ok",
  clips: new Map(),
  raid: null,
  poll: null,
  prediction: null,
  fail: null,
  approveAt: 0,
};
const log = [];
const sockets = new Set();

function seconds() {
  return Math.floor(Date.now() / 1000);
}
const iso = (ms) => new Date(ms).toISOString();

class Refused extends Error {
  constructor(status, message, more = {}) {
    super(message);
    this.status = status;
    this.more = more;
  }
}

const scopes = () => (state.old ? OLD_SCOPES : [...OLD_SCOPES, ...NEW_SCOPES]);
function needScope(scope) {
  if (!scopes().includes(scope)) throw new Refused(401, `Missing scope: ${scope}`);
}
function needPartner() {
  if (!state.partner) throw new Refused(403, "The broadcaster is not a partner or affiliate");
}
function needLive(status = 404) {
  if (!state.live) throw new Refused(status, "The broadcaster is not live");
}

// --- EventSub -----------------------------------------------------------------

function send(socket, message) {
  const data = Buffer.from(JSON.stringify(message));
  const head =
    data.length < 126
      ? Buffer.from([0x81, data.length])
      : Buffer.from([0x81, 126, data.length >> 8, data.length & 255]);
  if (!socket.destroyed) socket.write(Buffer.concat([head, data]));
}

function envelope(type, payload, more = {}) {
  const metadata = { message_id: randomUUID(), message_type: type, message_timestamp: iso(Date.now()) };
  return { metadata: { ...metadata, ...more }, payload };
}

function notify(kind, event) {
  const more = { subscription_type: kind, subscription_version: "1" };
  for (const socket of sockets) {
    if (!socket.kinds.has(kind)) continue;
    send(socket, envelope("notification", { subscription: { type: kind }, event }, more));
  }
}

const keepalive = setInterval(() => {
  for (const socket of sockets) send(socket, envelope("session_keepalive", {}));
}, 8000);
keepalive.unref();

function upgrade(request, socket) {
  const key = request.headers["sec-websocket-key"];
  if (new URL(request.url, "http://mock").pathname !== "/ws" || !key) return socket.destroy();
  const accept = createHash("sha1")
    .update(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11")
    .digest("base64");
  socket.write(
    [
      "HTTP/1.1 101 Switching Protocols",
      "Upgrade: websocket",
      "Connection: Upgrade",
      `Sec-WebSocket-Accept: ${accept}`,
      "\r\n",
    ].join("\r\n"),
  );
  socket.id = randomUUID();
  socket.kinds = new Set();
  sockets.add(socket);
  const gone = () => sockets.delete(socket);
  socket.on("close", gone).on("error", gone);
  // The client only ever sends pongs and a close.
  socket.on("data", (data) => {
    if ((data[0] & 0x0f) === 8) socket.end();
  });
  const session = { id: socket.id, status: "connected", keepalive_timeout_seconds: 10 };
  send(socket, envelope("session_welcome", { session }));
}

// --- Polls and predictions ------------------------------------------------------

function pollEvent(poll) {
  const { id, title, choices, started_at, ends_at } = poll;
  return { broadcaster_user_id: ME.id, id, title, choices, started_at, ends_at };
}

function endPoll(poll, status) {
  if (poll.status !== "ACTIVE") return;
  clearInterval(poll.timer);
  poll.status = status;
  notify("channel.poll.end", { ...pollEvent(poll), status: status.toLowerCase() });
  // Twitch sends the end again once the result is archived.
  setTimeout(() => {
    notify("channel.poll.end", { ...pollEvent(poll), status: "archived" });
  }, 3000);
}

function startPoll(body) {
  if (state.poll?.status === "ACTIVE") throw new Refused(400, "There is already an active poll");
  const { title, choices, duration } = body;
  const ok =
    title?.length <= 60 &&
    choices?.length >= 2 &&
    choices.length <= 5 &&
    choices.every((c) => c.title && c.title.length <= 25) &&
    duration >= 15 &&
    duration <= 1800;
  if (!ok) throw new Refused(400, "Invalid poll");
  const poll = {
    id: randomUUID(),
    title,
    choices: choices.map((c) => ({ id: randomUUID(), title: c.title, votes: 0 })),
    status: "ACTIVE",
    duration,
    started_at: iso(Date.now()),
    ends_at: iso(Date.now() + duration * 1000),
  };
  state.poll = poll;
  setTimeout(() => notify("channel.poll.begin", pollEvent(poll)), 200);
  poll.timer = setInterval(() => {
    if (Date.now() >= Date.parse(poll.ends_at)) return endPoll(poll, "COMPLETED");
    const choice = poll.choices[Math.floor(Math.random() * poll.choices.length)];
    choice.votes += 1 + Math.floor(Math.random() * 4);
    notify("channel.poll.progress", pollEvent(poll));
  }, 1500);
  return poll;
}

function changePoll(body) {
  const poll = state.poll;
  if (!poll || poll.id !== body.id) throw new Refused(404, "Poll not found");
  if (poll.status !== "ACTIVE") throw new Refused(400, "The poll is not active");
  if (!["TERMINATED", "ARCHIVED"].includes(body.status)) throw new Refused(400, "Invalid status");
  endPoll(poll, body.status);
  return poll;
}

function predictionEvent(p) {
  const { id, title, outcomes, started_at, locks_at, winning_outcome_id } = p;
  return { broadcaster_user_id: ME.id, id, title, outcomes, started_at, locks_at, winning_outcome_id };
}

function lockPrediction(p) {
  clearInterval(p.timer);
  p.status = "LOCKED";
  notify("channel.prediction.lock", predictionEvent(p));
}

function startPrediction(body) {
  if (["ACTIVE", "LOCKED"].includes(state.prediction?.status)) {
    throw new Refused(400, "There is already an active prediction");
  }
  const { title, outcomes, prediction_window } = body;
  const ok =
    title?.length <= 45 &&
    outcomes?.length >= 2 &&
    outcomes.length <= 10 &&
    outcomes.every((o) => o.title && o.title.length <= 25) &&
    prediction_window >= 1 &&
    prediction_window <= 1800;
  if (!ok) throw new Refused(400, "Invalid prediction");
  const p = {
    id: randomUUID(),
    title,
    outcomes: outcomes.map((o) => ({ id: randomUUID(), title: o.title, users: 0, channel_points: 0 })),
    status: "ACTIVE",
    prediction_window,
    winning_outcome_id: "",
    created_at: iso(Date.now()),
    started_at: iso(Date.now()),
    locks_at: iso(Date.now() + prediction_window * 1000),
  };
  state.prediction = p;
  setTimeout(() => notify("channel.prediction.begin", predictionEvent(p)), 200);
  p.timer = setInterval(() => {
    if (Date.now() >= Date.parse(p.locks_at)) return lockPrediction(p);
    const outcome = p.outcomes[Math.floor(Math.random() * p.outcomes.length)];
    outcome.users += 1;
    outcome.channel_points += 50 * (1 + Math.floor(Math.random() * 20));
    notify("channel.prediction.progress", predictionEvent(p));
  }, 1500);
  return p;
}

function changePrediction(body) {
  const p = state.prediction;
  if (!p || p.id !== body.id) throw new Refused(404, "Prediction not found");
  if (!["ACTIVE", "LOCKED"].includes(p.status)) throw new Refused(400, "The prediction is over");
  if (body.status === "LOCKED") {
    lockPrediction(p);
  } else if (body.status === "RESOLVED") {
    if (!p.outcomes.some((o) => o.id === body.winning_outcome_id)) {
      throw new Refused(400, "Unknown winning_outcome_id");
    }
    p.winning_outcome_id = body.winning_outcome_id;
  } else if (body.status !== "CANCELED") {
    throw new Refused(400, "Invalid status");
  }
  if (body.status !== "LOCKED") {
    clearInterval(p.timer);
    p.status = body.status;
    const event = { ...predictionEvent(p), status: body.status.toLowerCase() };
    notify("channel.prediction.end", event);
  }
  return p;
}

// --- Ads ------------------------------------------------------------------------

function runAd(length, automatic) {
  state.adReadyAt = seconds() + 480;
  if (automatic || state.nextAd - seconds() < 480) state.nextAd = seconds() + 1800;
  notify("channel.ad_break.begin", {
    broadcaster_user_id: ME.id,
    duration_seconds: length,
    is_automatic: automatic,
    started_at: iso(Date.now()),
  });
}

const adTimer = setInterval(() => {
  const due = state.live && state.partner && state.nextAd > 0 && state.nextAd <= seconds();
  if (due) runAd(state.adLength, true);
}, 1000);
adTimer.unref();

// --- Helix ------------------------------------------------------------------------

const page = (data) => ({ data, pagination: {} });

function stream(channel, title, category, viewers) {
  return {
    id: `s${channel.id}`,
    user_id: channel.id,
    user_login: channel.login,
    user_name: channel.display_name,
    game_id: category.id,
    game_name: category.name,
    type: "live",
    title,
    viewer_count: viewers,
    started_at: iso(state.startedAt),
  };
}

const helix = {
  "GET /users": (query) => {
    const login = query.get("login");
    if (login) {
      const found = login === ME.login ? ME : CHANNELS[login];
      return page(found ? [{ ...found, broadcaster_type: "" }] : []);
    }
    return page([{ ...ME, broadcaster_type: state.partner ? "affiliate" : "" }]);
  },
  "GET /channels": () =>
    page([{ broadcaster_id: ME.id, title: state.title, game_id: state.category.id, game_name: state.category.name }]),
  "PATCH /channels": (_, body) => {
    if (body.title) state.title = body.title;
    state.category = CATEGORIES.find((c) => c.id === body.game_id) ?? state.category;
  },
  "GET /search/categories": (query) => {
    const wanted = (query.get("query") ?? "").toLowerCase();
    return page(CATEGORIES.filter((c) => c.name.toLowerCase().includes(wanted)));
  },
  "POST /chat/messages": (_, body) => {
    const event = {
      broadcaster_user_id: ME.id,
      chatter_user_id: ME.id,
      chatter_user_login: ME.login,
      chatter_user_name: ME.display_name,
      message_id: randomUUID(),
      message: { text: body.message, fragments: [{ type: "text", text: body.message }] },
      color: "#9146FF",
      badges: [],
    };
    setTimeout(() => notify("channel.chat.message", event), 100);
    return page([{ message_id: event.message_id, is_sent: true }]);
  },
  "GET /streams": (query) => {
    const id = query.get("user_id");
    if (id === ME.id) return page(state.live ? [stream(ME, state.title, state.category, 42)] : []);
    const channel = Object.values(CHANNELS).find((c) => c.id === id && c.live);
    return page(channel ? [stream(channel, "Compilers", CATEGORIES[1], 1234)] : []);
  },
  "POST /streams/markers": (_, body) => {
    needScope("channel:manage:broadcast");
    needLive();
    if ((body.description ?? "").length > 140) throw new Refused(400, "The description is too long");
    const position_seconds = Math.floor((Date.now() - state.startedAt) / 1000);
    const { description = "" } = body;
    return page([{ id: randomUUID(), created_at: iso(Date.now()), description, position_seconds }]);
  },
  "POST /clips": () => {
    needScope("clips:edit");
    needLive();
    const id = `MockClip-${randomUUID().slice(0, 8)}`;
    // Twitch makes it in the background.
    state.clips.set(id, state.clip === "ok" ? Date.now() + 7000 : Infinity);
    return [202, page([{ id, edit_url: `https://clips.twitch.tv/${id}/edit` }])];
  },
  "GET /clips": (query) => {
    const id = query.get("id");
    const ready = (state.clips.get(id) ?? Infinity) <= Date.now();
    return page(ready ? [{ id, url: `https://clips.twitch.tv/${id}`, title: state.title, duration: 30 }] : []);
  },
  "POST /channels/commercial": (_, body) => {
    needScope("channel:edit:commercial");
    needPartner();
    needLive(400);
    const wait = state.adReadyAt - seconds();
    if (wait > 0) {
      const retry = { data: [{ length: 0, message: "Ad cooldown", retry_after: wait }] };
      throw new Refused(429, "The broadcaster may not run another commercial yet", retry);
    }
    const length = Math.min(body.length, 180);
    runAd(length, false);
    return page([{ length, message: "", retry_after: 480 }]);
  },
  "GET /channels/ads": () => {
    needScope("channel:read:ads");
    needPartner();
    const next = state.live ? state.nextAd : 0;
    return page([
      {
        next_ad_at: next,
        last_ad_at: 0,
        duration: state.adLength,
        preroll_free_time: 0,
        snooze_count: state.snoozes,
        snooze_refresh_at: seconds() + 3600,
      },
    ]);
  },
  "POST /channels/ads/schedule/snooze": () => {
    needScope("channel:manage:ads");
    needPartner();
    needLive(400);
    if (state.snoozes <= 0) throw new Refused(429, "No snoozes left");
    if (state.nextAd <= seconds()) throw new Refused(400, "No ad is scheduled");
    state.snoozes -= 1;
    state.nextAd += 300;
    return page([
      { snooze_count: state.snoozes, snooze_refresh_at: seconds() + 3600, next_ad_at: state.nextAd },
    ]);
  },
  "POST /raids": (query) => {
    needScope("channel:manage:raids");
    const to = query.get("to_broadcaster_id");
    if (state.raid && state.raid.at > Date.now()) throw new Refused(409, "Already raiding");
    if (to === ME.id) throw new Refused(400, "A channel cannot raid itself");
    if (!Object.values(CHANNELS).some((c) => c.id === to)) throw new Refused(404, "Unknown channel");
    state.raid = { to, at: Date.now() + 90_000 };
    return page([{ created_at: iso(Date.now()), is_mature: false }]);
  },
  "DELETE /raids": () => {
    needScope("channel:manage:raids");
    if (!state.raid || state.raid.at <= Date.now()) throw new Refused(404, "No pending raid");
    state.raid = null;
  },
  "GET /polls": () => {
    needScope("channel:manage:polls");
    needPartner();
    return page(state.poll ? [shown(state.poll)] : []);
  },
  "POST /polls": (_, body) => {
    needScope("channel:manage:polls");
    needPartner();
    return page([shown(startPoll(body))]);
  },
  "PATCH /polls": (_, body) => {
    needScope("channel:manage:polls");
    return page([shown(changePoll(body))]);
  },
  "GET /predictions": () => {
    needScope("channel:manage:predictions");
    needPartner();
    return page(state.prediction ? [shown(state.prediction)] : []);
  },
  "POST /predictions": (_, body) => {
    needScope("channel:manage:predictions");
    needPartner();
    return page([shown(startPrediction(body))]);
  },
  "PATCH /predictions": (_, body) => {
    needScope("channel:manage:predictions");
    return page([shown(changePrediction(body))]);
  },
  "POST /eventsub/subscriptions": (_, body) => {
    const socket = [...sockets].find((s) => s.id === body.transport?.session_id);
    if (!socket) throw new Refused(400, "Unknown session");
    socket.kinds.add(body.type);
    return [202, page([{ id: randomUUID(), status: "enabled", type: body.type }])];
  },
};

// Helix knows neither the timer nor the EventSub-only times.
function shown({ timer, ends_at, locks_at, ...rest }) {
  return rest;
}

// --- Login and switches -------------------------------------------------------------

function tokens() {
  return {
    access_token: "mock-access",
    refresh_token: "mock-refresh",
    expires_in: 14000,
    scope: scopes(),
    token_type: "bearer",
  };
}

function login(path, form) {
  switch (path) {
    case "/oauth2/device":
      // "Approved" after a moment; logging in again brings the new scopes.
      state.approveAt = Date.now() + 5000;
      return {
        device_code: "mock-device",
        user_code: "MOCKCODE",
        verification_uri: "https://www.twitch.tv/activate",
        interval: 1,
        expires_in: 1800,
      };
    case "/oauth2/token":
      if (form.get("grant_type") === "refresh_token") {
        if (form.get("refresh_token") !== "mock-refresh") throw new Refused(400, "Invalid refresh token");
        return tokens();
      }
      if (Date.now() < state.approveAt) throw new Refused(400, "authorization_pending");
      state.old = false;
      return tokens();
    case "/oauth2/revoke":
      return {};
    default:
      throw new Refused(404, "Not found");
  }
}

function set(query) {
  const on = (key) => query.get(key) === "1";
  if (query.has("live")) {
    state.live = on("live");
    if (state.live) state.startedAt = Date.now();
    notify(state.live ? "stream.online" : "stream.offline", { broadcaster_user_id: ME.id, type: "live" });
  }
  if (query.has("partner")) state.partner = on("partner");
  if (query.has("old")) state.old = on("old");
  if (query.has("next_ad")) {
    const wait = Number(query.get("next_ad"));
    state.nextAd = wait > 0 ? seconds() + wait : 0;
  }
  if (query.has("snoozes")) state.snoozes = Number(query.get("snoozes"));
  if (query.has("clip")) state.clip = query.get("clip");
  if (query.has("fail")) state.fail = query.get("fail");
  if (query.has("drop")) for (const socket of sockets) socket.destroy();
  const { live, partner, old, nextAd, snoozes, clip, fail } = state;
  return { live, partner, old, nextAd, snoozes, clip, fail };
}

function planned(path) {
  const at = state.fail?.lastIndexOf(":") ?? -1;
  if (at < 0 || state.fail.slice(0, at) !== path) return;
  const status = Number(state.fail.slice(at + 1));
  state.fail = null;
  throw new Refused(status, "Planned failure");
}

function answer(method, url, headers, text) {
  const path = url.pathname;
  if (path === "/mock/set") return set(url.searchParams);
  if (path === "/mock/log") return log;
  if (path.startsWith("/oauth2/")) return login(path, new URLSearchParams(text));
  if (!path.startsWith("/helix/")) throw new Refused(404, "Not found");
  if (headers.authorization !== "Bearer mock-access") throw new Refused(401, "Invalid OAuth token");
  const route = path.slice("/helix".length);
  planned(route);
  const handler = helix[`${method} ${route}`];
  if (!handler) throw new Refused(404, "Not found");
  let body = {};
  try {
    if (text) body = JSON.parse(text);
  } catch {
    throw new Refused(400, "Invalid JSON");
  }
  return handler(url.searchParams, body);
}

const server = createServer((request, response) => {
  let text = "";
  request.setEncoding("utf8");
  request.on("data", (part) => (text += part));
  request.on("end", () => {
    const url = new URL(request.url, "http://mock");
    let status = 200;
    let body;
    try {
      const result = answer(request.method, url, request.headers, text);
      if (Array.isArray(result) && typeof result[0] === "number") [status, body] = result;
      else [status, body] = [result === undefined ? 204 : 200, result];
    } catch (error) {
      status = error.status ?? 500;
      body = { error: "Mock", status, message: error.message, ...error.more };
    }
    if (!url.pathname.startsWith("/mock/")) {
      const line = `${status} ${request.method} ${url.pathname}${url.search}`;
      // The login's form fields aren't worth showing.
      const sent = text && !url.pathname.startsWith("/oauth2/") ? ` ${text}` : "";
      log.push(line + sent);
      if (log.length > 200) log.shift();
      console.log(line + sent);
    }
    response.writeHead(status, { "content-type": "application/json" });
    response.end(status === 204 ? undefined : JSON.stringify(body));
  });
});
server.on("upgrade", upgrade);
server.listen(PORT, HOST, () => {
  console.log(`Mock Twitch at http://${HOST}:${PORT}`);
  console.log(`Start a debug build with ONYXCAST_TWITCH_MOCK=http://${HOST}:${PORT}`);
});
