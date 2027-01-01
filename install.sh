#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$PATH"

GET_MODEL=1
for arg in "$@"; do
    case "$arg" in
        --no-model) GET_MODEL=0 ;;
        -h|--help)
            echo "usage: ./install.sh [--no-model]"
            echo "  --no-model  skip downloading the speech models (110 MB)"
            exit 0 ;;
        *) echo "unknown option: $arg" >&2; exit 1 ;;
    esac
done

BIN_DIR="$HOME/.local/bin"
BIN="$BIN_DIR/voicetype"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
MODELS="${VOICETYPE_MODELS:-$DATA/voicetype/models}"
APPS="$DATA/applications"
UNITS="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
# A fixed revision, so the models always match the bundled TinyASR code.
MODEL_URL="https://huggingface.co/TelegramMessenger/TinyASR/resolve/688bb321efd4609a4ff1378647faba0a6ce4e48e/models"

say() { printf '\033[1;35m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!!\033[0m %s\n' "$*"; }

missing=()
for cmd in cargo pw-record pactl wl-copy wl-paste ydotool ydotoold curl; do
    command -v "$cmd" >/dev/null || missing+=("$cmd")
done
if ((${#missing[@]})); then
    warn "missing: ${missing[*]}"
    echo "Install them first, for example:"
    echo "  Fedora:        sudo dnf install cargo pipewire-utils pulseaudio-utils wl-clipboard ydotool curl"
    echo "  Ubuntu/Debian: sudo apt install cargo pipewire-bin pulseaudio-utils wl-clipboard ydotool curl"
    echo "  Arch:          sudo pacman -S rust pipewire libpulse wl-clipboard ydotool curl"
    exit 1
fi

say "Building (this takes a few minutes the first time)"
cargo build --release
install -Dm755 target/release/voicetype "$BIN"
say "Installed $BIN"

if ((GET_MODEL)); then
    mkdir -p "$MODELS"
    for f in en-ru-uk.tzf ta-te-kn-ml.tzf hi-mr-ur.tzf silero_vad.onnx tinylid.bin; do
        [[ -s "$MODELS/$f" ]] && continue
        say "Downloading $f"
        curl -L --fail -o "$MODELS/$f.gz.part" "$MODEL_URL/$f.gz"
        gzip -dc "$MODELS/$f.gz.part" > "$MODELS/$f.part"
        mv "$MODELS/$f.part" "$MODELS/$f"
        rm "$MODELS/$f.gz.part"
    done
fi

mkdir -p "$APPS" "$UNITS"
for f in packaging/*.desktop; do
    sed "s|@BIN@|$BIN|" "$f" > "$APPS/$(basename "$f")"
done
install -m644 packaging/voicetype.service "$UNITS/voicetype.service"

if ! pgrep -x ydotoold >/dev/null && ! systemctl is-active --quiet ydotool 2>/dev/null; then
    install -m644 packaging/ydotool.service "$UNITS/ydotool.service"
    YDOTOOL_USER=1
fi

# Shortcuts from older versions; holding Ctrl replaces them.
rm -f "$APPS/voicetype-auto.desktop" "$APPS/voicetype-te.desktop"

can_read_keyboard() {
    local name
    for name in /sys/class/input/event*/device/name; do
        [[ -r "/dev/input/$(basename "$(dirname "$(dirname "$name")")")" ]] && grep -qi keyboard "$name" && return 0
    done
    return 1
}
if [[ ! -w /dev/uinput ]] || ! can_read_keyboard; then
    warn "Holding Ctrl to talk needs permission to read your keyboard. Be aware that every program you run could then"
    warn "read your keystrokes too. If that is fine with you, run this once:"
    echo "  sudo install -m644 $PWD/packaging/70-voicetype.rules /etc/udev/rules.d/ && sudo udevadm control --reload && sudo udevadm trigger --subsystem-match=input --subsystem-match=misc --action=change"
    echo "Otherwise bind a shortcut in your desktop settings to:  $BIN toggle"
fi

systemctl --user daemon-reload
if [[ "${YDOTOOL_USER:-0}" == 1 ]]; then
    systemctl --user enable --now ydotool.service || warn "could not start ydotoold"
fi
systemctl --user enable voicetype.service >/dev/null
systemctl --user restart voicetype.service

say "Done. Hold Ctrl, speak, and let go."
