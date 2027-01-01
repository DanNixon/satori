# AGENTS.md

Guidance for agents working in this repository.

## What this is

Satori is a Network Video Recorder (NVR) for IP cameras, written in Rust.
It records all cameras continuously as HLS segment files, and when an "event" is triggered via HTTP it archives the relevant time window of video to an object store (S3-compatible, local filesystem, or in-memory).
See `docs/overview.md` and `docs/architecture.md`.

Single Cargo workspace, Rust toolchain provided via `nixpkgs` in `flake.nix`.
Version number lives in `[workspace.package]` in the root `Cargo.toml`; binaries report it plus the git SHA via the `satori_common::version!()` macro.
All dependencies specified in the workspace `Cargo.toml`.

## Development environment

The project uses Nix (`.envrc` runs `use flake` via direnv).
The dev shell provides the Rust toolchain, formatters, tools and dependencies.
The integration tests also need a running Docker daemon (used by `ctlptl`/`kind`); the dev shell provides `tilt`, `ctlptl`, `kind`, `kubectl`, `docker-client` and `skopeo`.

## Commands

All Rust commands are run from the workspace root.

| Task | Command |
| --- | --- |
| Build | `cargo build --all-targets` |
| Lint (CI gate) | `cargo clippy --all-targets -- -D warnings` |
| Format (edits files) | `treefmt` |
| Format check (CI gate) | `treefmt --fail-on-change` |
| Dependency policy | `cargo deny check` |
| Unit tests | `cargo test` |
| Integration tests | `cargo test integration_tests -- --ignored --test-threads=1` |
| Single crate tests | `cargo test -p <crate>` |

CI job order (must all pass): treefmt check → cargo-deny → clippy `-D warnings` → build → `cargo test` → container images → integration tests.

Packages and OCI container images are built via Nix (`pkgs.dockerTools.buildImage`), one `default.nix` per binary crate:

```bash
nix build .#satori-agent
nix build .#satori-agent-container-image
```

(`satori-agent`, `satori-archiver`, `satori-camera-simulator`, `satori-event-processor`, `satori-storage-cli` each have a `default.nix` defining `<name>` and `<name>-container-image` running under `tini`. Rust packages are provided for all supported systems; container images are Linux-only.)

### Fake camera for development

`satori-camera-simulator` generates a synthetic video stream showing the current time and serves it over RTSP (default, `rtsp://127.0.0.1:8554/live/stream`) or RTMP (`--format rtmp`, default `127.0.0.1:1935`).
Useful as a camera source for the agent without hardware.
Flags: `--encoding h264|h265`, `--resolution WxH` (even dimensions required, 64..=7680), `--fps`, `--stream-path <app>/<stream>`, `--text`.

## Testing

Tests are inline `#[cfg(test)] mod test` modules inside `src/` files; there is no `tests/` directory.
The `satori-integration-tests` crate holds end-to-end tests under `src/integration_tests/` (gated behind `#[cfg(test)]` in `lib.rs`).

Gotchas that will cost you time:

- **`cargo test` requires podman.** The `satori-storage` provider tests start a Garage (S3-compatible) container in a `#[ctor]` at test-binary startup (`satori-storage/src/provider/test/mod.rs`, image `docker.io/dxflrs/garage:v2.4.1`). Without podman installed, the whole `satori-storage` test binary panics before any test runs. This is why CI runs on ubuntu-latest (podman preinstalled).
- **Integration tests are `#[ignore]`d** and must be run explicitly with `-- --ignored`. They use Tilt and ctlptl: `ctlptl apply -f satori-integration-tests/ctlptl.yaml` creates a kind cluster (`kind-satori-integration-tests`) with a local registry on `localhost:5005`, then each test starts `tilt up` against `satori-integration-tests/Tiltfile` with a per-test namespace and configuration directory. Tilt builds the component images with Nix, pushes them to the local registry, deploys the components and port-forwards fixed host ports (`8000` event processor, `8001` archiver, `3900` Garage), hence CI's `--test-threads=1`. Tearing down each test deletes its namespace.
- **The first integration test run is slow.** Tilt builds release container images with `nix build .#<component>-container-image` (and `skopeo copy`s them to the local registry); subsequent runs reuse the Nix build cache. The test side of the contract lives in `satori-testing-utils/src/tilt.rs`.
- **`unused_crate_dependencies = "deny"` is set in every crate.** If you remove the last use of a dependency you must also remove it from that crate's `Cargo.toml`, or compilation fails. Same in reverse: adding a dependency to `Cargo.toml` but not using it fails the build.
- Storage provider tests run the same test bodies against three backends (`memory:///`, `file://`, `s3://`) via the `all_storage_tests!` macro; when adding a provider test, add the name to that macro list rather than writing a new test.
- `satori-storage` S3 tests manipulate env vars with `temp_env::with_vars` (`AWS_ENDPOINT`, `AWS_ALLOW_HTTP`, `AWS_REGION`, ...); `GarageDriver::set_credential_env_vars` sets process-global env vars, which is safe only because tests using it run serially in dedicated binaries.

Test helpers live in `satori-testing-utils`:

- `DummyStreamParams::new(start_time, segment_duration, count)` for historical streams, `new_ending_now(...)` for live-ish streams; the test harness turns each stream into a startup script for an in-cluster dummy HLS server (live streams keep the playlist at the current time).
- `TestEnvironment` / `TestEnvironmentBuilder` — orchestrates the Tilt deployment for a test, waits for components to become ready, provides helpers to inspect event processor state and archiver storage, and creates the S3 bucket.
- `GarageDriver` / `PodmanDriver` — S3 test backend for storage unit tests.
- `wait_for_url`.

## Workspace layout

| Crate | Kind | Role |
| --- | --- | --- |
| `satori-common` | lib | Shared types: `Event`, `Trigger`/`TriggerTemplate`, `OffsetTimestamp`, message schemas, HLS helpers, `load_config_file`, `version!` |
| `satori-storage` | lib | Storage `Provider` over `object_store` (memory/file/S3) with AES-256-GCM encryption at rest; retention/prune/export workflows |
| `satori-storage-cli` | bin | CLI over `satori-storage` (list/get/delete/prune/export/explore TUI/generate-key) |
| `satori-agent` | bin | One instance per camera: supervises `ffmpeg` to transcode camera input into retained HLS segments + JPEG/MJPEG frames; axum HTTP server (`/hls`, `/jpeg`, `/mjpeg`, `/player`) |
| `satori-event-processor` | bin | Receives `POST /trigger`, manages event lifecycle, fetches segments from agents' HLS endpoints, submits archive tasks to archivers |
| `satori-archiver` | bin | HTTP API (`POST /event`, `POST /video/{camera}`) that writes encrypted events/segments into the storage provider |
| `satori-camera-simulator` | bin | Synthetic RTSP/RTMP camera for testing (renders current time via ffmpeg/x264/x265 + xiu) |
| `satori-testing-utils` | lib | Test harness (above) |
| `satori-integration-tests` | lib (tests only) | End-to-end tests |

The `Tiltfile` and `ctlptl.yaml` under `satori-integration-tests/` define the integration test cluster and deployment.

## Architecture and data flow

Recording path: camera → `satori-agent` (ffmpeg, `-c copy`, HLS output with `-hls_flags append_list+delete_segments`, segment count determines retention window: `hls_segment_time * hls_retained_segment_count`) → local video directory.
The agent also decodes 1 fps JPEG frames from ffmpeg's stdout for the `/jpeg` and `/mjpeg` endpoints.
ffmpeg is restarted automatically after unexpected exits (`ffmpeg_restart_delay`); it is spawned with `setsid` and stopped via SIGINT.

Event path:

1. External system sends `POST /trigger` to the event processor with a JSON body (`satori_common::TriggerCommand`): `id` (required), optional `timestamp`, `reason`, `cameras`, `pre`/`post` durations in seconds.
2. The `id` is looked up in config `[triggers.templates.<id>]`; missing → `[triggers.fallback]`. Template + command merge into a `Trigger` with a `[start, end]` window (trigger timestamp ± pre/post).
3. Events are processed on an interval and immediately when a trigger arrives (`tokio::sync::watch`); processing expands each event by fetching the camera's HLS playlist (`HlsClient`), filtering segments to the window (`satori_common::filter_playlist_by_time`), and emitting one `ArchiveTask` per segment.
4. Archive tasks POST to each configured archiver (`storage_api_urls`): `POST /event` with the full `Event` JSON, `POST /video/{camera}` with an `ArchiveSegmentCommand { segment_url }` — the archiver fetches the segment itself from the agent's HLS URL.
5. Failed tasks go to a retry queue (persisted, retried every `archive_retry_interval` until `archive_failed_task_ttl`).
6. Event processor state (`active_events.json`, retry queue) persists in the `state_store` directory via `object_store::local::LocalFileSystem` and is reloaded on startup.

Storage path: `satori-archiver` (and `satori-storage-cli`) use `satori_storage::Provider`, which encrypts every object with AES-256-GCM before writing.
Layout in the store:

- `events/<timestamp>_<id>.json` — event metadata + segment lists (filename derived by `EventMetadata::filename()`, timestamp formatted with `{:.0}` of `OffsetTimestamp`)
- `segments/<camera>/<segment-filename>.ts`

Storage URL schemes accepted by `Provider::new`: `memory:///`, `file://<path>`, `s3://<bucket>/` (S3 built `AmazonS3Builder::from_env()`, so `AWS_ENDPOINT`, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_REGION`, `AWS_ALLOW_HTTP` env vars apply).

## Conventions

- **Errors**: binaries return `miette::Result` and wrap with `.into_diagnostic().wrap_err(...)`; libraries define `thiserror` error enums (e.g. `StorageError`/`StorageResult` in `satori-storage`).
- **Observability**: each daemon has an `o11y.rs` using the `metrics` crate with a Prometheus exporter on the observability address; HTTP handlers increment counters tagged by path or endpoint name.
- **Markdown**: linted by `mdl` with `.mdl_style.rb` (line-length rule MD013 disabled, MD007 indent 2, MD029 ordered). `typos` runs under treefmt with `--write-changes`, i.e. it auto-fixes spelling in place. Semantic line breaks should be used for markdown files and embedded markdown.
- **Dependencies**: workspace-level `[workspace.dependencies]` in root `Cargo.toml`; crates inherit with `dep.workspace = true`. `cargo deny` enforces a license allowlist and ignores three specific RUSTSEC advisories in `deny.toml` — adding a dependency with a non-allowed license fails CI.
- **Commit style**: short imperative summaries ("Add camera simulator", "Replace chrono with jiff for date and time handling"); dependabot PRs use conventional prefixes.
