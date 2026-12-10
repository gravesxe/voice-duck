# Home Manager module: services.voice-duck
{
  config,
  lib,
  ...
}:

let
  cfg = config.services.voice-duck;
  flagList =
    flag:
    lib.concatMap (value: [
      flag
      value
    ]);
in
{
  options = {
    services = {
      voice-duck = {
        enable = lib.mkEnableOption "voice-duck, which lowers other apps' audio while someone speaks in a voice app";

        package = lib.mkOption {
          type = lib.types.package;
          description = "The voice-duck package to use.";
        };

        voiceApps = lib.mkOption {
          type = lib.types.nonEmptyListOf lib.types.str;
          example = [
            "equibop"
            "WEBRTC VoiceEngine"
          ];
          description = ''
            Apps whose speech lowers everything else. Each entry is matched case-insensitively against a playback
            stream's `application.name` or `node.name`; a trailing `*` matches a prefix. List the live names with
            `pw-dump | jq -r '.[] | select(.info.props."media.class"=="Stream/Output/Audio") | .info.props."application.name"'`.
          '';
        };

        excludeApps = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
          description = "Apps never lowered (same matching as voiceApps). Everything else is ducked.";
        };

        duckPercent = lib.mkOption {
          type = lib.types.numbers.between 0 100;
          default = 25;
          description = ''
            Volume other apps play at while someone speaks, in % of their own volume.
            25 sounds roughly half as loud; 0 is silent; 100 disables ducking.
          '';
        };

        thresholdDb = lib.mkOption {
          type = lib.types.numbers.between (-120) 0;
          default = -50;
          description = "Voice-stream RMS level (dBFS) counted as speech.";
        };

        attackMs = lib.mkOption {
          type = lib.types.ints.positive;
          default = 80;
          description = "Time to fade other apps down once speech starts.";
        };

        holdMs = lib.mkOption {
          type = lib.types.ints.unsigned;
          default = 700;
          description = "How long other apps stay lowered after speech stops.";
        };

        releaseMs = lib.mkOption {
          type = lib.types.ints.positive;
          default = 900;
          description = "Time to fade other apps back up after the hold.";
        };
      };
    };
  };

  config = lib.mkIf cfg.enable {
    home = {
      packages = [ cfg.package ];
    };

    systemd = {
      user = {
        services = {
          voice-duck = {
            Unit = {
              Description = "Lower other apps while someone speaks in a voice app";
              After = [
                "pipewire.service"
                "wireplumber.service"
              ];
              # Restarted with PipeWire; a fresh instance resets every stream's volume when it binds it
              BindsTo = [ "pipewire.service" ];
            };
            Install = {
              WantedBy = [ "pipewire.service" ];
            };
            Service = {
              ExecStart = lib.escapeShellArgs (
                [
                  (lib.getExe cfg.package)
                  "--duck-volume"
                  (toString cfg.duckPercent)
                  "--threshold-db"
                  (toString cfg.thresholdDb)
                  "--attack-ms"
                  (toString cfg.attackMs)
                  "--hold-ms"
                  (toString cfg.holdMs)
                  "--release-ms"
                  (toString cfg.releaseMs)
                ]
                ++ flagList "--source" cfg.voiceApps
                ++ flagList "--exclude" cfg.excludeApps
              );
              Restart = "always";
              RestartSec = 2;
            };
          };
        };
      };
    };
  };
}
