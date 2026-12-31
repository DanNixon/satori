# Supported/Tested cameras

This lists some known working configurations for specific cameras.
However, any video feed that the [libav](https://ffmpeg.org/) libraries used by the agent can decode will just work.
Having `ffplay` correctly and reliably display the stream from your camera is still a good indication that it will work well with Satori, since `ffplay` uses the same libraries.

The agent enables timestamp generation, corrupt packet discarding and low latency decoding by default, so the options that older versions required in `ffmpeg_input_args` are no longer needed.
Per-camera options that libav accepts when opening the input can be set under `stream.input_options`.

## [Reolink RLC-520A](https://reolink.com/product/rlc-520a/)

(has also been used on several other 5MP Reolink cameras)

```toml
[stream]
url = "https://<HOST>/flv?port=1935&app=bcs&stream=channel0_main.bcs&user=<USER>&password=<PASS>"
hls_segment_time = 6
hls_retained_segment_count = 14400
avoid_negative_ts = "make_zero"

[stream.input_options]
timeout = "5000000"
```

## [Reolink RLC-820A](https://reolink.com/product/rlc-820a/)

```toml
[stream]
url = "rtsp://<USER>:<PASS>@<HOST>/Preview_01_main"
hls_segment_time = 6
hls_retained_segment_count = 14400
```

## [Unifi UVC G3 Flex](https://uk.store.ui.com/uk/en/products/uvc-g3-flex)

```toml
[stream]
url = "rtsp://<USER>:<PASS>@<HOST>/s0"
hls_segment_time = 6
hls_retained_segment_count = 14400
```
