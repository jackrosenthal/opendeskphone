# The ringtones and alarm tones of assets/ in Ogg Opus, for the Yealink T5x
# series, whose stock firmware must hold the whole ROM in RAM.  The output
# has the directories `ringtones` and `alarm-tones`, with each tone under its
# name in assets/, but for the suffix.
{
  runCommand,
  ffmpeg-headless,
  opus-tools,
  opusfile,
  libopusenc,
  libopus,
}:
let
  # Code picked by the build machine's processor rounds differently, and so
  # encodes differently.
  portable = libopus.overrideAttrs (old: {
    mesonFlags = old.mesonFlags ++ [ "-Drtcd=disabled" ];
  });
  encoder = opus-tools.override {
    libopusenc = libopusenc.override { libopus = portable; };
    opusfile = opusfile.override { libopus = portable; };
  };
in
runCommand "opendeskphone-opus-tones"
  {
    nativeBuildInputs = [
      ffmpeg-headless
      encoder
    ];
  }
  ''
    encode() {
      ffmpeg -nostdin -v error -i "$1" -f s16le - \
        | opusenc --quiet --raw --raw-rate 16000 --raw-chan 1 \
          --music --bitrate 28 --serial 1 --padding 0 --discard-comments \
          - "$2/$(basename "$1" .wav).opus"
    }
    export -f encode

    for tones in ${../assets/ringtones} ${../assets/alarm-tones}; do
      out_dir=$out/$(basename "$tones" | sed 's/^[^-]*-//')
      mkdir -p "$out_dir"
      printf '%s\0' "$tones"/*.wav \
        | xargs -0 -P "$NIX_BUILD_CORES" -I{} bash -euo pipefail -c 'encode "$1" "$2"' - {} "$out_dir"
      install -m 0644 "$tones/LICENSE-Apache-2.0.txt" "$out_dir/"
      {
        cat "$tones/NOTICE"
        printf '\nHere, each of the files is converted once more, from mu-law WAV to\n'
        printf 'Opus, and its name ends in .opus in place of .wav.\n'
      } > "$out_dir/NOTICE"
    done
  ''
