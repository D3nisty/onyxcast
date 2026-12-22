// A stand-in for YouTube and Kick, for testing their chats and events without
// accounts (docs/concept.md §5.6). Nothing leaves this PC.
//
//   node tools/chat-mock.mjs [--port 8098] [--no-broadcast]
//
// Then start a debug build of Onyxcast with
//   ONYXCAST_CHAT_MOCK=http://127.0.0.1:8098
// Any Client ID and client secret will do. Secrets are kept in memory only
// while this is set. To start with both accounts connected, also set
//   ONYXCAST_CHAT_MOCK_LOGIN=1
// and, before starting Onyxcast that way again, call /mock/reset: Kick's
// login tokens work once.
// Works next to tools/twitch-mock.mjs (ONYXCAST_TWITCH_MOCK), for three chats
// at once. "Open the login page" opens no browser then: Onyxcast asks this
// server for the page itself.
//
// Logging in: YouTube's code counts as entered 4 s after it was asked for
// (see ?approve). Kick's page sends Onyxcast back at once.
//
// YouTube's chat opens while Onyxcast streams, or with Settings → Accounts →
// Open chat now. Kick's events come as webhooks to 127.0.0.1:41990, signed, as if
// through a tunnel; for that "Read the Kick chat through my own tunnel" must be on.
//
// Messages and events, with GET or POST:
//   /mock/chat?on=youtube|kick&user=NAME&text=TEXT
//        &role=owner|mod|member   its badge
//        &count=N                 that many, numbered
//        &twice=1                 delivered twice, with the same id
//        &late=SECONDS            sent that long ago
//   /mock/event?on=youtube&kind=superchat|sticker|member|milestone|gift|received
//   /mock/event?on=kick&kind=follow|sub|renewal|gift|kicks
//        &user=NAME &text=TEXT &amount=N (money, months, gifts, KICKs)
//        &anonymous=1             (Kick's gifts)
//        &bad=1                   (Kick) with a forged signature: must be ignored
//
// What the servers play, with GET or POST /mock/set (several at once work):
//   ?broadcast=0|1     no broadcast runs on YouTube, or one does
//   ?chat=on|off|ended YouTube's chat: open, turned off, or over
//   ?quota=0|1         YouTube's daily quota is used up
//   ?stream=ok|none|silent  YouTube's chat stream; "none": unknown request
//                      (404), "silent": empty. Onyxcast must fall back to list
//   ?stream_seconds=N  how long a stream stays open (10 at first)
//   ?interval=MS       the pause between two lists (2000 at first)
//   ?drop=1            cuts the open YouTube streams
//   ?approve=SECONDS|deny   YouTube's next login
//   ?expire=1          all access tokens end: they must be renewed quietly
//   ?revoke=youtube|kick    the login is withdrawn: Onyxcast must ask again
//   ?kick_login=ok|deny     Kick's next login
//   ?kick_key=new      Kick signs with a new key from now on
//   ?kick_hooks=0|1    whether Kick's app has webhooks turned on
//   ?fail=PATH:STATUS[:REASON[:TIMES]]  the next requests to a path fail, e.g.
//                      /liveChat/messages/stream:403:rateLimitExceeded:3 or
//                      /chat:429
// GET /mock/log lists the requests that came in, /mock/state what is played,
// /mock/reset puts everything back.

import { createHash, createSign, generateKeyPairSync, randomUUID } from "node:crypto";
import { createServer, request as httpRequest } from "node:http";

const HOST = "127.0.0.1";
const HOOK_PORT = 41990;
const args = process.argv.slice(2);
const portAt = args.indexOf("--port");
const PORT = portAt >= 0 ? Number(args[portAt + 1]) : 8098;

const CHAT_ID = "mock-live-chat";
const YOUTUBE_ME = { id: "UCmock", name: "Mock Channel" };
const KICK_ME = { user_id: 7000, name: "mock_kicker" };

const fresh = () => ({
  broadcast: !args.includes("--no-broadcast"),
  chat: "on",
  quota: false,
  stream: "ok",
  streamSeconds: 10,
  interval: 2000,
  approve: 4,
  approveAt: 0,
  kickLogin: "ok",
  kickHooks: true,
  fail: null,
  // Tokens carry a number; an old one is refused.
  googleAccess: 1,
  googleRefresh: "mock-google-refresh",
  kickAccess: 1,
  kickRefresh: "mock-kick-refresh",
  challenge: null,
  units: 0,
});
let state = fresh();
let messages = [];
let hooks = new Map();
let keys = generateKeyPairSync("rsa", { modulusLength: 2048 });
const log = [];
// Open YouTube streams: { response, next, first }.
const streams = new Set();

const iso = (ms = Date.now()) => new Date(ms).toISOString();

class Refused extends Error {
  constructor(status, body) {
    super(typeof body === "string" ? body : JSON.stringify(body));
    this.status = status;
    this.body = body;
  }
}

function google(status, reason, message = "The request cannot be completed.") {
  const errors = [{ message, domain: "youtube", reason }];
  return new Refused(status, { error: { code: status, message, errors } });
}

function planned(path) {
  if (!state.fail) return;
  const [where, status, reason = "badRequest", times = "1"] = state.fail.split(":");
  if (where !== path) return;
  state.fail = Number(times) > 1 ? [where, status, reason, Number(times) - 1].join(":") : null;
  throw google(Number(status), reason, "Planned <b>failure</b>");
}

// --- Google's login -----------------------------------------------------------

function googleLogin(path, form) {
  if (path === "/device/code") {
    if (!form.get("scope")?.includes("auth/youtube")) throw new Refused(400, { error: "invalid_scope" });
    state.approveAt = Date.now() + (Number(state.approve) || 0) * 1000;
    return {
      device_code: "mock-device",
      user_code: "MOCK-CODE",
      verification_url: `http://${HOST}:${PORT}/google/device`,
      expires_in: 1800,
      interval: 1,
    };
  }
  if (path === "/device") return "Enter the code";
  if (path === "/revoke") return {};
  if (path !== "/token") throw new Refused(404, "Not found");
  if (!form.get("client_id") || !form.get("client_secret")) throw new Refused(401, { error: "invalid_client" });
  const access = {
    access_token: `mock-google-access-${state.googleAccess}`,
    expires_in: 3599,
    scope: "https://www.googleapis.com/auth/youtube",
    token_type: "Bearer",
  };
  if (form.get("grant_type") === "refresh_token") {
    if (form.get("refresh_token") !== state.googleRefresh) throw new Refused(400, { error: "invalid_grant" });
    return access;
  }
  if (state.approve === "deny") throw new Refused(403, { error: "access_denied" });
  if (Date.now() < state.approveAt) throw new Refused(428, { error: "authorization_pending" });
  state.googleRefresh ??= "mock-google-refresh";
  return { ...access, refresh_token: state.googleRefresh };
}

// --- YouTube ------------------------------------------------------------------

const COSTS = { "GET /liveChat/messages": 5, "GET /liveChat/messages/stream": 5, "POST /liveChat/messages": 20 };

function add(snippet, author = {}, { twice = false, at = Date.now() } = {}) {
  const message = {
    kind: "youtube#liveChatMessage",
    id: randomUUID(),
    snippet: {
      liveChatId: CHAT_ID,
      publishedAt: iso(at),
      hasDisplayContent: true,
      ...snippet,
    },
    authorDetails: {
      channelId: "UC" + (author.displayName ?? "x"),
      displayName: "Viewer",
      isVerified: false,
      isChatOwner: false,
      isChatSponsor: false,
      isChatModerator: false,
      ...author,
    },
  };
  messages.push(message);
  if (twice) messages.push(message);
  for (const stream of streams) push(stream);
  return message;
}

function page(from) {
  const items = messages.slice(from);
  return {
    kind: "youtube#liveChatMessageListResponse",
    nextPageToken: `page-${messages.length}`,
    pageInfo: { totalResults: items.length, resultsPerPage: items.length },
    items,
  };
}

function checkChat(query) {
  if (state.chat === "off") throw google(403, "liveChatDisabled");
  if (state.chat === "ended" || !state.broadcast) throw google(403, "liveChatEnded");
  if (query.get("liveChatId") !== CHAT_ID) throw google(404, "liveChatNotFound");
  const token = query.get("pageToken");
  // The first page has the last 75 messages.
  if (!token) return Math.max(0, messages.length - 75);
  const from = Number(/^page-(\d+)$/.exec(token)?.[1] ?? -1);
  if (from < 0 || from > messages.length) throw google(400, "pageTokenInvalid");
  return from;
}

// As Google sends a stream: an array that grows.
function push(stream) {
  const answer = JSON.stringify(page(stream.next), null, 2);
  stream.next = messages.length;
  stream.response.write((stream.first ? "[" : "\n,\n") + answer);
  stream.first = false;
}

function openStream(query, response) {
  if (state.stream === "none") throw google(404, "notFound");
  const from = checkChat(query);
  const resumed = query.has("pageToken");
  response.writeHead(200, { "content-type": "application/json; charset=UTF-8" });
  response.flushHeaders();
  const stream = { response, next: from, first: true };
  if (state.stream === "silent") return void response.end();
  streams.add(stream);
  if (!resumed || from < messages.length) push(stream);
  const timer = setTimeout(() => {
    streams.delete(stream);
    response.end(stream.first ? "[]" : "\n]");
  }, state.streamSeconds * 1000);
  response.on("close", () => {
    clearTimeout(timer);
    streams.delete(stream);
  });
}

function youtube(method, path, query, headers, body, response) {
  if (headers.authorization !== `Bearer mock-google-access-${state.googleAccess}`) throw google(401, "authError");
  planned(path);
  if (state.quota) throw google(403, "quotaExceeded", 'You have exceeded your <a href="/quota">quota</a>.');
  state.units += COSTS[`${method} ${path}`] ?? 1;
  switch (`${method} ${path}`) {
    case "GET /channels":
      return { items: [{ id: YOUTUBE_ME.id, snippet: { title: YOUTUBE_ME.name } }] };
    case "GET /liveBroadcasts": {
      const old = { id: "old", snippet: { title: "Old", actualStartTime: "2020-01-01T00:00:00Z", liveChatId: "old" } };
      const now = { id: "now", snippet: { title: "Now", actualStartTime: iso(), liveChatId: CHAT_ID } };
      return { items: state.broadcast ? [old, now] : [] };
    }
    case "GET /liveChat/messages/stream":
      openStream(query, response);
      return response;
    case "GET /liveChat/messages":
      return { ...page(checkChat(query)), pollingIntervalMillis: state.interval };
    case "POST /liveChat/messages": {
      checkChat(new URLSearchParams({ liveChatId: body.snippet?.liveChatId ?? "" }));
      const text = body.snippet?.textMessageDetails?.messageText ?? "";
      if (!text || text.length > 200) throw google(400, "INVALID_REQUEST_METADATA", "Invalid message metadata");
      const author = { displayName: YOUTUBE_ME.name, isChatOwner: true };
      return add({ type: "textMessageEvent", textMessageDetails: { messageText: text } }, author);
    }
    default:
      throw google(404, "notFound");
  }
}

function youtubeEvent(kind, user, text, amount) {
  const author = { displayName: user };
  const money = {
    amountMicros: String(Math.round((amount || 5) * 1e6)),
    currency: "EUR",
    amountDisplayString: `€${(amount || 5).toFixed(2)}`,
    tier: 2,
  };
  const member = { ...author, isChatSponsor: true };
  const events = {
    superchat: [{ type: "superChatEvent", superChatDetails: { ...money, userComment: text } }, author],
    sticker: [
      {
        type: "superStickerEvent",
        superStickerDetails: { ...money, superStickerMetadata: { stickerId: "pear", altText: "A pear waving hello" } },
      },
      author,
    ],
    member: [{ type: "newSponsorEvent", newSponsorDetails: { memberLevelName: text, isUpgrade: false } }, member],
    milestone: [
      {
        type: "memberMilestoneChatEvent",
        memberMilestoneChatDetails: { memberLevelName: "", memberMonth: amount || 6, userComment: text },
      },
      member,
    ],
    gift: [
      {
        type: "membershipGiftingEvent",
        membershipGiftingDetails: { giftMembershipsCount: amount || 5, giftMembershipsLevelName: "" },
      },
      member,
    ],
    received: [{ type: "giftMembershipReceivedEvent", giftMembershipReceivedDetails: { memberLevelName: "" } }, member],
  };
  if (!events[kind]) throw new Refused(404, "Unknown event");
  return add(...events[kind]);
}

// --- Kick ---------------------------------------------------------------------

const sha256 = (text) => createHash("sha256").update(text).digest("base64url");

function kickLogin(path, query, form, headers) {
  if (path === "/authorize") {
    for (const key of ["client_id", "redirect_uri", "scope", "code_challenge", "state"]) {
      if (!query.get(key)) throw new Refused(400, { error: "invalid_request", error_description: `${key} missing` });
    }
    state.challenge = query.get("code_challenge");
    const back = new URL(query.get("redirect_uri"));
    back.searchParams.set("state", query.get("state"));
    if (state.kickLogin === "ok") back.searchParams.set("code", "mock-code");
    else back.searchParams.set("error", "access_denied");
    return { redirect: back.href };
  }
  if (path === "/revoke") {
    if (!headers.authorization?.startsWith("Basic ")) throw new Refused(401, { error: "invalid_client" });
    return {};
  }
  if (path !== "/token") throw new Refused(404, "Not found");
  if (!form.get("client_id") || !form.get("client_secret")) throw new Refused(401, { error: "invalid_client" });
  if (form.get("grant_type") === "refresh_token") {
    // Each one works once.
    if (form.get("refresh_token") !== state.kickRefresh) throw new Refused(400, { error: "invalid_grant" });
  } else if (form.get("code") !== "mock-code" || sha256(form.get("code_verifier") ?? "") !== state.challenge) {
    throw new Refused(400, { error: "invalid_grant" });
  }
  state.kickRefresh = `mock-kick-refresh-${randomUUID()}`;
  return {
    access_token: `mock-kick-access-${state.kickAccess}`,
    refresh_token: state.kickRefresh,
    expires_in: 7200,
    scope: "user:read chat:write events:subscribe",
    token_type: "Bearer",
  };
}

function kick(method, path, query, headers, body) {
  if (headers.authorization !== `Bearer mock-kick-access-${state.kickAccess}`) {
    throw new Refused(401, { message: "Unauthorized", data: {} });
  }
  try {
    planned(path);
  } catch (error) {
    throw new Refused(error.status, { message: "Planned failure", data: {} });
  }
  const ok = (data) => ({ message: "OK", data });
  switch (`${method} ${path}`) {
    case "GET /users":
      return ok([KICK_ME]);
    case "GET /public-key":
      return ok({ public_key: keys.publicKey.export({ type: "spki", format: "pem" }) });
    case "POST /chat": {
      if (!body.content || body.broadcaster_user_id !== KICK_ME.user_id) throw new Refused(400, { message: "Invalid" });
      const id = randomUUID();
      // Its copy comes as an event too.
      setTimeout(() => kickChat(KICK_ME.name, body.content, "broadcaster", { id }), 200);
      return ok({ is_sent: true, message_id: id });
    }
    case "GET /events/subscriptions":
      return ok([...hooks].map(([event, id]) => ({ id, event, method: "webhook", version: 1 })));
    case "POST /events/subscriptions":
      return ok(
        body.events.map(({ name, version }) => {
          if (!state.kickHooks) return { name, version, error: "webhooks are not enabled for this app" };
          hooks.set(name, randomUUID());
          return { name, version, subscription_id: hooks.get(name) };
        }),
      );
    case "DELETE /events/subscriptions":
      for (const [event, id] of hooks) if (query.getAll("id").includes(id)) hooks.delete(event);
      return undefined;
    default:
      throw new Refused(404, { message: "Not found", data: {} });
  }
}

function hook(type, payload, { bad = false, at = Date.now(), id = randomUUID(), times = 1 } = {}) {
  if (!hooks.has(type)) return Promise.resolve("not subscribed");
  const broadcaster = { user_id: KICK_ME.user_id, username: KICK_ME.name, channel_slug: KICK_ME.name };
  const body = JSON.stringify({ broadcaster, created_at: iso(at), ...payload });
  const time = iso(at);
  const signer = createSign("sha256").update(`${id}.${time}.${bad ? "x" : body}`);
  const options = {
    host: HOST,
    port: HOOK_PORT,
    path: "/kick/webhook",
    method: "POST",
    headers: {
      "content-type": "application/json",
      "content-length": Buffer.byteLength(body),
      "kick-event-message-id": id,
      "kick-event-subscription-id": hooks.get(type),
      "kick-event-signature": signer.sign(keys.privateKey, "base64"),
      "kick-event-message-timestamp": time,
      "kick-event-type": type,
      "kick-event-version": "1",
    },
  };
  const once = () =>
    new Promise((resolve) => {
      const request = httpRequest(options, (response) => {
        response.resume();
        resolve(response.statusCode);
      });
      request.on("error", (error) => resolve(error.code));
      request.end(body);
    });
  return Promise.all(Array.from({ length: times }, once)).then((all) => all.join(" "));
}

const kickUser = (username, more = {}) => ({
  is_anonymous: false,
  user_id: 1 + username.length,
  username,
  is_verified: false,
  channel_slug: username.toLowerCase(),
  identity: null,
  ...more,
});

function kickChat(user, text, role, { id = randomUUID(), ...how } = {}) {
  const type = { owner: "broadcaster", mod: "moderator", member: "subscriber" }[role] ?? role;
  const badges = type ? [{ text: type, type }] : [];
  const sender = kickUser(user, { identity: { username_color: "#FF5733", badges } });
  return hook("chat.message.sent", { message_id: id, sender, content: text, emotes: [] }, how);
}

function kickEvent(kind, user, text, amount, anonymous, how) {
  const who = anonymous ? { is_anonymous: true, user_id: null, username: null } : kickUser(user);
  const giftees = Array.from({ length: amount || 3 }, (_, i) => kickUser(`viewer${i}`));
  const events = {
    follow: ["channel.followed", { follower: who }],
    sub: ["channel.subscription.new", { subscriber: who, duration: 1 }],
    renewal: ["channel.subscription.renewal", { subscriber: who, duration: amount || 3 }],
    gift: ["channel.subscription.gifts", { gifter: who, giftees }],
    kicks: ["kicks.gifted", { sender: who, gift: { amount: amount || 500, name: "Rage Quit", message: text } }],
  };
  if (!events[kind]) throw new Refused(404, "Unknown event");
  return hook(...events[kind], how);
}

// --- The test's commands ------------------------------------------------------

async function command(path, query) {
  const on = query.get("on") ?? "youtube";
  const user = query.get("user") ?? "Ada";
  const at = Date.now() - Number(query.get("late") ?? 0) * 1000;
  const how = { bad: query.get("bad") === "1", at, times: query.get("twice") === "1" ? 2 : 1 };
  switch (path) {
    case "/mock/chat": {
      const text = query.get("text") ?? "Hello from the mock";
      const role = query.get("role");
      const count = Number(query.get("count") ?? 1);
      const results = [];
      for (let i = 0; i < count; i++) {
        const words = count > 1 ? `${text} ${i + 1}` : text;
        if (on === "kick") {
          results.push(await kickChat(user, words, role, how));
        } else {
          const author = {
            displayName: user,
            isChatOwner: role === "owner",
            isChatModerator: role === "mod",
            isChatSponsor: role === "member",
          };
          const snippet = { type: "textMessageEvent", textMessageDetails: { messageText: words } };
          results.push(add(snippet, author, { twice: how.times > 1, at }).id);
        }
      }
      return { on, results };
    }
    case "/mock/event": {
      const kind = query.get("kind");
      const text = query.get("text") ?? "";
      const amount = Number(query.get("amount") ?? 0);
      if (on === "youtube") return { on, result: youtubeEvent(kind, user, text, amount).id };
      return { on, result: await kickEvent(kind, user, text, amount, query.get("anonymous") === "1", how) };
    }
    case "/mock/set":
      return set(query);
    case "/mock/state":
      return shown();
    case "/mock/log":
      return log;
    case "/mock/reset":
      for (const stream of streams) stream.response.destroy();
      state = fresh();
      messages = [];
      hooks = new Map();
      log.length = 0;
      return shown();
    default:
      throw new Refused(404, "Unknown command");
  }
}

function shown() {
  return { ...state, messages: messages.length, streams: streams.size, hooks: [...hooks.keys()] };
}

function set(query) {
  const names = { stream_seconds: "streamSeconds", interval: "interval" };
  for (const [key, value] of query) {
    if (names[key]) state[names[key]] = Number(value);
    else if (["broadcast", "quota"].includes(key)) state[key] = value === "1";
    else if (["chat", "stream", "approve", "fail"].includes(key)) state[key] = value;
    else if (key === "kick_login") state.kickLogin = value;
    else if (key === "kick_hooks") state.kickHooks = value === "1";
    else if (key === "kick_key") keys = generateKeyPairSync("rsa", { modulusLength: 2048 });
    else if (key === "drop") for (const stream of streams) stream.response.destroy();
    else if (key === "expire") {
      state.googleAccess += 1;
      state.kickAccess += 1;
    } else if (key === "revoke") {
      if (value === "kick") {
        state.kickAccess += 1;
        state.kickRefresh = null;
      } else {
        state.googleAccess += 1;
        state.googleRefresh = null;
      }
    } else throw new Refused(404, `Unknown setting ${key}`);
  }
  // A chat that ends takes its streams with it.
  if (state.chat !== "on" || !state.broadcast) for (const stream of streams) stream.response.end("\n]");
  return shown();
}

// --- The server ---------------------------------------------------------------

async function answer(request, url, text, response) {
  const path = url.pathname;
  const query = url.searchParams;
  const { method, headers } = request;
  if (path.startsWith("/mock/")) return command(path, query);
  const form = new URLSearchParams(text);
  if (path.startsWith("/google/")) return googleLogin(path.slice("/google".length), form);
  if (path.startsWith("/kick/oauth/")) return kickLogin(path.slice("/kick/oauth".length), query, form, headers);
  let body = {};
  try {
    if (text) body = JSON.parse(text);
  } catch {
    throw new Refused(400, "Invalid JSON");
  }
  if (path.startsWith("/kick/public/v1/")) return kick(method, path.slice("/kick/public/v1".length), query, headers, body);
  if (!path.startsWith("/youtube/v3/")) throw new Refused(404, "Not found");
  const route = path.slice("/youtube/v3".length);
  return youtube(method, route, query, headers, body, response);
}

const server = createServer((request, response) => {
  let text = "";
  request.setEncoding("utf8");
  request.on("data", (part) => (text += part));
  request.on("end", async () => {
    const url = new URL(request.url, "http://mock");
    let status = 200;
    let body;
    try {
      body = await answer(request, url, text, response);
      if (body === undefined) status = 204;
    } catch (error) {
      status = error.status ?? 500;
      body = error.body ?? { error: error.message };
      if (!error.status) console.error(error);
    }
    if (!url.pathname.startsWith("/mock/")) {
      // Neither codes nor tokens are worth showing.
      const login = /^\/(google|kick\/oauth)\//.test(url.pathname);
      const line = `${status} ${request.method} ${url.pathname}${login ? "" : url.search}`;
      const sent = text && !login ? ` ${text}` : "";
      log.push(line + sent);
      if (log.length > 500) log.shift();
      console.log(line + sent);
    }
    if (body === response) return;
    if (body?.redirect) {
      response.writeHead(302, { location: body.redirect });
      return void response.end();
    }
    response.writeHead(status, { "content-type": "application/json" });
    response.end(status === 204 ? undefined : JSON.stringify(body));
  });
});
server.listen(PORT, HOST, () => {
  console.log(`Mock YouTube and Kick at http://${HOST}:${PORT}`);
  console.log(`Start a debug build with ONYXCAST_CHAT_MOCK=http://${HOST}:${PORT}`);
});
