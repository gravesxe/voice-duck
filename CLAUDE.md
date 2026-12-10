# voice-duck

Always reply in caveman mode: invoke the `caveman:caveman` skill at the start of every session and keep it on.

Rust daemon: while someone speaks in a voice app (e.g. Equibop), lowers every other app's audio via PipeWire.
App-agnostic: nothing in `src/` may name a specific app; apps come only from `--source` / `--exclude`.

## Layout
- `src/main.rs` — the whole daemon (single file, single-threaded, `pipewire` crate 0.10, no other deps)
- `nix/package.nix` — `buildRustPackage` (needs `pkg-config` + `rustPlatform.bindgenHook` + `pipewire`)
- `nix/hm-module.nix` — Home Manager module `services.voice-duck` → systemd user unit bound to `pipewire.service`
- `flake.nix` — packages, `overlays.default`, `homeManagerModules.default`, devShell, formatter (nixfmt)
- Consumer: `~/.nix` uses this as input `voice-duck` (`path:/home/light/Projects/voice-duck`, later `github:gravesxe/voice-duck`); its `home/services/voice-duck.nix` sets `voiceApps = [ "equibop" ]; duckPercent = 25;`, and SUPER+F7 in `~/.nix/hyprland/keybinds.lua` toggles the unit

## How it works (keep these invariants)
- Ducks via each stream's `volume` Props param, NOT `channelVolumes`. `volume` is a separate multiplier: pavucontrol/wpctl don't show it and WirePlumber restore-stream doesn't persist it. Never touch `channelVolumes`.
- Detection: one passive capture stream per source node (`target.object` = its `object.serial`, `node.passive`, `node.dont-reconnect` so it never falls back to the mic), F32 mono, RMS per buffer vs threshold. Capture is post-volume (the voice app's own volume affects the level).
- Process callbacks run on the main loop (no `RT_PROCESS`), so `Rc<RefCell<…>>` is fine. Ramp runs inside the callbacks, in dB, stepped by wall time (several sources must not speed it up; first tick uses a nominal 20 ms).
- 1 Hz safety timer restores if no buffers for 500 ms (voice stream paused or gone).
- Every newly bound target gets the current gain immediately; this also clears stale ducks left by a killed instance.
- SIGTERM/SIGINT: signal sources MUST be added before `ContextRc::new` (the data thread inherits the signal mask; otherwise the default action kills us mid-duck). Handler resets gain, then `core.sync` and quits on `done`.
- Core error on `PW_ID_CORE` → exit 1 so systemd restarts.
- Registry global props only carry `application.name`/`node.name` (no `application.process.binary`); match on those only. Trailing `*` = prefix match (use `str::get`, not slicing).
- CLI: `--duck-volume` = % volume others play AT (25 → ×0.25 → −12 dB; 0 capped at −96 dB). `--threshold-db` takes either sign.

## Workflow
- Dev: `nix develop`, then `cargo build` / `cargo clippy` / `cargo fmt`. Keep clippy (default lints) and `cargo fmt --check` clean; `nix fmt -- <files>` for Nix.
- `nix flake check` + `nix build` before committing; new files must be `git add`ed (flakes only see tracked files).
- Live test without touching real audio: create a null sink (`pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=duck-test media.class=Audio/Sink object.linger=true audio.position=[MONO] }'`), play a long tone and a short "voice" tone into it with `pw-play --raw --target duck-test -P '{node.name=… application.name=…}'`, run with `--source <voice name> --exclude equibop`, read `.info.params.Props[0].volume` via `pw-dump`, then `pw-cli destroy` the sink. Never leave the user's real streams ducked.
- Don't restart PipeWire to test the reconnect path without asking (it interrupts the user's audio).
- Release profile is fat LTO + `panic = "abort"`; keep deps minimal. Performance and privacy first: local-only, no network, no telemetry.

## Nix style
- Hierarchical attrsets: `services = { voice-duck = { … }; };`, not dotted `services.voice-duck.x = …;` chains.
- Keep flake inputs literal.

## Known limitations
- The voice app's own notification sounds also trigger a duck.
- An app that sets its own stream `volume` prop would conflict.
