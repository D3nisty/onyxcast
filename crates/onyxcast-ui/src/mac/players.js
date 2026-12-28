// What Spotify and Music play, one line of JSON a second. Runs only while
// one of the players named in the arguments does, and never starts them.
// It ends with Onyxcast, when nobody reads what it writes.
ObjC.import("Foundation");

const IDS = { Spotify: "com.spotify.client", Music: "com.apple.Music" };

function look(name) {
  const player = Application(IDS[name]);
  if (!player.running()) return null;
  const state = player.playerState();
  if (state === "stopped") return null;
  const track = player.currentTrack;
  const spotify = name === "Spotify";
  return {
    app: name,
    title: track.name() || "",
    artist: track.artist() || "",
    album: track.album() || "",
    playing: state === "playing",
    position: player.playerPosition() || 0,
    // Spotify counts milliseconds, Music seconds.
    duration: (track.duration() || 0) / (spotify ? 1000 : 1),
    cover: spotify ? track.artworkUrl() || "" : "",
  };
}

function run(names) {
  const out = $.NSFileHandle.fileHandleWithStandardOutput;
  for (;;) {
    const result = { tracks: [], refused: false };
    for (const name of names) {
      try {
        const track = look(name);
        if (track) result.tracks.push(track);
      } catch (error) {
        // -1743: the user did not allow Onyxcast to ask this player.
        // Others come and go, e.g. between two songs.
        if (error.errorNumber === -1743) result.refused = true;
      }
    }
    const line = $(JSON.stringify(result) + "\n");
    out.writeData(line.dataUsingEncoding($.NSUTF8StringEncoding));
    delay(1);
  }
}
