# Agent Guide: thingblock-link

## What this is

`thingblock-link` is the local Rust helper behind the ThingBlock editor's compile and flash. It serves the editor over WebSocket (default port 3030) and drives the `arduino-cli` daemon over gRPC. It is a separate repo from `thingblock-editor`; the shared contract is the WebSocket `{id, type, payload}` envelope and the `/resources/<pack>/…` URL layout.

## Layout

```text
src/
├── bin/thingblock-link   binary entry point
├── gateway/              transports (http_local, http_cloud, tcp_local)
├── service/              arduino, ble, thingblock services
└── utils/
proto/                    arduino-cli gRPC protos
arduino-cli-binaries/     dev-only arduino-cli binaries
thingblock-resource/      dev copy of the resource pack (gitignored)
scripts/bundle-data.sh    builds the arduino-cli data bundle in data/
```

## Build, test, lint

Rust edition 2024.

```sh
make dev                                  # run locally with debug logs
make help                                 # list Makefile targets
cargo build --release
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```
