"""End-to-end media validation against an already running vod2pod-rss instance."""

from __future__ import annotations

import json
import os
import random
import shutil
import subprocess
import xml.etree.ElementTree as ET
from dataclasses import dataclass
from pathlib import Path
from urllib.parse import parse_qs, urljoin, urlparse

import pytest
import requests


TEST_ROOT = Path(__file__).parent
FIXTURE_ROOT = TEST_ROOT / "fixtures" / "fingerprints"
DEFAULT_BASE_URL = os.environ.get("VOD2POD_TEST_BASE_URL", "")
FINGERPRINT_CHUNKS = 32


@dataclass(frozen=True)
class MediaCandidate:
    channel_url: str
    video_id: str
    fingerprint_fixture: str


@dataclass(frozen=True)
class MediaCase:
    name: str
    candidates: tuple[MediaCandidate, ...]
    enable_env: str | None


CASES = (
    MediaCase(
        name="youtube-no-api-key",
        candidates=(
            MediaCandidate(
                channel_url="https://www.youtube.com/channel/UCXssEBQ8JWH1NacVIyQXe8g",
                video_id="xCxoN2FXOdQ",
                fingerprint_fixture="youtube_no_api_key.json",
            ),
        ),
        enable_env=None,
    ),
    MediaCase(
        name="youtube-api-key",
        candidates=(
            MediaCandidate(
                channel_url="https://www.youtube.com/channel/UCXssEBQ8JWH1NacVIyQXe8g",
                video_id="xCxoN2FXOdQ",
                fingerprint_fixture="youtube_no_api_key.json",
            ),
        ),
        enable_env="VOD2POD_TEST_ENABLE_YOUTUBE_API_KEY",
    ),
    MediaCase(
        name="twitch",
        candidates=(
            MediaCandidate(
                channel_url="https://www.twitch.tv/nasa",
                video_id="2754519582",
                fingerprint_fixture="twitch_candidate_1.json",
            ),
            MediaCandidate(
                channel_url="https://www.twitch.tv/nasa",
                video_id="2528225598",
                fingerprint_fixture="twitch_candidate_2.json",
            ),
            MediaCandidate(
                channel_url="https://www.twitch.tv/nasa",
                video_id="1524305401",
                fingerprint_fixture="twitch_candidate_3.json",
            ),
        ),
        enable_env="VOD2POD_TEST_ENABLE_TWITCH",
    ),
)


@pytest.fixture(scope="session")
def base_url() -> str:
    if not DEFAULT_BASE_URL:
        pytest.skip("set VOD2POD_TEST_BASE_URL to the running app URL")

    response = requests.get(urljoin(DEFAULT_BASE_URL.rstrip("/") + "/", "health"), timeout=15)
    response.raise_for_status()
    return DEFAULT_BASE_URL.rstrip("/")


@pytest.mark.parametrize("case", CASES, ids=lambda case: case.name)
def test_transcoding_stream_and_seek(case: MediaCase, base_url: str, tmp_path: Path) -> None:
    if case.enable_env and os.environ.get(case.enable_env) != "1":
        pytest.skip(f"set {case.enable_env}=1 to enable this integration case")

    if shutil.which("fpcalc") is None:
        pytest.fail("fpcalc is required for Chromaprint validation")

    candidates = list(case.candidates)
    if len(candidates) > 1:
        random.SystemRandom().shuffle(candidates)

    failures = []
    for candidate in candidates:
        try:
            _run_media_candidate(case.name, candidate, base_url, tmp_path)
            return
        except (
            AssertionError,
            ET.ParseError,
            KeyError,
            OSError,
            UnicodeDecodeError,
            ValueError,
            requests.RequestException,
            subprocess.CalledProcessError,
        ) as error:
            failures.append(
                f"{candidate.video_id}: {type(error).__name__}: {error}"
            )

    pytest.fail(
        f"{case.name} exhausted all media candidates:\n" + "\n".join(failures)
    )


def _run_media_candidate(
    case_name: str,
    candidate: MediaCandidate,
    base_url: str,
    tmp_path: Path,
) -> None:
    reference = json.loads((FIXTURE_ROOT / candidate.fingerprint_fixture).read_text())
    feed_url = f"{base_url}/transcodize_rss"
    feed_response = requests.get(
        feed_url,
        params={"url": candidate.channel_url},
        timeout=120,
    )
    feed_response.raise_for_status()

    episode = _find_episode(feed_response.content, candidate.video_id)
    enclosure_url = episode["enclosure"]
    duration = int(episode["duration"])
    assert duration > 0, f"episode {candidate.video_id} has no usable duration"

    full_path = tmp_path / f"{case_name}-{candidate.video_id}-full.mp3"
    full_response = _download(enclosure_url, full_path)
    assert full_response.status_code == 200
    assert full_response.headers.get("accept-ranges") == "bytes"
    assert full_path.stat().st_size > 0

    full_fingerprint, full_duration = _fingerprint(full_path)
    assert abs(full_duration - reference["duration_seconds"]) <= 4
    _assert_fingerprint_similarity(
        full_fingerprint,
        reference["fingerprint"],
        f"{case_name}/{candidate.video_id} full stream",
    )

    total_bytes = int(full_response.headers["content-length"])
    range_start = total_bytes // 3
    range_end = (total_bytes * 2) // 3 - 1
    range_path = tmp_path / f"{case_name}-{candidate.video_id}-range.mp3"
    range_response = _download(
        enclosure_url,
        range_path,
        headers={"Range": f"bytes={range_start}-{range_end}"},
    )
    assert range_response.status_code == 206
    assert range_response.headers["content-range"].startswith(
        f"bytes {range_start}-{range_end}/"
    )
    assert range_path.stat().st_size > 0

    range_fingerprint, range_duration = _fingerprint(range_path)
    expected_range_duration = reference["duration_seconds"] / 3
    assert abs(range_duration - expected_range_duration) <= 4
    _assert_fingerprint_similarity(
        range_fingerprint,
        reference["range_fingerprint"],
        f"{case_name}/{candidate.video_id} range stream",
    )


def _find_episode(feed_body: bytes, video_id: str) -> dict[str, str]:
    root = ET.fromstring(feed_body)
    for item in root.iter():
        if _local_name(item.tag) != "item":
            continue

        values = {
            _local_name(child.tag): (child.text or "").strip()
            for child in item
            if child.text or child.attrib
        }
        link = values.get("link", "")
        parsed_link = urlparse(link)
        link_video_id = parse_qs(parsed_link.query).get("v", [None])[0]
        if link_video_id is None and "/videos/" in parsed_link.path:
            link_video_id = parsed_link.path.rstrip("/").rsplit("/", 1)[-1]
        if link_video_id != video_id:
            continue

        enclosure = next(
            (
                child.attrib.get("url")
                for child in item
                if _local_name(child.tag) == "enclosure"
            ),
            None,
        )
        duration = next(
            (
                child.text
                for child in item
                if _local_name(child.tag) == "duration"
            ),
            None,
        )
        if not enclosure or not duration:
            raise AssertionError(f"episode {video_id} has no enclosure or duration")
        return {
            "enclosure": enclosure,
            "duration": str(_duration_to_seconds(duration)),
        }

    raise AssertionError(f"episode {video_id} was not found in the generated feed")


def _duration_to_seconds(value: str) -> int:
    parts = [int(part) for part in value.split(":")]
    if len(parts) == 3:
        hours, minutes, seconds = parts
    elif len(parts) == 2:
        hours = 0
        minutes, seconds = parts
    else:
        raise AssertionError(f"unsupported duration: {value}")
    return hours * 3_600 + minutes * 60 + seconds


def _download(
    url: str,
    destination: Path,
    headers: dict[str, str] | None = None,
) -> requests.Response:
    with requests.get(url, headers=headers, stream=True, timeout=(30, 600)) as response:
        response.raise_for_status()
        with destination.open("wb") as output:
            for chunk in response.iter_content(chunk_size=64 * 1024):
                if chunk:
                    output.write(chunk)
        return response


def _fingerprint(path: Path) -> tuple[str, float]:
    command = [
        "fpcalc",
        "-length",
        "0",
        "-raw",
        str(path),
    ]
    result = subprocess.run(command, check=True, capture_output=True)
    fields = dict(
        line.split("=", 1)
        for line in result.stdout.decode().splitlines()
        if "=" in line
    )
    values = [int(value) for value in fields["FINGERPRINT"].split(",")]
    if not values:
        raise AssertionError(f"fpcalc produced no fingerprint for {path}")
    return _compact_fingerprint(values), float(fields["DURATION"])


def _compact_fingerprint(values: list[int]) -> str:
    chunks = []
    for index in range(FINGERPRINT_CHUNKS):
        chunk = values[
            index * len(values) // FINGERPRINT_CHUNKS :
            (index + 1) * len(values) // FINGERPRINT_CHUNKS
        ]
        bits = 0
        for bit in range(32):
            if sum((value >> bit) & 1 for value in chunk) * 2 >= len(chunk):
                bits |= 1 << bit
        chunks.append(bits.to_bytes(4, "little"))
    return b"".join(chunks).hex()


def _assert_fingerprint_similarity(
    actual: str,
    expected: str,
    label: str,
) -> None:
    actual_bytes = bytes.fromhex(actual)
    expected_bytes = bytes.fromhex(expected)
    assert len(actual_bytes) == len(expected_bytes)
    matching_bits = sum(
        8 - (actual_byte ^ expected_byte).bit_count()
        for actual_byte, expected_byte in zip(actual_bytes, expected_bytes)
    )
    similarity = matching_bits / (8 * len(actual_bytes))
    assert similarity >= 0.85, f"{label} fingerprint similarity was {similarity:.3f}"


def _local_name(tag: str) -> str:
    return tag.rsplit("}", 1)[-1]

