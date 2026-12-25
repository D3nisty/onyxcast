// A stand-in for a running League of Legends game, for testing the source
// "LoL Match History" without the game (docs/concept.md §5.40). It answers
// like the documented Live Client Data API, and only the four addresses
// Onyxcast asks. Nothing leaves this PC, and the real game isn't touched.
//
//   node tools/lol-mock.mjs [--port 8092] [--key FILE --cert FILE]
//
// Then start a debug build of Onyxcast with
//   ONYXCAST_LOL_MOCK=http://127.0.0.1:8092
// With a key and a self-signed certificate it answers with https, as the
// game does:
//   openssl req -x509 -newkey rsa:2048 -nodes -subj "/CN=mock" -keyout k.pem -out c.pem
//
// At first no game runs: every connection is dropped. Change that with GET or
// POST /mock/set:
//   ?game=1          a game starts (its clock at 0) with the values below
//   ?game=0          the game is closed, without a word about its end
//   ?loading=0|1     it answers with errors, as while it loads
//   ?end=Win|Lose|…  the game ends with this result; &end= without a value
//                    leaves the result out. It answers until game=0
//   ?time=SECONDS    sets the game's clock
//   ?champion=NAME  ?kills=N  ?deaths=N  ?assists=N  ?mode=CLASSIC
//   ?name=NAME#TAG   the Riot ID (write # as %23); empty: only watching
// GET /mock/log lists what was asked, and how often.

import { createServer as http } from "node:http";
import { createServer as https } from "node:https";
import { readFileSync } from "node:fs";

const HOST = "127.0.0.1";
const args = process.argv.slice(2);
const option = (name, otherwise) => {
  const at = args.indexOf(`--${name}`);
  return at < 0 ? otherwise : args[at + 1];
};
const port = Number(option("port", 8092));
const key = option("key");

const state = {
  game: false, loading: false, end: null, started: 0,
  champion: "Ahri", kills: 0, deaths: 0, assists: 0, mode: "CLASSIC", name: "Mock Player#QA1",
};
const asked = {};

const time = () => (Date.now() - state.started) / 1000;
const player = (name, champion, kills, deaths, assists, team) => ({
  championName: champion, isBot: false, isDead: false, items: [], level: 11, position: "MIDDLE",
  rawChampionName: `game_character_displayname_${champion}`, respawnTimer: 0, runes: {}, skinID: 0,
  scores: { assists, creepScore: 120, deaths, kills, wardScore: 8.5 },
  summonerName: name, riotId: name, riotIdGameName: name.split("#")[0], riotIdTagLine: name.split("#")[1] ?? "",
  summonerSpells: {}, team,
});

const answers = {
  gamestats: () => ({ gameMode: state.mode, gameTime: time(), mapName: "Map11", mapNumber: 11, mapTerrain: "Default" }),
  activeplayername: () => state.name,
  playerlist: () => [
    player("Somebody Else#QA2", "Garen", 20, 0, 0, "CHAOS"),
    player(state.name || "Third One#QA3", state.champion, state.kills, state.deaths, state.assists, "ORDER"),
  ],
  eventdata: () => ({
    Events: [
      { EventID: 0, EventName: "GameStart", EventTime: 0.03 },
      { EventID: 1, EventName: "MinionsSpawning", EventTime: 65.1 },
      ...(state.end === null ? [] : [{ EventID: 2, EventName: "GameEnd", EventTime: time(), ...(state.end && { Result: state.end }) }]),
    ],
  }),
};

const set = (query) => {
  if (query.get("game") === "1") Object.assign(state, { game: true, end: null, started: Date.now() });
  if (query.get("game") === "0") Object.assign(state, { game: false, end: null });
  if (query.has("loading")) state.loading = query.get("loading") === "1";
  if (query.has("end")) state.end = query.get("end");
  if (query.has("time")) state.started = Date.now() - Number(query.get("time")) * 1000;
  for (const name of ["kills", "deaths", "assists"]) if (query.has(name)) state[name] = Number(query.get(name));
  for (const name of ["champion", "mode", "name"]) if (query.has(name)) state[name] = query.get(name);
};

const handle = (request, response) => {
  const url = new URL(request.url, "http://mock");
  const send = (status, body) => {
    response.writeHead(status, { "Content-Type": "application/json" });
    response.end(JSON.stringify(body));
  };
  if (url.pathname === "/mock/set") {
    set(url.searchParams);
    return send(200, state);
  }
  if (url.pathname === "/mock/log") return send(200, asked);
  asked[url.pathname] = (asked[url.pathname] ?? 0) + 1;
  if (!state.game) return request.socket.destroy();
  const answer = answers[url.pathname.replace("/liveclientdata/", "")];
  if (state.loading || !answer || request.method !== "GET") {
    return send(404, { errorCode: "RESOURCE_NOT_FOUND", httpStatus: 404, message: "Invalid URI format" });
  }
  send(200, answer());
};

const server = key
  ? https({ key: readFileSync(key), cert: readFileSync(option("cert")) }, handle)
  : http(handle);
server.listen(port, HOST, () => {
  const address = `${key ? "https" : "http"}://${HOST}:${port}`;
  console.log(`Mock LoL game at ${address}`);
  console.log(`Start a debug build with ONYXCAST_LOL_MOCK=${address}`);
});
