//! The running League of Legends game, from the Live Client Data API that
//! the game itself offers on this PC (`docs/concept.md` §5.40):
//! <https://developer.riotgames.com/docs/lol#game-client-api_live-client-data-api>.
//!
//! Only four of its documented addresses are asked: `gamestats`,
//! `activeplayername`, `playerlist` and `eventdata`. There is no key, and
//! the League client is never talked to. Of the player list only the user's
//! own line leaves this module; the others are dropped here, and nothing of
//! it goes to the log.

use std::time::Duration;

use serde::Deserialize;

/// Where the game answers. It uses a certificate it signed itself, so that
/// is accepted here, and only here: [`LolClient`] asks nobody else.
const GAME: &str = "https://127.0.0.1:2999";
/// The game answers at once or, while it is busy loading, not at all.
const TIMEOUT: Duration = Duration::from_secs(3);

/// The user's own part in the game.
#[derive(Debug, Clone, PartialEq)]
pub struct LolGame {
    /// The user's Riot ID, "Name#TAG".
    pub riot_id: String,
    /// The champion's name in the game's language.
    pub champion: String,
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    /// Riot's name for the mode, e.g. "CLASSIC".
    pub mode: String,
    pub seconds: f64,
    /// The game told that it is over.
    pub ended: bool,
    /// Who won, if the game told: Riot's documentation doesn't list this.
    pub won: Option<bool>,
    /// What the user did and what happened to them, in order.
    pub events: Vec<LolEvent>,
}

/// Something in the game the user has a part in; nobody else is named.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LolEvent {
    /// The game's number for it; later ones have higher numbers.
    pub id: u64,
    /// When it happened, in seconds of the game.
    pub at: f64,
    pub what: LolMoment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LolMoment {
    Kill,
    /// The first kill of the game was the user's.
    FirstBlood,
    /// So many kills in a row, from 2.
    Multikill(u8),
    /// The user killed the last one of the other team.
    Ace,
    /// With the last hit or an assist, as for Baron.
    Dragon,
    Baron,
    Death,
}

/// What the game said.
#[derive(Debug, Clone, PartialEq)]
pub enum LolState {
    /// No game runs.
    NoGame,
    /// One runs, but doesn't tell everything (yet), or the user only watches.
    Loading,
    Playing(LolGame),
}

/// Asks the game on this PC.
pub struct LolClient {
    agent: ureq::Agent,
    /// `None`: the stand-in's address was refused, so nothing is asked.
    base: Option<String>,
}

impl Default for LolClient {
    fn default() -> Self {
        Self::new()
    }
}

impl LolClient {
    pub fn new() -> Self {
        #[cfg(debug_assertions)]
        let base = mock::base().unwrap_or_else(|| Some(GAME.into()));
        #[cfg(not(debug_assertions))]
        let base = Some(GAME.into());
        Self {
            agent: crate::net::game_agent(TIMEOUT),
            base,
        }
    }

    /// Asks once; takes up to a few seconds.
    pub fn ask(&self) -> LolState {
        let stats = match self.get("gamestats") {
            Answer::Nobody => return LolState::NoGame,
            Answer::NotYet => return LolState::Loading,
            Answer::Data(data) => data,
        };
        let mut data = [const { Vec::new() }; 3];
        for (data, name) in (data.iter_mut()).zip(["activeplayername", "playerlist", "eventdata"]) {
            match self.get(name) {
                Answer::Data(answer) => *data = answer,
                Answer::Nobody | Answer::NotYet => return LolState::Loading,
            }
        }
        let [name, players, events] = &data;
        read(&stats, name, players, events).map_or(LolState::Loading, LolState::Playing)
    }

    fn get(&self, name: &str) -> Answer {
        let Some(base) = &self.base else {
            return Answer::Nobody;
        };
        let Ok(mut response) = self
            .agent
            .get(format!("{base}/liveclientdata/{name}"))
            .call()
        else {
            return Answer::Nobody;
        };
        if response.status() != 200 {
            return Answer::NotYet;
        }
        (response.body_mut().read_to_vec()).map_or(Answer::NotYet, Answer::Data)
    }
}

enum Answer {
    /// Nobody is there.
    Nobody,
    /// An error: the game is still loading.
    NotYet,
    Data(Vec<u8>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stats {
    game_mode: String,
    game_time: f64,
}

/// What is read of a player's line; the rest of it is skipped.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Player {
    champion_name: String,
    #[serde(default)]
    riot_id: String,
    #[serde(default)]
    riot_id_game_name: String,
    #[serde(default)]
    summoner_name: String,
    scores: Scores,
}

#[derive(Deserialize)]
struct Scores {
    kills: u32,
    deaths: u32,
    assists: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Events {
    /// Each is read on its own: one that isn't as expected is skipped.
    events: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Event {
    #[serde(default, rename = "EventID")]
    event_id: u64,
    #[serde(default)]
    event_name: String,
    #[serde(default)]
    event_time: f64,
    #[serde(default)]
    result: Option<serde_json::Value>,
    #[serde(default)]
    killer_name: String,
    #[serde(default)]
    victim_name: String,
    #[serde(default)]
    assisters: Vec<String>,
    #[serde(default)]
    kill_streak: u8,
    /// Who got first blood.
    #[serde(default)]
    recipient: String,
    #[serde(default)]
    acer: String,
}

impl Event {
    /// What of it is the user's, who goes by `names`.
    fn moment(&self, names: &[&str]) -> Option<LolMoment> {
        let me = |name: &String| names.contains(&name.as_str());
        let took = || me(&self.killer_name) || self.assisters.iter().any(me);
        let (is_mine, moment) = match self.event_name.as_str() {
            "ChampionKill" if me(&self.victim_name) => (true, LolMoment::Death),
            "ChampionKill" => (me(&self.killer_name), LolMoment::Kill),
            "FirstBlood" => (me(&self.recipient), LolMoment::FirstBlood),
            "Multikill" => (
                me(&self.killer_name) && self.kill_streak >= 2,
                LolMoment::Multikill(self.kill_streak),
            ),
            "Ace" => (me(&self.acer), LolMoment::Ace),
            "DragonKill" => (took(), LolMoment::Dragon),
            "BaronKill" => (took(), LolMoment::Baron),
            _ => return None,
        };
        is_mine.then_some(moment)
    }
}

impl Player {
    fn names(&self) -> [&str; 3] {
        [&self.riot_id, &self.riot_id_game_name, &self.summoner_name]
    }
}

/// The user's game from the four answers; `None` if one can't be read or
/// the user isn't among the players.
fn read(stats: &[u8], name: &[u8], players: &[u8], events: &[u8]) -> Option<LolGame> {
    let stats: Stats = serde_json::from_slice(stats).ok()?;
    let name: String = serde_json::from_slice(name).ok()?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let players: Vec<Player> = serde_json::from_slice(players).ok()?;
    // The full Riot ID first; games before those only had a name.
    let by = |of: fn(&Player) -> &str| players.iter().find(|p| of(p) == name);
    let me = by(|p| &p.riot_id)
        .or_else(|| by(|p| &p.riot_id_game_name))
        .or_else(|| by(|p| &p.summoner_name))?;
    let events: Events = serde_json::from_slice(events).ok()?;
    let events: Vec<Event> = (events.events.into_iter())
        .filter_map(|event| serde_json::from_value(event).ok())
        .collect();
    let end = (events.iter()).rfind(|e| e.event_name == "GameEnd");
    let won = end
        .and_then(|e| e.result.as_ref()?.as_str())
        .and_then(|result| match result.to_ascii_lowercase().as_str() {
            "win" => Some(true),
            "lose" | "loss" => Some(false),
            _ => None,
        });
    // Events may only have the name without the tag; one that somebody else
    // in the game has too says nothing.
    let others = || players.iter().filter(|p| !std::ptr::eq(*p, me));
    let names: Vec<&str> = (me.names().into_iter())
        .filter(|name| !name.is_empty() && !others().any(|p| p.names().contains(name)))
        .collect();
    let mut own: Vec<LolEvent> = (events.iter())
        .filter_map(|e| {
            Some(LolEvent {
                id: e.event_id,
                at: e.event_time,
                what: e.moment(&names)?,
            })
        })
        .collect();
    own.sort_by_key(|e| e.id);
    let id = if me.riot_id.is_empty() {
        name
    } else {
        &me.riot_id
    };
    Some(LolGame {
        riot_id: id.to_owned(),
        champion: me.champion_name.clone(),
        kills: me.scores.kills,
        deaths: me.scores.deaths,
        assists: me.scores.assists,
        mode: stats.game_mode,
        seconds: stats.game_time.max(0.0),
        ended: end.is_some(),
        won,
        events: own,
    })
}

/// The stand-in for the game (`tools/lol-mock.mjs`), in debug builds only.
#[cfg(debug_assertions)]
mod mock {
    const ENV: &str = "ONYXCAST_LOL_MOCK";

    /// Its address if one is asked for; `Some(None)` if that is refused, so
    /// that the real game isn't asked instead.
    pub(super) fn base() -> Option<Option<String>> {
        let value = std::env::var_os(ENV)?.to_string_lossy().trim().to_owned();
        if value.is_empty() {
            return None;
        }
        let base = address(&value);
        if base.is_none() {
            log::error!("{ENV} must be a loopback address like http://127.0.0.1:8092");
        }
        Some(base)
    }

    /// `http` or `https` to an IP address of this PC, with a port.
    pub(super) fn address(text: &str) -> Option<String> {
        let (scheme, rest) = text.split_once("://")?;
        if !matches!(scheme, "http" | "https") {
            return None;
        }
        let plain = crate::twitch::mock::loopback(ENV, &format!("http://{rest}")).ok()?;
        Some(plain.replacen("http", scheme, 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATS: &str = r#"{"gameMode":"CLASSIC","gameTime":1512.7,"mapName":"Map11","mapNumber":11,"mapTerrain":"Default"}"#;
    const NAME: &str = r#""Riot Tuxedo#TXC1""#;
    const EVENTS: &str =
        r#"{"Events":[{"EventID":0,"EventName":"GameStart","EventTime":0.03},{"EventID":1}]}"#;

    fn players() -> String {
        let player = |name: &str, tag: &str, champion: &str, kills: u32| {
            format!(
                r#"{{"championName":"{champion}","isBot":false,"items":[],"level":1,
                "scores":{{"assists":7,"creepScore":100,"deaths":2,"kills":{kills},"wardScore":0.0}},
                "summonerName":"{name}#{tag}","riotId":"{name}#{tag}",
                "riotIdGameName":"{name}","riotIdTagLine":"{tag}","team":"ORDER"}}"#
            )
        };
        format!(
            "[{},{}]",
            player("Riot Tuxedo", "EUW", "Lux", 9),
            player("Riot Tuxedo", "TXC1", "Annie", 5)
        )
    }

    fn game(stats: &str, name: &str, players: &str, events: &str) -> Option<LolGame> {
        read(
            stats.as_bytes(),
            name.as_bytes(),
            players.as_bytes(),
            events.as_bytes(),
        )
    }

    #[test]
    fn only_the_own_line_is_read() {
        let game = game(STATS, NAME, &players(), EVENTS).unwrap();
        let expected = LolGame {
            riot_id: "Riot Tuxedo#TXC1".into(),
            champion: "Annie".into(),
            kills: 5,
            deaths: 2,
            assists: 7,
            mode: "CLASSIC".into(),
            seconds: 1512.7,
            ended: false,
            won: None,
            events: Vec::new(),
        };
        assert_eq!(game, expected);
    }

    #[test]
    fn only_the_own_events_are_read() {
        let events = r#"{"Events":[
            {"EventID":0,"EventName":"GameStart","EventTime":0.03},
            {"EventID":2,"EventName":"ChampionKill","EventTime":90.5,"VictimName":"Bot","KillerName":"Riot Tuxedo","Assisters":[]},
            {"EventID":1,"EventName":"ChampionKill","KillerName":7},
            {"EventID":3,"EventName":"FirstBlood","EventTime":90.5,"Recipient":"Riot Tuxedo"},
            {"EventID":4,"EventName":"ChampionKill","EventTime":95.0,"VictimName":"Bot","KillerName":"Ada","Assisters":["Riot Tuxedo"]},
            {"EventID":5,"EventName":"Multikill","EventTime":99.0,"KillerName":"Riot Tuxedo","KillStreak":3},
            {"EventID":6,"EventName":"Multikill","EventTime":99.0,"KillerName":"Ada","KillStreak":5},
            {"EventID":7,"EventName":"DragonKill","EventTime":120.0,"DragonType":"Earth","Stolen":"False","KillerName":"Ada","Assisters":["Riot Tuxedo"]},
            {"EventID":8,"EventName":"BaronKill","EventTime":130.0,"Stolen":"False","KillerName":"Ada","Assisters":[]},
            {"EventID":9,"EventName":"ChampionKill","EventTime":140.0,"VictimName":"Riot Tuxedo","KillerName":"Minion_1","Assisters":[]},
            {"EventID":10,"EventName":"Ace","EventTime":150.0,"Acer":"Riot Tuxedo#TXC1","AcingTeam":"ORDER"}
        ]}"#;
        let of = |players: &str| {
            let game = game(STATS, NAME, players, events).unwrap();
            game.events
                .iter()
                .map(|e| (e.id, e.what))
                .collect::<Vec<_>>()
        };
        let alone = r#"[{"championName":"Annie","riotId":"Riot Tuxedo#TXC1","riotIdGameName":"Riot Tuxedo",
            "summonerName":"Riot Tuxedo#TXC1","scores":{"kills":1,"deaths":2,"assists":3}}]"#;
        use LolMoment as M;
        assert_eq!(
            of(alone),
            [
                (2, M::Kill),
                (3, M::FirstBlood),
                (5, M::Multikill(3)),
                (7, M::Dragon),
                (9, M::Death),
                (10, M::Ace)
            ]
        );
        // Another player has the same name with another tag.
        assert_eq!(of(&players()), [(10, M::Ace)]);
    }

    #[test]
    fn how_it_ended() {
        let ended = |more: &str| {
            let events = format!(
                r#"{{"Events":[{{"EventName":"GameStart"}},{{"EventName":"GameEnd"{more}}}]}}"#
            );
            let game = game(STATS, NAME, &players(), &events).unwrap();
            (game.ended, game.won)
        };
        assert_eq!(ended(r#","Result":"Win""#), (true, Some(true)));
        assert_eq!(ended(r#","Result":"Lose""#), (true, Some(false)));
        // Riot doesn't promise any of this.
        assert_eq!(ended(""), (true, None));
        assert_eq!(ended(r#","Result":3"#), (true, None));
        assert_eq!(ended(r#","Result":"Draw""#), (true, None));
    }

    #[test]
    fn without_the_user_there_is_no_game() {
        // Watching somebody else's.
        assert_eq!(game(STATS, r#""""#, &players(), EVENTS), None);
        assert_eq!(game(STATS, r#""Ada#EUW""#, &players(), EVENTS), None);
        assert_eq!(game(STATS, NAME, "[]", EVENTS), None);
        assert_eq!(game("{}", NAME, &players(), EVENTS), None);
        assert_eq!(game(STATS, NAME, &players(), r#"{"errorCode":"X"}"#), None);
        // From before Riot IDs.
        let old = r#"[{"championName":"Lux","summonerName":"Ada","scores":{"kills":1,"deaths":2,"assists":3}}]"#;
        let game = game(STATS, r#""Ada""#, old, EVENTS).unwrap();
        assert_eq!((game.riot_id.as_str(), game.kills), ("Ada", 1));
    }

    #[test]
    #[cfg(debug_assertions)]
    fn the_stand_in_is_on_this_pc() {
        let ok = mock::address("https://127.0.0.1:8092/");
        assert_eq!(ok.as_deref(), Some("https://127.0.0.1:8092"));
        let ok = mock::address("http://127.0.0.1:8092");
        assert_eq!(ok.as_deref(), Some("http://127.0.0.1:8092"));
        for bad in [
            "https://192.168.1.5:2999",
            "https://localhost:2999",
            "ftp://127.0.0.1:2999",
            "127.0.0.1:2999",
            "http://https://127.0.0.1:1",
        ] {
            assert_eq!(mock::address(bad), None, "{bad}");
        }
    }

    /// Only four addresses, all of them on this PC.
    #[test]
    fn nobody_else_is_asked() {
        use std::io::{Read as _, Write as _};
        assert!(GAME.starts_with("https://127.0.0.1:2999"));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let players = players();
            let mut asked = Vec::new();
            for body in [STATS, NAME, &players, EVENTS] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 2048];
                let n = stream.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..n]).into_owned();
                asked.push(request.split(' ').nth(1).unwrap().to_owned());
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            asked
        });
        let client = LolClient {
            agent: crate::net::game_agent(TIMEOUT),
            base: Some(base),
        };
        assert!(matches!(client.ask(), LolState::Playing(_)));
        assert_eq!(
            server.join().unwrap(),
            [
                "/liveclientdata/gamestats",
                "/liveclientdata/activeplayername",
                "/liveclientdata/playerlist",
                "/liveclientdata/eventdata"
            ]
        );
        // It is gone now.
        assert_eq!(client.ask(), LolState::NoGame);
    }
}
