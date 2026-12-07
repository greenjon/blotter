#!/usr/bin/env bash
# End-to-end PipeWire test for CI: starts a private PipeWire + WirePlumber,
# publishes GStreamer test bars as a Video/Source node, and checks that
# Blotter receives and draws them. Run inside dbus-run-session and xvfb-run.
set -euo pipefail

BIN=${1:?usage: pipewire-smoke.sh <blotter binary> <frames dir>}
FRAMES=${2:?usage: pipewire-smoke.sh <blotter binary> <frames dir>}

XDG_RUNTIME_DIR=$(mktemp -d)
export XDG_RUNTIME_DIR
pids=()
cleanup() { kill "${pids[@]}" 2>/dev/null || true; }
trap cleanup EXIT

pipewire & pids+=($!)
sleep 1
wireplumber & pids+=($!)
sleep 2

gst-launch-1.0 -q videotestsrc is-live=true \
  ! video/x-raw,format=BGRx,width=640,height=360,framerate=30/1 \
  ! pipewiresink mode=provide \
    'stream-properties=props,media.class=Video/Source,node.name=blotter-test-src' &
pids+=($!)
sleep 2

"$BIN" --pipewire blotter-test-src --smoke-frames 10 --dump-frame "$FRAMES/pipewire.png"
