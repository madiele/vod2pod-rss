# Media integration tests

These tests validate the complete feed-to-transcoded-audio path against an already running
vod2pod-rss instance. The application must be started with Redis, `ffmpeg`, `fpcalc`, and `yt-dlp`
available in its configured environment.

Install Chromaprint's `fpcalc` tool before running the tests. On Debian/Ubuntu:

```sh
sudo apt-get install ffmpeg libchromaprint-tools
```

On Windows, install `AcoustID.Chromaprint` with `winget`.

Create a virtual environment and install the test-only dependencies:

```sh
python3 -m venv .venv
. .venv/bin/activate
python -m pip install -r tests/requirements.txt
```

Run the default YouTube test without an API key:

```sh
VOD2POD_TEST_BASE_URL=http://127.0.0.1:8080 \
  python -m pytest tests/integration_media_test.py -q
```

The test requests the selected episode from the generated RSS feed, streams the complete
MP3 to a temporary file, requests the middle third with an HTTP range, decodes both files
with `fpcalc`, and compares compact Chromaprint signatures with the committed JSON fixtures.
No audio files or raw waveforms are committed.

The Twitch case randomly orders three NASA VOD candidates and retries the remaining
candidates when a VOD is unavailable or fails validation.

The API-backed YouTube and Twitch cases are implemented but opt-in. The pipeline currently
runs only the Twitch case because YouTube stream extraction is not reliable from CI runner
IPs:

```sh
VOD2POD_TEST_BASE_URL=http://127.0.0.1:8080 \
VOD2POD_TEST_ENABLE_YOUTUBE_API_KEY=1 \
  python -m pytest tests/integration_media_test.py -q

VOD2POD_TEST_BASE_URL=http://127.0.0.1:8080 \
VOD2POD_TEST_ENABLE_TWITCH=1 \
  python -m pytest tests/integration_media_test.py -q
```

