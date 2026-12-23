# Onyxcast's helper for Sony cameras

A small program that lets [Onyxcast](../../README.md) control Sony cameras
through Sony's Camera Remote SDK. It is a program of its own, with its own
licence (MIT), because the SDK is proprietary and Onyxcast is under the GPL:
Onyxcast never links or loads the SDK, it only talks to this program over
stdin and stdout, and works without it.

Neither this program nor Onyxcast is made, endorsed or supported by Sony. The
SDK is not part of this repository; get it from Sony and mind its licence
before you pass on anything built with it.

## Building

Windows, with Rust and the Visual Studio C++ build tools. `CRSDK_DIR` is the
unpacked SDK, the folder that has `app\CRSDK` and `external\crsdk`. In this
directory:

```bat
set CRSDK_DIR=C:\path\to\the\sdk
cargo build --release --features sdk
```

`target\release` then has `onyxcast-sony-camera.exe`, and next to it the
SDK's libraries (`Cr_Core.dll`, `monitor_protocol*.dll` and the folder
`CrAdapter`). They belong together.

Without `--features sdk` no SDK is needed, and only `--simulate` finds
cameras: simulated ones, for tests and for trying Onyxcast. `cargo test` uses
them; the top of `src/sim.rs` says what they can do.

To pass it on with a test version, put the program and the libraries into a
folder, add this directory's `LICENSE` as `LICENSE.txt` and the licences of
the SDK's open source parts as `licenses\libssh2.txt`, `libusb.txt`,
`openssl.txt` and `opencv.txt` (from the SDK's
`SourceCodeOfOpenSourceSoftware`), and run
`cargo xtask package --camera <folder>`. It adds the points Sony's licence
wants every user to know.

`onyxcast-sony-camera --version` prints the version and the library's.

## Where Onyxcast looks for it

1. the program chosen in Onyxcast (Camera panel → Cameras…),
2. `sony-camera\onyxcast-sony-camera.exe` next to `onyxcast.exe`.

A debug build of Onyxcast uses the program named by `ONYXCAST_CAMERA_SIM`
instead and starts it with `--simulate`.

## The protocol

One JSON object a line, UTF-8, on stdin (requests) and stdout (replies and
events). Closing stdin ends the program. Version 1; unknown fields and events
are to be ignored.

The program starts with

```json
{"event":"hello","protocol":1,"version":"0.1.0","library":"2.02.00","simulated":false,"models":["ILCE-7M4"]}
```

`library` is `null` without the SDK, `models` are the ones that can be
connected by their address.

Every request has an `id` of its own, which its reply repeats:
`{"id":1,"ok":true}`, or `{"id":1,"ok":false,"error":"refused","code":0}`,
where `code` is the SDK's error number. Replies can come in another order than
the requests.

| Request | Reply |
|---|---|
| `{"id":1,"cmd":"ping"}` | |
| `{"id":1,"cmd":"search"}` | `cameras`: each with `key`, `name`, `model`, `address`, `connection` (`usb`, `network`), `login`, `pairing`. Takes a few seconds |
| `{"id":1,"cmd":"fingerprint","target":{…}}` | `fingerprint` of a camera that wants a login |
| `{"id":1,"cmd":"connect","camera":"a","target":{…}}` | once connected. `camera` is a name of your choice for the other requests |
| `{"id":1,"cmd":"disconnect","camera":"a"}` | |
| `{"id":1,"cmd":"set","camera":"a","property":"iso","value":"800"}` | once the camera has the value |
| `{"id":1,"cmd":"act","camera":"a","action":"zoom","value":-1}` | |
| `{"id":1,"cmd":"quit"}` | |

A `target` has the `key` of a found camera, or `address` and `model`; a camera
with a login also needs `login` (true), `user`, `password` and the
`fingerprint` its owner has confirmed.

Actions: `autofocus` (1 holds it, 0 lets go), `focus` (−7 to 7, nearer to
farther), `zoom` (a speed, out to in, until 0; it ends by itself after 15
seconds) and `record` (1, 0: the recording on the camera's card).

Events:

```json
{"event":"connection","camera":"a","state":"disconnected","error":"lost","code":33287}
{"event":"properties","camera":"a","changed":[{"id":"iso","value":"800","writable":true,"values":["auto","100","200"]}],"gone":["aperture"]}
{"event":"log","text":"…"}
```

`state` is `connected`, `reconnecting` (the SDK tries by itself, for some
minutes) or `disconnected`. The first `properties` event after connecting has
all the camera has, later ones what is new. A property has its settable
`values`, or a `range` of smallest value, largest value and step; `value` is
`null` when the camera shows nothing. The actions a camera knows appear as
properties too, `writable` when they are possible right now.

Values are text: `"2.8"`, `"1/50"` or `"0.4"` (seconds), `"auto"`, `"+0.7"`,
and names such as `"daylight"`; `src/codec.rs` and the table in
`shim/shim.cpp` have them all. A value without a name is `"0x…"` and can be
set like the others.

Errors: `not_found`, `no_usb`, `unreachable`, `timeout`, `rejected` (not
paired), `busy`, `in_use`, `login`, `no_login`, `fingerprint`, `lost`,
`cancelled`, `replaced` (by a newer value for the property), `refused`,
`unknown_property`, `not_connected`, `no_library`, `no_adapter` (the folder
`CrAdapter` is missing), `unknown_command`, `failed`.
