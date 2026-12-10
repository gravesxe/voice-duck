# voice-duck

Lowers every other app's audio while someone is speaking in your voice chat, then brings it back when they stop.
It's built for PipeWire on Linux and works with any voice app that has its own playback stream, such as Discord
clients (Equibop, Vesktop), Mumble, or TeamSpeak.

- **Leaves your volumes alone.** It ramps each stream's separate `volume` multiplier, not the per-app volume shown
  in pavucontrol or `wpctl`. Your own levels are never changed, and WirePlumber saves nothing to disk.
- **Detects speech by listening.** A passive capture stream on each of the voice app's playback streams measures
  the level, so it doesn't need a Discord plugin or bot.
- **Is lightweight.** It's a single-threaded, event-driven Rust program using native PipeWire, about 10 MB of RAM.
  It only does work while the voice app's stream is running.
- **Cleans up after itself.** On SIGTERM it restores every stream before exiting. After a crash, the next start
  resets any stream that was left lowered.

## Usage

```
voice-duck --source APP... [--exclude APP]... [--duck-volume 25] [--threshold-db 50]
           [--attack-ms 80] [--hold-ms 700] [--release-ms 900]
```

| Option           | Default  | Meaning                                                                    |
| ---------------- | -------- | -------------------------------------------------------------------------- |
| `--source APP`   | required | Voice app whose speech triggers ducking. Repeat it for several apps.       |
| `--exclude APP`  | none     | App that is never lowered. Everything else that isn't a source is lowered. |
| `--duck-volume`  | `25`     | Volume other apps play at while someone speaks, in % of their own volume.  |
| `--threshold-db` | `50`     | Voice-stream RMS level (−dBFS) that counts as speech.                      |
| `--attack-ms`    | `80`     | Fade-down time.                                                            |
| `--hold-ms`      | `700`    | How long apps stay lowered after speech stops.                             |
| `--release-ms`   | `900`    | Fade-up time.                                                              |

`APP` is matched case-insensitively against a stream's `application.name` or `node.name`. A trailing `*` matches
a prefix, which helps for streams whose names contain a process ID. To list the playback streams that are
running:

```sh
pw-dump | jq -r '.[] | select(.info.props."media.class"=="Stream/Output/Audio") | .info.props."application.name"'
```

## Nix

The flake provides `packages.<system>.default`, `overlays.default` and a Home Manager module:

```nix
{
  inputs = {
    voice-duck = {
      url = "github:gravesxe/voice-duck";
      inputs = {
        nixpkgs = {
          follows = "nixpkgs";
        };
      };
    };
  };
}
```

```nix
# Home Manager
{ inputs, ... }:
{
  imports = [ inputs.voice-duck.homeManagerModules.default ];

  services = {
    voice-duck = {
      enable = true;
      voiceApps = [ "equibop" ];
      duckPercent = 25;
    };
  };
}
```

The module runs a `voice-duck` systemd user service that is bound to `pipewire.service`. To turn ducking off and
on during a session, run `systemctl --user stop voice-duck` and `systemctl --user start voice-duck`.

## Building

```sh
nix build            # or: nix develop, then cargo build --release
```

Outside Nix you need Rust 1.85 or newer (edition 2024), `pkg-config`, the libpipewire 0.3 development headers and
libclang, which bindgen uses.

## Limitations

- The voice app's own notification sounds also count as speech.
- An app that sets its own stream-level `volume` property would conflict with the ducking. Ordinary apps don't:
  PulseAudio clients and pavucontrol change `channelVolumes`.

## Licence

MIT
