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
//   ?before_moderation=0|1  a login from before moderation and channel points
//   ?next_ad=SECONDS when the next scheduled ad comes (0: none)
//   ?snoozes=N       snoozes left
//   ?clip=ok|fail    whether new clips get done
//   ?fail=PATH:STATUS the next request to a path fails, e.g. /polls:429
//   ?drop=1          cuts the EventSub connection
//   ?raid_after=SECONDS  how long the next raids count down (90 at first).
//                    Onyxcast still shows 90 s; the event ends that
//   ?raid=LOGIN      a raid started on Twitch's site: the event comes at once
//   ?raid_cancel=1   the waiting raid is cancelled on Twitch's site
//   ?raid_twice=0|1  the event of each raid comes twice, as the same message
//   ?raid_events=0|1 whether outgoing raids can be subscribed to (from the
//                    next connection on, see ?drop)
//   ?rename=LOGIN:NEW  a channel gets a new name, but keeps its id
//   ?shoutout_every=SECONDS  the pause between two shoutouts (120 at first)
//   ?shoutout_same=SECONDS   and for the same channel (3600 at first); both
//                    from the next shoutout on. The event says how long
//                    each is, so Onyxcast counts with them
//   ?shoutout=LOGIN  a shoutout sent on Twitch's site: the event comes at once
//   ?viewers=N       your viewers; shoutouts need at least one (42 at first)
// GET or POST /mock/raid?from=LOGIN&viewers=N plays a raid to your channel,
// from one of the channels below. With &twice=1 the event comes twice, as the
// same message; with &late=SECONDS it was sent that long ago.
// GET or POST /mock/redeem?reward=TITLE&text=…&from=NAME plays a redemption of
// channel points (without reward: "Say hi"). With &count=N so many of them, one
// every &every=MS (50 at first); &twice=1 and &late=SECONDS as for raids. It
// answers with their ids.
// GET or POST /mock/reward changes the rewards on Twitch's site:
//   ?new=TITLE&cost=N  makes one there, which Onyxcast can't change
//   ?change=TITLE&title=…&cost=N&enabled=0|1&paused=0|1  changes any
//   ?delete=TITLE      deletes any
//   ?fill=N            makes as many as it takes for N in all (the limit is 50)
//   ?settle=ID&status=FULFILLED|CANCELED  settles a redemption there
// GET /mock/redemptions lists all redemptions with their status, so what
// Onyxcast marked as done or gave back can be looked up.
// GET or POST /mock/event?kind=KIND plays what a viewer does, for alerts
// (docs/concept.md §5.7): follow, sub, resub, gift or cheer. &name=NAME (Grace
// at first), &amount=N for the months, gifted subs or bits, &message=TEXT for
// sub messages and cheers, and &times=N for a burst, each name numbered. A
// raid comes with /mock/raid. For instance
//   /mock/event?kind=cheer&amount=100&message=Cheer100
// GET /mock/log lists the requests that came in.
//
// Moderating the chat (docs/concept.md §5.34), all GET or POST:
//   /mock/chat?from=LOGIN&text=TEXT  a viewer writes: one of the channels
//                    below, mia (a moderator: Twitch refuses to delete what
//                    she writes) or sam (Twitch staff: can't be banned).
//                    &n=N writes N messages, &twice=1 sends the event twice,
//                    &removed_first=1 sends the message's removal before it
//   /mock/delete     another moderator deletes the latest message;
//                    ?from=LOGIN the latest one of that viewer
//   /mock/timeout?user=LOGIN  another moderator times a viewer out (or bans
//                    them: the event is the same); all their messages go
//   /mock/clear      another moderator clears the chat
//   /mock/hold?from=LOGIN&text=TEXT  AutoMod holds a message; &n=N as above,
//                    &reason=automod|blocked_term|blocked_link
//   /mock/decide?allow=0|1  another moderator decides the oldest held one
//   /mock/set?expire=1  the held messages' time runs out: no event, and
//                    allowing or denying one is refused
//   /mock/set?slow=SECONDS&followers=MINUTES&subscribers=0|1&emotes=0|1&unique=0|1
//                    another moderator changes the chat's modes (any of
//                    them; slow=off and followers=off switch those off)
//   /mock/set?shield=0|1  another moderator switches Shield Mode
// Messages the app sends count as yours, the streamer's.
//
// Other people's channels (docs/concept.md §5.43): you moderate grace and
// linus, follow grace, ada, hopper_jp, a_very_long_channel_name1 and dennis,
// can't read barbara's chat (banned there) nor write in dennis's.
// The chat commands above take &in=LOGIN for another channel's chat:
//   /mock/chat?in=grace&from=ada&text=hi, /mock/set?in=grace&slow=30, …
//   /mock/chat?…&highlighted=1, &reward=1 or &bits=N  a message for channel
//                    points or bits
//   /mock/notice?in=LOGIN&from=LOGIN&kind=KIND&amount=N  what the chat says
//                    beside the messages: watch_streak (&points=N), sub,
//                    resub, sub_gift, community_sub_gift, raid, announcement,
//                    modiversary or bits_badge_tier. &text=TEXT with a message,
//                    &tier=1000|2000|3000, &prime=1, &anonymous=1
//   /mock/set?moderates=LOGIN,LOGIN  and ?follows=LOGIN,… change the lists
//   /mock/set?before_watching=0|1    a login from before all this (next login)
//   /mock/subscriptions              what is subscribed to, by connection
//
// A raid's countdown ends with the EventSub event channel.raid, for whoever
// subscribed to it with from_broadcaster_user_id; a cancelled one sends
// nothing. Without the event (raid_events=0) Onyxcast counts a raid itself,
// two minutes after it was asked for.
//
// Channels to raid and to give a shoutout: grace, ada, margaret, hopper_jp (a name in another
// script) and a_very_long_channel_name1 are live; linus, dennis, barbara and
// katherine are offline; any other is unknown.
//
// Shoutouts: POST /chat/shoutouts keeps both pauses and answers as Twitch does
// (429 for each, 400 while offline or without viewers, or for yourself). To see
// two automatic ones take turns (Settings → Accounts → Shoutout after raids on):
//   /mock/set?shoutout_every=20, then /mock/raid?from=grace&viewers=12 and
//   /mock/raid?from=ada&viewers=30.
//
// To fill the raid dialog's lists quickly:
//   for (const c of ["ada", "ada", "linus", "grace", "dennis", "barbara", "margaret"])
//     await fetch(`http://127.0.0.1:8099/mock/set?raid=${c}`);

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
  "moderator:manage:shoutouts",
];
// Moderation and channel points.
const NEWEST_SCOPES = [
  "moderator:manage:banned_users",
  "moderator:manage:chat_messages",
  "moderator:manage:chat_settings",
  "moderator:manage:automod",
  "moderator:manage:shield_mode",
  "channel:manage:redemptions",
];

// Watching other channels.
const WATCH_SCOPES = ["user:read:follows", "user:read:moderated_channels"];

const ME = { id: "1000", login: "mock_streamer", display_name: "Mock_Streamer" };
// By login, with the viewers of those that are live.
const CHANNELS = {
  grace: { id: "2000", login: "grace", display_name: "Grace", viewers: 1234 },
  linus: { id: "3000", login: "linus", display_name: "Linus" },
  ada: { id: "2001", login: "ada", display_name: "Ada", viewers: 87 },
  margaret: { id: "2002", login: "margaret", display_name: "Margaret", viewers: 1 },
  hopper_jp: { id: "2003", login: "hopper_jp", display_name: "ホッパー", viewers: 25310 },
  a_very_long_channel_name1: {
    id: "2004",
    login: "a_very_long_channel_name1",
    display_name: "A_Very_Long_Channel_Name1",
    viewers: 312,
  },
  dennis: { id: "3001", login: "dennis", display_name: "Dennis" },
  barbara: { id: "3002", login: "barbara", display_name: "Barbara" },
  katherine: { id: "3003", login: "katherine", display_name: "Katherine" },
};
// Viewers without a channel to raid.
const MODERATOR = { id: "4000", login: "mia", display_name: "Mia" };
const STAFF = { id: "4001", login: "sam", display_name: "Sam" };
const CATEGORIES = [
  { id: "509658", name: "Just Chatting" },
  { id: "27471", name: "Minecraft" },
];

const state = {
  live: !flag("offline"),
  partner: !flag("not-affiliate"),
  old: flag("old-login"),
  before_moderation: false,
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
  raidAfter: 90,
  raidTwice: false,
  raidEvents: true,
  viewers: 42,
  shoutoutEvery: 120,
  shoutoutSame: 3600,
  // When the next shoutout can be sent, and when one to each channel (by id).
  shoutoutAt: 0,
  shoutoutAgain: new Map(),
  poll: null,
  prediction: null,
  rewards: [],
  redemptions: [],
  fail: null,
  approveAt: 0,
  before_watching: false,
  // By login: who lets you moderate, and whom you follow.
  moderates: ["grace", "linus"],
  follows: ["grace", "ada", "hopper_jp", "a_very_long_channel_name1", "dennis"],
};
const log = [];
const sockets = new Set();
// By id: { socket, kind }.
const subscriptions = new Map();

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

const scopes = () =>
  state.old
    ? OLD_SCOPES
    : [
        ...OLD_SCOPES,
        ...NEW_SCOPES,
        ...(state.before_moderation ? [] : NEWEST_SCOPES),
        ...(state.before_moderation || state.before_watching ? [] : WATCH_SCOPES),
      ];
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

// `times`: Twitch may deliver a message more than once, with the same id.
function notify(kind, event, wanted = kind, times = 1, sentAt = Date.now()) {
  const more = {
    subscription_type: kind,
    subscription_version: kind.startsWith("automod.") ? "2" : "1",
    message_timestamp: iso(sentAt),
  };
  const message = envelope("notification", { subscription: { type: kind }, event }, more);
  for (const socket of sockets) {
    if (!socket.kinds.has(wanted)) continue;
    for (let i = 0; i < times; i++) send(socket, message);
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

// --- Raids ----------------------------------------------------------------------

// Raids from this channel are a subscription of their own.
const RAIDS_OUT = "channel.raid from";

function raided(channel) {
  const event = {
    from_broadcaster_user_id: ME.id,
    from_broadcaster_user_login: ME.login,
    from_broadcaster_user_name: ME.display_name,
    to_broadcaster_user_id: channel.id,
    to_broadcaster_user_login: channel.login,
    to_broadcaster_user_name: channel.display_name,
    viewers: state.viewers,
  };
  notify("channel.raid", event, RAIDS_OUT, state.raidTwice ? 2 : 1);
}

// A raid to this channel.
function visit(query) {
  const channel = CHANNELS[query.get("from")];
  if (!channel) throw new Refused(404, "Unknown channel");
  const event = {
    from_broadcaster_user_id: channel.id,
    from_broadcaster_user_login: channel.login,
    from_broadcaster_user_name: channel.display_name,
    to_broadcaster_user_id: ME.id,
    to_broadcaster_user_login: ME.login,
    to_broadcaster_user_name: ME.display_name,
    viewers: Number(query.get("viewers") ?? 1),
  };
  const sentAt = Date.now() - Number(query.get("late") ?? 0) * 1000;
  notify("channel.raid", event, "channel.raid", query.get("twice") === "1" ? 2 : 1, sentAt);
  return { from: channel.login, viewers: event.viewers };
}

// --- What viewers do --------------------------------------------------------------

function viewerDid(query) {
  const kind = query.get("kind");
  const amount = Number(query.get("amount") ?? 1);
  const message = query.get("message") ?? "";
  const times = Math.min(Number(query.get("times") ?? 1), 100);
  const played = {
    follow: () => ["channel.follow", {}],
    sub: () => ["channel.subscribe", { tier: "1000", is_gift: false }],
    resub: () => [
      "channel.subscription.message",
      { tier: "1000", cumulative_months: amount, message: { text: message, emotes: null } },
    ],
    gift: () => ["channel.subscription.gift", { tier: "1000", total: amount, is_anonymous: false }],
    cheer: () => ["channel.cheer", { bits: amount, message, is_anonymous: false }],
  }[kind];
  if (!played) throw new Refused(400, "kind is follow, sub, resub, gift or cheer");
  for (let i = 1; i <= times; i++) {
    const name = (query.get("name") ?? "Grace") + (times > 1 ? ` ${i}` : "");
    const [type, event] = played();
    const who = { user_id: "9001", user_login: "viewer", user_name: name };
    if (kind === "follow") state.follower = { ...who, followed_at: iso(Date.now()) };
    notify(type, { broadcaster_user_id: ME.id, ...who, ...event });
  }
  return { kind, amount, times };
}

function startRaid(channel) {
  const timer = setTimeout(() => {
    state.raid = null;
    raided(channel);
  }, state.raidAfter * 1000);
  state.raid = { to: channel.id, timer };
}

function cancelRaid() {
  if (!state.raid) return false;
  clearTimeout(state.raid.timer);
  state.raid = null;
  return true;
}

// --- Shoutouts --------------------------------------------------------------------

function shoutOut(channel) {
  const now = Date.now();
  state.shoutoutAt = now + state.shoutoutEvery * 1000;
  state.shoutoutAgain.set(channel.id, now + state.shoutoutSame * 1000);
  const event = {
    broadcaster_user_id: ME.id,
    broadcaster_user_login: ME.login,
    broadcaster_user_name: ME.display_name,
    moderator_user_id: ME.id,
    moderator_user_login: ME.login,
    moderator_user_name: ME.display_name,
    to_broadcaster_user_id: channel.id,
    to_broadcaster_user_login: channel.login,
    to_broadcaster_user_name: channel.display_name,
    started_at: iso(now),
    viewer_count: state.viewers,
    cooldown_ends_at: iso(state.shoutoutAt),
    target_cooldown_ends_at: iso(state.shoutoutAgain.get(channel.id)),
  };
  setTimeout(() => notify("channel.shoutout.create", event), 200);
}

// --- Channel points -----------------------------------------------------------------

const REWARD = "channel.channel_points_custom_reward";
const REDEMPTION = "channel.channel_points_custom_reward_redemption";
const MAX_REWARDS = 50;

// `ours`: the app asking made it, so the app may change it.
function makeReward(body, ours) {
  if (state.rewards.length >= MAX_REWARDS) {
    throw new Refused(400, "CREATE_CUSTOM_REWARD_TOO_MANY_REWARDS");
  }
  const reward = {
    id: randomUUID(),
    ours,
    title: "",
    prompt: "",
    cost: 0,
    background_color: "#00E5CB",
    is_enabled: true,
    is_paused: false,
    is_in_stock: true,
    is_user_input_required: false,
    should_redemptions_skip_request_queue: false,
    per_stream: { on: false, value: 0 },
    per_user: { on: false, value: 0 },
    cooldown: { on: false, value: 0 },
  };
  applyReward(reward, body);
  state.rewards.push(reward);
  setTimeout(() => notify(`${REWARD}.add`, rewardEvent(reward)), 200);
  return reward;
}

function applyReward(reward, body) {
  const title = (body.title ?? reward.title).trim();
  const taken = (r) => r !== reward && r.title.toLowerCase() === title.toLowerCase();
  if (!title || title.length > 45) throw new Refused(400, "The title must contain 1 to 45 characters");
  if (state.rewards.some(taken)) throw new Refused(400, "CREATE_CUSTOM_REWARD_DUPLICATE_REWARD");
  const cost = body.cost ?? reward.cost;
  if (!(cost >= 1)) throw new Refused(400, "The cost must be at least 1");
  if ((body.prompt ?? "").length > 200) throw new Refused(400, "The prompt is too long");
  if (body.background_color && !/^#[0-9A-F]{6}$/i.test(body.background_color)) {
    throw new Refused(400, "Invalid background_color");
  }
  const limits = [
    ["per_stream", "is_max_per_stream_enabled", "max_per_stream"],
    ["per_user", "is_max_per_user_per_stream_enabled", "max_per_user_per_stream"],
    ["cooldown", "is_global_cooldown_enabled", "global_cooldown_seconds"],
  ];
  for (const [, on, value] of limits) {
    if (on in body !== value in body) throw new Refused(400, `${on} and ${value} belong together`);
    if (body[on] && !(body[value] >= 1)) throw new Refused(400, `${value} must be at least 1`);
  }
  for (const [name, on, value] of limits) {
    if (on in body) reward[name] = { on: body[on], value: body[value] };
  }
  Object.assign(reward, { title, cost });
  // An empty description changes nothing, as on Twitch.
  if (body.prompt?.trim()) reward.prompt = body.prompt;
  const plain = [
    "background_color",
    "is_enabled",
    "is_paused",
    "is_user_input_required",
    "should_redemptions_skip_request_queue",
  ];
  for (const key of plain) if (key in body) reward[key] = body[key];
}

function removeReward(reward) {
  state.rewards = state.rewards.filter((r) => r !== reward);
  for (const r of state.redemptions) {
    if (r.reward.id === reward.id && r.status === "UNFULFILLED") r.status = "FULFILLED";
  }
  setTimeout(() => notify(`${REWARD}.remove`, rewardEvent(reward)), 200);
}

const broadcaster = {
  broadcaster_user_id: ME.id,
  broadcaster_user_login: ME.login,
  broadcaster_user_name: ME.display_name,
};

// EventSub and Helix name the limits differently.
function rewardEvent({ ours, per_stream, per_user, cooldown, ...rest }) {
  return {
    ...broadcaster,
    ...rest,
    max_per_stream: { is_enabled: per_stream.on, value: per_stream.value },
    max_per_user_per_stream: { is_enabled: per_user.on, value: per_user.value },
    global_cooldown: { is_enabled: cooldown.on, seconds: cooldown.value },
    cooldown_expires_at: null,
    redemptions_redeemed_current_stream: null,
  };
}

function rewardShown({ ours, per_stream, per_user, cooldown, ...rest }) {
  return {
    broadcaster_id: ME.id,
    ...rest,
    max_per_stream_setting: { is_enabled: per_stream.on, max_per_stream: per_stream.value },
    max_per_user_per_stream_setting: { is_enabled: per_user.on, max_per_user_per_stream: per_user.value },
    global_cooldown_setting: { is_enabled: cooldown.on, global_cooldown_seconds: cooldown.value },
  };
}

function ownReward(id) {
  const reward = state.rewards.find((r) => r.id === id);
  if (!reward) throw new Refused(404, "The custom reward specified in the id query parameter was not found.");
  if (!reward.ours) {
    throw new Refused(403, "The ID in the Client-Id header must match the client ID used to create the custom reward.");
  }
  return reward;
}

const rewardCalled = (title) => {
  const reward = state.rewards.find((r) => r.title.toLowerCase() === title.toLowerCase());
  if (!reward) throw new Refused(404, "Unknown reward");
  return reward;
};

function redemptionEvent({ id, user, user_input, status, redeemed_at, reward }) {
  const { title, cost, prompt } = reward;
  return {
    ...broadcaster,
    id,
    user_id: user.id,
    user_login: user.login,
    user_name: user.display_name,
    user_input,
    status: status.toLowerCase(),
    redeemed_at,
    reward: { id: reward.id, title, cost, prompt },
  };
}

function redeem(query) {
  const reward = rewardCalled(query.get("reward") ?? "Say hi");
  if (!reward.is_enabled || reward.is_paused) throw new Refused(400, "Nobody can redeem it now");
  const count = Math.min(Number(query.get("count") ?? 1), 1000);
  const sentAt = Date.now() - Number(query.get("late") ?? 0) * 1000;
  const name = query.get("from") ?? "Ada";
  const made = Array.from({ length: count }, () => ({
    id: randomUUID(),
    user: { id: "2001", login: name.toLowerCase(), display_name: name },
    user_input: query.get("text") ?? "",
    status: reward.should_redemptions_skip_request_queue ? "FULFILLED" : "UNFULFILLED",
    redeemed_at: iso(sentAt),
    reward,
  }));
  state.redemptions.push(...made);
  const times = query.get("twice") === "1" ? 2 : 1;
  const play = (r) => notify(`${REDEMPTION}.add`, redemptionEvent(r), undefined, times, sentAt);
  made.forEach((r, i) => setTimeout(play, i * Number(query.get("every") ?? 50), r));
  return made.map((r) => r.id);
}

function settle(redemption, status) {
  if (!["FULFILLED", "CANCELED"].includes(status)) throw new Refused(400, "Invalid status");
  redemption.status = status;
  setTimeout(() => notify(`${REDEMPTION}.update`, redemptionEvent(redemption)), 100);
}

// What happens on Twitch's site.
function onTheSite(query) {
  if (query.has("new")) makeReward({ title: query.get("new"), cost: Number(query.get("cost") ?? 100) }, false);
  if (query.has("fill")) {
    for (let n = 1; state.rewards.length < Number(query.get("fill")); n++) {
      makeReward({ title: `Filler ${n}`, cost: n }, false);
    }
  }
  if (query.has("change")) {
    const reward = rewardCalled(query.get("change"));
    const body = {};
    if (query.has("title")) body.title = query.get("title");
    if (query.has("cost")) body.cost = Number(query.get("cost"));
    if (query.has("enabled")) body.is_enabled = query.get("enabled") === "1";
    if (query.has("paused")) body.is_paused = query.get("paused") === "1";
    applyReward(reward, body);
    notify(`${REWARD}.update`, rewardEvent(reward));
  }
  if (query.has("delete")) removeReward(rewardCalled(query.get("delete")));
  if (query.has("settle")) {
    const redemption = state.redemptions.find((r) => r.id === query.get("settle"));
    if (!redemption) throw new Refused(404, "Unknown redemption");
    settle(redemption, query.get("status") ?? "FULFILLED");
  }
  return state.rewards.map(({ ours, title, cost, is_enabled, is_paused }) => ({ ours, title, cost, is_enabled, is_paused }));
}

// At the start there are two from Twitch's site.
for (const [title, cost] of Object.entries({ "Say hi": 100, "Hydrate!": 300 })) {
  makeReward({ title, cost, prompt: "Made on Twitch's site" }, false);
}

// --- Moderating the chat ------------------------------------------------------------

// The chats by channel id: the own one and the others that can be watched.
const rooms = new Map();
function room(id) {
  const channel = [ME, ...Object.values(CHANNELS)].find((c) => c.id === id);
  if (!channel) throw new Refused(400, "Invalid broadcaster_id");
  if (!rooms.has(id)) {
    rooms.set(id, {
      channel,
      modes: {
        emote_mode: false,
        follower_mode: false,
        follower_mode_duration: null,
        slow_mode: false,
        slow_mode_wait_time: null,
        subscriber_mode: false,
        unique_chat_mode: false,
      },
      shield: false,
      // The messages by id, oldest first: who wrote them.
      messages: new Map(),
      // By user id: true for a ban, or when the time-out ends.
      bans: new Map(),
      // What AutoMod holds, by message id: { who, text, expired }.
      held: new Map(),
    });
  }
  return rooms.get(id);
}
const moderates = (id) => id === ME.id || state.moderates.some((login) => CHANNELS[login]?.id === id);

// An event of a room, for whoever subscribed to that room.
const inRoom = (kind, id) => (id === ME.id ? kind : `${kind} in ${id}`);
function notifyIn(room, kind, event, times = 1) {
  notify(kind, event, inRoom(kind, room.channel.id), times);
}

const viewers = () => [ME, ...Object.values(CHANNELS), MODERATOR, STAFF];
function viewer(login) {
  const found = viewers().find((v) => v.login === (login ?? "ada"));
  if (!found) throw new Refused(404, "Unknown viewer");
  return found;
}
const target = (room, who) => ({
  broadcaster_user_id: room.channel.id,
  broadcaster_user_login: room.channel.login,
  broadcaster_user_name: room.channel.display_name,
  target_user_id: who.id,
  target_user_login: who.login,
  target_user_name: who.display_name,
});
const times = (query) => Math.min(Math.max(Number(query.get("n") ?? 1), 1), 1000);

// The room a query is about: a login in "in", else the own one.
function roomOf(query) {
  return room(viewer(query.get("in") ?? ME.login).id);
}

// Someone's message arrives in the chat.
function say(room, who, text, { id = randomUUID(), twice = false, extra = {} } = {}) {
  room.messages.set(id, who);
  notifyIn(room, "channel.chat.message", { ...written(room, who, text, id), message_type: "text", ...extra }, twice ? 2 : 1);
  return id;
}

// What a message and a notice have in common.
function written(room, who, text, id) {
  const badge =
    who.id === room.channel.id ? "broadcaster" : { [ME.id]: "moderator", [MODERATOR.id]: "moderator", [STAFF.id]: "staff" }[who.id];
  return {
    broadcaster_user_id: room.channel.id,
    chatter_user_id: who.id,
    chatter_user_login: who.login,
    chatter_user_name: who.display_name,
    message_id: id,
    message: { text, fragments: text ? [{ type: "text", text }] : [] },
    color: who === ME ? "#9146FF" : "",
    badges: badge ? [{ set_id: badge, id: "1", info: "" }] : [],
  };
}

// What the chat says beside the messages.
function notice(query) {
  const room = roomOf(query);
  const who = viewer(query.get("from"));
  const kind = query.get("kind") ?? "watch_streak";
  const amount = Number(query.get("amount") ?? 3);
  const sub = { sub_tier: query.get("tier") ?? "1000", is_prime: query.get("prime") === "1" };
  const to = { recipient_user_id: "9002", recipient_user_login: "bo", recipient_user_name: "Bo" };
  const played = {
    watch_streak: { streak_count: amount, channel_points_awarded: Number(query.get("points") ?? 350) },
    sub: { ...sub, duration_months: 1 },
    resub: { ...sub, cumulative_months: amount, duration_months: 1, is_gift: false },
    sub_gift: { ...sub, ...to, community_gift_id: null },
    community_sub_gift: { ...sub, id: "7", total: amount },
    raid: { user_id: who.id, user_login: who.login, user_name: who.display_name, viewer_count: amount },
    announcement: { color: "PRIMARY" },
    modiversary: { months: amount },
    bits_badge_tier: { tier: amount },
  };
  if (!played[kind]) throw new Refused(400, `kind is one of ${Object.keys(played).join(", ")}`);
  const send = (type, data) =>
    notifyIn(room, "channel.chat.notification", {
      ...written(room, who, query.get("text") ?? "", randomUUID()),
      chatter_is_anonymous: query.get("anonymous") === "1",
      notice_type: type,
      system_message: type === "announcement" ? "" : `${who.display_name}: ${type} ${amount}`,
      [type]: data,
    });
  send(kind, played[kind]);
  // Twitch also tells of each of them.
  if (kind === "community_sub_gift") {
    for (let n = 0; n < amount; n++) send("sub_gift", { ...sub, ...to, community_gift_id: "7" });
  }
  return { from: who.login, kind };
}

function unsay(room, id) {
  const who = room.messages.get(id);
  room.messages.delete(id);
  notifyIn(room, "channel.chat.message_delete", { ...target(room, who), message_id: id });
}

function unsayAllOf(room, who) {
  for (const [id, by] of room.messages) if (by.id === who.id) room.messages.delete(id);
  notifyIn(room, "channel.chat.clear_user_messages", target(room, who));
}

function clearChat(room) {
  room.messages.clear();
  notifyIn(room, "channel.chat.clear", { broadcaster_user_id: room.channel.id });
}

function chat(query) {
  const room = roomOf(query);
  const who = viewer(query.get("from"));
  const text = query.get("text") ?? "Hello chat";
  const count = times(query);
  const ids = [];
  for (let n = 1; n <= count; n++) {
    const id = randomUUID();
    if (query.get("removed_first") === "1") {
      notifyIn(room, "channel.chat.message_delete", { ...target(room, who), message_id: id });
    }
    const extra = {
      ...(query.get("highlighted") === "1" && { message_type: "channel_points_highlighted" }),
      ...(query.get("reward") === "1" && { channel_points_custom_reward_id: "r1" }),
      ...(query.has("bits") && { cheer: { bits: Number(query.get("bits")) } }),
    };
    say(room, who, count > 1 ? `${text} ${n}` : text, { id, twice: query.get("twice") === "1", extra });
    ids.push(id);
  }
  return { from: who.login, ids };
}

function deleteLatest(query) {
  const room = roomOf(query);
  const from = query.get("from");
  const found = [...room.messages].filter(([, who]) => !from || who.login === from).pop();
  if (!found) throw new Refused(404, "No such message");
  unsay(room, found[0]);
  return { id: found[0] };
}

function held(room, id, { who, text, reason }) {
  return {
    broadcaster_user_id: room.channel.id,
    user_id: who.id,
    user_login: who.login,
    user_name: who.display_name,
    message_id: id,
    message: { text, fragments: [{ type: "text", text, emote: null, cheermote: null }] },
    held_at: iso(Date.now()),
    reason,
    automod: reason === "automod" ? { category: "swearing", level: 1, boundaries: [] } : null,
    blocked_term: reason === "blocked_term" ? { terms_found: [] } : null,
  };
}

function hold(query) {
  const room = roomOf(query);
  const who = viewer(query.get("from"));
  const text = query.get("text") ?? "Something rude";
  const reason = query.get("reason") ?? "automod";
  const count = times(query);
  const ids = [];
  for (let n = 1; n <= count; n++) {
    const id = randomUUID();
    const message = { who, text: count > 1 ? `${text} ${n}` : text, reason, expired: false };
    room.held.set(id, message);
    notifyIn(room, "automod.message.hold", held(room, id, message));
    ids.push(id);
  }
  return { from: who.login, ids };
}

function decide(id, allow) {
  const room = [...rooms.values()].find((r) => r.held.has(id));
  const message = room?.held.get(id);
  if (!message) throw new Refused(404, "The message was not found.");
  if (message.expired) throw new Refused(400, "The message has already been processed or has expired.");
  // Kept: a second answer is refused.
  message.expired = true;
  const status = allow ? "approved" : "denied";
  notifyIn(room, "automod.message.update", { ...held(room, id, message), moderator_user_id: ME.id, status });
  // An allowed one arrives like any other.
  if (allow) setTimeout(() => say(room, message.who, message.text, { id }), 200);
}

function decideOldest(query) {
  const found = [...roomOf(query).held].find(([, message]) => !message.expired);
  if (!found) throw new Refused(404, "Nothing is held");
  decide(found[0], query.get("allow") === "1");
  return { id: found[0] };
}

// One event for each mode that changed, as Twitch does.
function changeModes(room, change) {
  for (const [key, value] of Object.entries(change)) {
    if (!(key in room.modes)) throw new Refused(400, `Unknown setting ${key}`);
    if (key.endsWith("_mode") && typeof value !== "boolean") throw new Refused(400, `Invalid ${key}`);
  }
  const wait = change.slow_mode_wait_time ?? 30;
  const duration = change.follower_mode_duration ?? 0;
  if ("slow_mode_wait_time" in change && !change.slow_mode) {
    throw new Refused(400, "slow_mode must be true to set slow_mode_wait_time");
  }
  if ("follower_mode_duration" in change && !change.follower_mode) {
    throw new Refused(400, "follower_mode must be true to set follower_mode_duration");
  }
  if (wait < 3 || wait > 120) throw new Refused(400, "slow_mode_wait_time must be between 3 and 120");
  if (duration < 0 || duration > 129600) throw new Refused(400, "Invalid follower_mode_duration");
  const modes = { ...room.modes, ...change };
  modes.slow_mode_wait_time = modes.slow_mode ? (change.slow_mode ? wait : room.modes.slow_mode_wait_time) : null;
  modes.follower_mode_duration = modes.follower_mode
    ? change.follower_mode
      ? duration
      : room.modes.follower_mode_duration
    : null;
  room.modes = modes;
  notifyIn(room, "channel.chat_settings.update", {
    broadcaster_user_id: room.channel.id,
    emote_mode: modes.emote_mode,
    follower_mode: modes.follower_mode,
    // Named differently than in Helix.
    follower_mode_duration_minutes: modes.follower_mode_duration,
    slow_mode: modes.slow_mode,
    slow_mode_wait_time_seconds: modes.slow_mode_wait_time,
    subscriber_mode: modes.subscriber_mode,
    unique_chat_mode: modes.unique_chat_mode,
  });
}

function switchShield(room, on) {
  if (room.shield === on) return;
  room.shield = on;
  const who = { broadcaster_user_id: room.channel.id, moderator_user_id: ME.id };
  notifyIn(room, `channel.shield_mode.${on ? "begin" : "end"}`, who);
}

// The room, if the user may moderate it.
function needModerator(query) {
  const id = query.get("broadcaster_id");
  const found = [ME, ...Object.values(CHANNELS)].some((c) => c.id === id);
  if (!found) throw new Refused(400, "Invalid broadcaster_id");
  if (query.get("moderator_id") !== ME.id) {
    throw new Refused(401, "The ID in moderator_id must match the user ID in the access token.");
  }
  if (!moderates(id)) {
    throw new Refused(403, "The user in moderator_id is not one of the broadcaster's moderators.");
  }
  return room(id);
}

const shieldNow = (room) => page([{ is_active: room.shield, moderator_id: ME.id }]);
const modesNow = (room) => page([{ broadcaster_id: room.channel.id, ...room.modes }]);
const banned = (room, id) => {
  const until = room.bans.get(id);
  return until === true || until > Date.now();
};

const moderation = {
  "DELETE /moderation/chat": (query) => {
    needScope("moderator:manage:chat_messages");
    const room = needModerator(query);
    if (!query.has("message_id")) return clearChat(room);
    const who = room.messages.get(query.get("message_id"));
    if (!who) throw new Refused(404, "The ID in message_id was not found.");
    if (who.id === room.channel.id) throw new Refused(400, "You may not delete the broadcaster's messages.");
    if (who === MODERATOR) throw new Refused(400, "You may not delete another moderator's messages.");
    unsay(room, query.get("message_id"));
  },
  "POST /moderation/bans": (query, body) => {
    needScope("moderator:manage:banned_users");
    const room = needModerator(query);
    const { user_id, duration } = body.data ?? {};
    const who = viewers().find((v) => v.id === user_id);
    const field = "The user specified in the user_id field";
    if (!who) throw new Refused(400, `${field} was not found.`);
    if (who === STAFF) throw new Refused(400, `${field} may not be ${duration ? "put in a timeout" : "banned"}.`);
    if (duration !== undefined && !(duration >= 1 && duration <= 1209600)) throw new Refused(400, "Invalid duration");
    if (room.bans.get(user_id) === true) throw new Refused(400, `${field} is already banned.`);
    const end = duration ? Date.now() + duration * 1000 : null;
    room.bans.set(user_id, end ?? true);
    unsayAllOf(room, who);
    return page([{ broadcaster_id: room.channel.id, moderator_id: ME.id, user_id, created_at: iso(Date.now()), end_time: end && iso(end) }]);
  },
  "DELETE /moderation/bans": (query) => {
    needScope("moderator:manage:banned_users");
    const room = needModerator(query);
    const id = query.get("user_id");
    if (!banned(room, id)) throw new Refused(400, "The user specified in the user_id query parameter is not banned.");
    room.bans.delete(id);
  },
  // Anyone may read them; naming a moderator who is none is refused.
  "GET /chat/settings": (query) =>
    modesNow(query.has("moderator_id") ? needModerator(query) : room(query.get("broadcaster_id"))),
  "PATCH /chat/settings": (query, body) => {
    needScope("moderator:manage:chat_settings");
    const room = needModerator(query);
    changeModes(room, body);
    return modesNow(room);
  },
  "GET /moderation/shield_mode": (query) => {
    needScope("moderator:manage:shield_mode");
    return shieldNow(needModerator(query));
  },
  "PUT /moderation/shield_mode": (query, body) => {
    needScope("moderator:manage:shield_mode");
    const room = needModerator(query);
    if (typeof body.is_active !== "boolean") throw new Refused(400, "is_active is required");
    switchShield(room, body.is_active);
    return shieldNow(room);
  },
  "POST /moderation/automod/message": (_, body) => {
    needScope("moderator:manage:automod");
    if (body.user_id !== ME.id) throw new Refused(401, "The ID in user_id must match the user ID in the access token.");
    if (!["ALLOW", "DENY"].includes(body.action)) throw new Refused(400, "Invalid action");
    decide(body.msg_id, body.action === "ALLOW");
  },
};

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

// How Helix shows a channel to raid.
function user({ id, login, display_name }) {
  return { id, login, display_name, broadcaster_type: "" };
}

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
  ...moderation,
  "GET /users": (query) => {
    const [login, id] = [query.get("login"), query.get("id")];
    if (login || id) {
      const known = [ME, ...Object.values(CHANNELS)];
      const ids = query.getAll("id");
      // Twitch's own picture for accounts without one.
      const picture =
        "https://static-cdn.jtvnw.net/user-default-pictures-uv/cdd517fe-def4-11e9-948e-784f43822e80-profile_image-300x300.png";
      return page(
        known
          .filter((c) => (login ? c.login === login : ids.includes(c.id)))
          .map((c) => ({ ...user(c), profile_image_url: picture })),
      );
    }
    return page([{ ...ME, broadcaster_type: state.partner ? "affiliate" : "" }]);
  },
  "GET /channels": () =>
    page([{ broadcaster_id: ME.id, title: state.title, game_id: state.category.id, game_name: state.category.name }]),
  "GET /channels/followers": () => ({ total: 1, ...page(state.follower ? [state.follower] : []) }),
  "PATCH /channels": (_, body) => {
    if (body.title) state.title = body.title;
    state.category = CATEGORIES.find((c) => c.id === body.game_id) ?? state.category;
  },
  "GET /search/categories": (query) => {
    const wanted = (query.get("query") ?? "").toLowerCase();
    return page(CATEGORIES.filter((c) => c.name.toLowerCase().includes(wanted)));
  },
  "POST /chat/messages": (_, body) => {
    const id = randomUUID();
    const to = room(body.broadcaster_id);
    if (to.channel.login === "dennis") {
      throw new Refused(403, "The sender is not permitted to send chat messages to the broadcaster's chat room.");
    }
    setTimeout(() => say(to, ME, body.message, { id }), 100);
    return page([{ message_id: id, is_sent: true }]);
  },
  "GET /streams/followed": (query) => {
    needScope("user:read:follows");
    if (query.get("user_id") !== ME.id) throw new Refused(401, "The user_id must match the token's");
    const live = state.follows.map((login) => CHANNELS[login]).filter((c) => c?.viewers);
    return page(live.map((c) => stream(c, `${c.display_name} builds a compiler`, CATEGORIES[1], c.viewers)));
  },
  "GET /moderation/channels": (query) => {
    needScope("user:read:moderated_channels");
    if (query.get("user_id") !== ME.id) throw new Refused(401, "The user_id must match the token's");
    const list = state.moderates.map((login) => CHANNELS[login]).filter(Boolean);
    return page(list.map((c) => ({ broadcaster_id: c.id, broadcaster_login: c.login, broadcaster_name: c.display_name })));
  },
  "GET /streams": (query) => {
    const ids = query.getAll("user_id");
    if (ids.length > 100) throw new Refused(400, "Too many user_id parameters");
    const live = Object.values(CHANNELS)
      .filter((c) => c.viewers && ids.includes(c.id))
      .map((c) => stream(c, "Compilers", CATEGORIES[1], c.viewers));
    if (state.live && ids.includes(ME.id)) live.push(stream(ME, state.title, state.category, state.viewers));
    return page(live);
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
    // A clip viewers ask for (docs/concept.md §5.52): any id that begins so.
    if (id?.startsWith("Mock")) {
      return page([{ id, url: `https://clips.twitch.tv/${id}`, title: `A clip called ${id}`, broadcaster_name: "Wild_Fox", duration: 8.4 }]);
    }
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
    if (state.raid) throw new Refused(409, "Already raiding");
    if (to === ME.id) throw new Refused(400, "A channel cannot raid itself");
    const channel = Object.values(CHANNELS).find((c) => c.id === to);
    if (!channel) throw new Refused(404, "Unknown channel");
    startRaid(channel);
    return page([{ created_at: iso(Date.now()), is_mature: false }]);
  },
  "DELETE /raids": () => {
    needScope("channel:manage:raids");
    if (!cancelRaid()) throw new Refused(404, "No pending raid");
  },
  "POST /chat/shoutouts": (query) => {
    needScope("moderator:manage:shoutouts");
    const to = query.get("to_broadcaster_id");
    if (query.get("from_broadcaster_id") !== ME.id) {
      throw new Refused(400, "The ID in from_broadcaster_id is not valid.");
    }
    if (query.get("moderator_id") !== ME.id) {
      throw new Refused(401, "The ID in moderator_id must match the user ID in the access token.");
    }
    if (to === ME.id) throw new Refused(400, "The broadcaster may not give themselves a Shoutout.");
    const channel = Object.values(CHANNELS).find((c) => c.id === to);
    if (!channel) throw new Refused(400, "The ID in to_broadcaster_id is not valid.");
    if (!state.live || state.viewers < 1) {
      throw new Refused(400, "The broadcaster is not streaming live or does not have one or more viewers.");
    }
    if ((state.shoutoutAgain.get(to) ?? 0) > Date.now()) {
      throw new Refused(429, "The broadcaster exceeded the number of Shoutouts they may send the same broadcaster within a given window.");
    }
    if (state.shoutoutAt > Date.now()) {
      throw new Refused(429, "The broadcaster exceeded the number of Shoutouts they may send within a given window.");
    }
    shoutOut(channel);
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
  "GET /channel_points/custom_rewards": (query) => {
    needScope("channel:manage:redemptions");
    needPartner();
    const own = query.get("only_manageable_rewards") === "true";
    const id = query.get("id");
    const wanted = (r) => (!own || r.ours) && (!id || r.id === id);
    return page(state.rewards.filter(wanted).map(rewardShown));
  },
  "POST /channel_points/custom_rewards": (_, body) => {
    needScope("channel:manage:redemptions");
    needPartner();
    return page([rewardShown(makeReward(body, true))]);
  },
  "PATCH /channel_points/custom_rewards": (query, body) => {
    needScope("channel:manage:redemptions");
    needPartner();
    const reward = ownReward(query.get("id"));
    applyReward(reward, body);
    setTimeout(() => notify(`${REWARD}.update`, rewardEvent(reward)), 200);
    return page([rewardShown(reward)]);
  },
  "DELETE /channel_points/custom_rewards": (query) => {
    needScope("channel:manage:redemptions");
    needPartner();
    removeReward(ownReward(query.get("id")));
  },
  "PATCH /channel_points/custom_rewards/redemptions": (query, body) => {
    needScope("channel:manage:redemptions");
    needPartner();
    const reward = ownReward(query.get("reward_id"));
    const ids = query.getAll("id");
    if (!ids.length || ids.length > 50) throw new Refused(400, "Between 1 and 50 ids");
    const waiting = state.redemptions.filter(
      (r) => ids.includes(r.id) && r.reward.id === reward.id && r.status === "UNFULFILLED",
    );
    if (!waiting.length) throw new Refused(404, "No such unfulfilled redemption");
    for (const redemption of waiting) settle(redemption, body.status);
    return page(waiting.map(({ id, status }) => ({ id, status })));
  },
  "POST /eventsub/subscriptions": (_, body) => {
    const socket = [...sockets].find((s) => s.id === body.transport?.session_id);
    if (!socket) throw new Refused(400, "Unknown session");
    const outgoing = body.type === "channel.raid" && body.condition?.from_broadcaster_user_id;
    if (outgoing && body.condition.to_broadcaster_user_id) {
      throw new Refused(400, "Specify either from_broadcaster_user_id or to_broadcaster_user_id");
    }
    if (outgoing && !state.raidEvents) throw new Refused(403, "No outgoing raids");
    if (body.type?.startsWith("channel.channel_points")) {
      needScope("channel:manage:redemptions");
      needPartner();
    }
    if (body.type.startsWith("automod.")) {
      needScope("moderator:manage:automod");
      if (body.version !== "2") throw new Refused(400, "Invalid subscription version");
    }
    if (body.type.startsWith("channel.shield_mode.")) needScope("moderator:manage:shield_mode");
    if (/^(automod|channel\.shield_mode)\./.test(body.type) && body.condition?.moderator_user_id !== ME.id) {
      throw new Refused(400, "moderator_user_id is required");
    }
    if (/^channel\.chat(_settings)?\./.test(body.type) && body.condition?.user_id !== ME.id) {
      throw new Refused(400, "user_id is required");
    }
    const of = body.condition?.broadcaster_user_id;
    const inChat = /^(channel\.chat|automod|channel\.shield_mode)/.test(body.type);
    if (inChat && /^(automod|channel\.shield_mode)/.test(body.type) && !moderates(of)) {
      throw new Refused(403, "subscription missing proper authorization");
    }
    // Banned there.
    if (inChat && room(of).channel.login === "barbara") {
      throw new Refused(403, "subscription missing proper authorization");
    }
    const kind = outgoing ? RAIDS_OUT : inChat ? inRoom(body.type, of) : body.type;
    socket.kinds.add(kind);
    const id = randomUUID();
    subscriptions.set(id, { socket, kind });
    return [202, page([{ id, status: "enabled", type: body.type }])];
  },
  "DELETE /eventsub/subscriptions": (query) => {
    const found = subscriptions.get(query.get("id"));
    if (!found) throw new Refused(404, "The subscription was not found");
    found.socket.kinds.delete(found.kind);
    subscriptions.delete(query.get("id"));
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
      state.before_moderation = false;
      state.before_watching = false;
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
  if (query.has("before_moderation")) state.before_moderation = on("before_moderation");
  if (query.has("before_watching")) state.before_watching = on("before_watching");
  if (query.has("moderates")) state.moderates = query.get("moderates").split(",").filter(Boolean);
  if (query.has("follows")) state.follows = query.get("follows").split(",").filter(Boolean);
  if (query.has("title")) state.title = query.get("title");
  if (query.has("next_ad")) {
    const wait = Number(query.get("next_ad"));
    state.nextAd = wait > 0 ? seconds() + wait : 0;
  }
  if (query.has("snoozes")) state.snoozes = Number(query.get("snoozes"));
  if (query.has("clip")) state.clip = query.get("clip");
  if (query.has("fail")) state.fail = query.get("fail");
  if (query.has("raid_after")) {
    // Not at once: Twitch answers the request before the raid can start.
    state.raidAfter = Math.max(1, Number(query.get("raid_after")) || 90);
  }
  if (query.has("raid_twice")) state.raidTwice = on("raid_twice");
  if (query.has("raid_events")) state.raidEvents = on("raid_events");
  if (query.has("raid_cancel")) cancelRaid();
  if (query.has("viewers")) state.viewers = Number(query.get("viewers"));
  if (query.has("shoutout_every")) state.shoutoutEvery = Number(query.get("shoutout_every"));
  if (query.has("shoutout_same")) state.shoutoutSame = Number(query.get("shoutout_same"));
  if (query.has("shoutout")) {
    const channel = CHANNELS[query.get("shoutout")];
    if (!channel) throw new Refused(404, "Unknown channel");
    shoutOut(channel);
  }
  if (query.has("raid")) {
    const channel = CHANNELS[query.get("raid")];
    if (!channel) throw new Refused(404, "Unknown channel");
    cancelRaid();
    raided(channel);
  }
  if (query.has("rename")) {
    const [from, to] = query.get("rename").split(":");
    const channel = CHANNELS[from];
    if (!channel || !to) throw new Refused(404, "Unknown channel");
    delete CHANNELS[from];
    CHANNELS[to.toLowerCase()] = { ...channel, login: to.toLowerCase(), display_name: to };
  }
  // As from another moderator.
  const chatRoom = roomOf(query);
  const time = (key) => (query.get(key) === "off" ? null : Number(query.get(key)));
  if (query.has("slow")) {
    const wait = time("slow");
    changeModes(chatRoom, wait === null ? { slow_mode: false } : { slow_mode: true, slow_mode_wait_time: wait });
  }
  if (query.has("followers")) {
    const minutes = time("followers");
    changeModes(chatRoom, minutes === null ? { follower_mode: false } : { follower_mode: true, follower_mode_duration: minutes });
  }
  if (query.has("subscribers")) changeModes(chatRoom, { subscriber_mode: on("subscribers") });
  if (query.has("emotes")) changeModes(chatRoom, { emote_mode: on("emotes") });
  if (query.has("unique")) changeModes(chatRoom, { unique_chat_mode: on("unique") });
  if (query.has("shield")) switchShield(chatRoom, on("shield"));
  if (query.has("expire")) for (const message of chatRoom.held.values()) message.expired = true;
  if (query.has("drop")) for (const socket of sockets) socket.destroy();
  const { live, partner, old, nextAd, snoozes, clip, fail, raidAfter, raidTwice, raidEvents } = state;
  const { viewers, shoutoutEvery, shoutoutSame } = state;
  const raids = { raidAfter, raidTwice, raidEvents };
  const shoutouts = { viewers, shoutoutEvery, shoutoutSame };
  const chatNow = { modes: chatRoom.modes, shield: chatRoom.shield };
  return { live, partner, old, nextAd, snoozes, clip, fail, ...raids, ...shoutouts, ...chatNow };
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
  if (path === "/mock/raid") return visit(url.searchParams);
  if (path === "/mock/redeem") return redeem(url.searchParams);
  if (path === "/mock/reward") return onTheSite(url.searchParams);
  if (path === "/mock/redemptions") {
    return state.redemptions.map(({ id, reward, status, user_input }) => ({ id, reward: reward.title, status, user_input }));
  }
  if (path === "/mock/event") return viewerDid(url.searchParams);
  if (path === "/mock/log") return log;
  if (path === "/mock/subscriptions") return [...sockets].map((s) => [...s.kinds]);
  if (path === "/mock/chat") return chat(url.searchParams);
  if (path === "/mock/notice") return notice(url.searchParams);
  if (path === "/mock/delete") return deleteLatest(url.searchParams);
  if (path === "/mock/timeout") {
    unsayAllOf(roomOf(url.searchParams), viewer(url.searchParams.get("user")));
    return {};
  }
  if (path === "/mock/clear") {
    clearChat(roomOf(url.searchParams));
    return {};
  }
  if (path === "/mock/hold") return hold(url.searchParams);
  if (path === "/mock/decide") return decideOldest(url.searchParams);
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
