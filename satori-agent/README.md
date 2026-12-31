# Agent

The agent (better name wanted) is the component that bridges a camera (or any video source supported by the [libav](https://ffmpeg.org/) libraries) to Satori.

It captures the camera's stream in-process and remuxes it into a HLS stream of retained MPEG-TS segments, without shelling out to any external program.

It has the following responsibilities:

- Recording video from a single camera
- Storing said video for a given retention period
- Providing a HLS endpoint to access the stored video
- Providing an HTTP endpoint for a image/MJPEG stream
- Providing a very basic browser based video player for it's camera's video
- Providing health and operational metrics

## Configuration

There should be one instance of the agent for every camera in the system.

An example config file is shown below:

```toml
# The directory in which recorded video will be saved.
# This can either be persistent storage if you want resilience in the event of
# power failure or want a long history of consistent recording, or
# volatile/in-memory (e.g. tmpfs or ramfs) if you only care about as much video
# as you can fit in memory and can live with the loss of video on power cycle.
video_directory = "/mnt/video/this-camera"

# Delay in seconds before the first reconnect attempt after the camera input
# fails or ends. Repeated failures back off exponentially up to
# `max_reconnect_delay`.
reconnect_delay = 5

# Optional. Upper bound in seconds on the reconnect backoff. Defaults to 60.
max_reconnect_delay = 60

# Optional. Seconds without any data from the camera, after the connection
# is established, before the input is torn down and reopened. Opening the
# input is not subject to this timeout, because cameras can take a while
# to answer. Defaults to 30.
stall_timeout = 30

[stream]
# The URL of the video source, in any format libav supports (for example RTSP,
# RTMP or FLV over HTTP).
# See `supported-cameras.md` for known working settings for specific cameras.
url = "http://<this-camera>/flv?port=1935&app=bcs&stream=channel0_main.bcs&user=<user>&password=<pass>"

# Duration in seconds of a HLS segment.
# Shorter segments will reduce the latency of the HLS stream.
hls_segment_time = 6

# Number of HLS segments to retain.
# This will determine the duration of video that is retained (i.e. 14400 (hls_retained_segment_count) * 6 (hls_segment_time) = 86400 (1 day)).
hls_retained_segment_count = 14400

# Optional. Generate presentation timestamps for streams that do not carry
# them. Defaults to true.
generate_pts = true

# Optional. Discard corrupt packets instead of passing them to the muxer.
# Defaults to true.
discard_corrupt = true

# Optional. Request low latency decoding when producing snapshots.
# Defaults to true.
low_delay = true

# Optional. Allow experimental codec compliance when decoding for snapshots.
# Defaults to false.
strict_experimental = false

# Optional. How to handle negative timestamps in the output: `auto`,
# `disabled`, `make_non_negative` or `make_zero`. Defaults to libav's `auto`.
avoid_negative_ts = "auto"

# Optional. Options passed to libav when opening the input, such as `timeout`
# or `rtsp_transport`. See `supported-cameras.md` for examples.
# This table must come last so the keys above stay in the `[stream]` table.
[stream.input_options]
timeout = "5000000"
```

Unknown keys are rejected, so a typo in a key name is reported at startup rather than ignored.
Keys removed in favour of protocol-neutral replacements (`ffmpeg_input_args`, `ffmpeg_restart_delay`) are reported with the name of their replacement.

## HTTP API

The following endpoints are available on the HTTP server address of a running agent:

- `/jpeg`: a single frame in JPEG format, updated every second
- `/mjpeg`: an MJPEG stream, updated every second
- `/hls`: HLS stream for the recorded video (supports time-based filtering, see below)
- `/player`: a basic browser based player for the HLS stream
- `/healthz`: reports whether the agent is actively recording (see below)

### HLS and Player Endpoint Query Parameters

The `/hls` and `/player` endpoints support optional query parameters to filter the returned playlist by time:

- `since`: Start timestamp in RFC3339 format (e.g., `2022-12-30T18:10:00+00:00`). Only segments that end at or after this time are included.
- `until`: End timestamp in RFC3339 format (e.g., `2022-12-30T18:20:00+00:00`). Only segments that start at or before this time are included.

Examples:

- `/hls?since=2022-12-30T18:10:00+00:00` - Get all segments from 18:10:00 onwards
- `/hls?until=2022-12-30T18:20:00+00:00` - Get all segments up to 18:20:00
- `/hls?since=2022-12-30T18:10:00+00:00&until=2022-12-30T18:20:00+00:00` - Get segments between 18:10:00 and 18:20:00
- `/hls` - Get all available segments (no filtering)
- `/player?since=2022-12-30T18:10:00+00:00&until=2022-12-30T18:20:00+00:00` - Open player with filtered segments

Offsets must be percent-encoded (`+` becomes `%2B`), since a raw `+` in a query string decodes to a space.

### Health Endpoint

`GET /healthz` reports whether the agent is actively recording, which lets an orchestrator tell a live process from one that has lost its camera:

- `200 OK` with body `connected` when media is being received normally
- `503 Service Unavailable` with body `disconnected` or `stalled` otherwise

This is distinct from the `/health` path served by the Prometheus exporter on the observability address, which only reports that the process is up.

## Metrics

The following metrics are exported on the observability address:

| Metric | Type | Description |
| --- | --- | --- |
| `satori_agent_build_info` | gauge | Always 1, labelled with the agent version |
| `satori_agent_stream_connected` | gauge | 1 when connected to the camera, 0 otherwise |
| `satori_agent_stream_reconnects_total` | counter | Input (re)open attempts, labelled by `reason` |
| `satori_agent_stream_errors_total` | counter | Pipeline errors, labelled by the `kind` of stage |
| `satori_agent_stream_last_data_timestamp_seconds` | gauge | Unix time of the last packet received from the camera |
| `satori_agent_stream_last_segment_timestamp_seconds` | gauge | Unix time of the last playlist change, i.e. the last segment written |
| `satori_agent_input_packets_total` | counter | Packets read from the camera |
| `satori_agent_input_bytes_total` | counter | Bytes read from the camera |
| `satori_agent_segment_write_errors_total` | counter | Packets the muxer failed to write |
| `satori_agent_segments` | gauge | Segments currently listed in the playlist |
| `satori_agent_jpeg_frames_total` | counter | JPEG snapshots produced |
| `satori_agent_jpeg_frames_dropped_total` | counter | Packets discarded before decoding because the snapshot queue was full |
| `satori_agent_jpeg_encode_duration_seconds` | histogram | Time to scale and JPEG encode a snapshot |
| `satori_agent_disk_usage_bytes` | gauge | Disk usage of the video directory |
| `satori_agent_http_requests_total` | counter | HTTP requests, labelled by `route` and `status` |
| `satori_agent_http_request_duration_seconds` | histogram | HTTP handler latency, labelled by `route` |

Counters that have not yet occurred are not exported, so the absence of `satori_agent_stream_reconnects_total` means the input has never been reopened.
