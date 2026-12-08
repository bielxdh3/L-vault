# Issue #18 Front 1 Preview Design

## Intent

Reduce gallery transfer and decode cost by serving small, on-demand previews while preserving the existing original-file request for the modal and explicit file actions.

## Goals and boundaries

- Generate local JPEG previews for supported photos with the existing Pillow dependency, and for videos only when a local `ffmpeg` executable is available.
- Key disposable cache entries by the source's actual SHA-256, preview version, and output format; cap concurrent work and cache bytes.
- Serve previews only through an authenticated route that resolves catalog IDs and confines originals to the configured vault.
- Strip EXIF/GPS from all generated JPEGs and preserve original/sidecar bytes and timestamps.
- Keep the existing gallery filters and metadata queries untouched; Front 3 owns those changes.
- Keep the existing original URL in viewer/detail actions. Do not adopt Immich, add a service, or send media off-device.

## Approaches

1. Use existing Pillow for photos and invoke a user-installed system `ffmpeg` with fixed arguments for video frames. Missing decoders show an unavailable-preview fallback. This adds no packaged binary and keeps licensing with the user's local FFmpeg installation; video previews require that executable.
2. Bundle `imageio-ffmpeg` for video support without machine setup. Rejected at the packaging gate below.
3. Support photos only. This avoids the FFmpeg prerequisite but drops the explicitly requested video-preview path.

**Decision:** use approach 1. The current development machine has no `ffmpeg`, so video decoding can be implemented and tested with a controlled runner, but real video decoding on this machine remains unverified and the UI must degrade gracefully.

## Dependency and Windows packaging gate (2026-12-08)

The candidate was `imageio-ffmpeg==0.8.2`. Its Python wrapper is BSD-2-Clause, while its platform wheels include an FFmpeg executable; the Windows x86-64 wheel is 38.9 MB. The package's v0.8.2 binary manifest pins FFmpeg 9.0.2 to GyanD/codexffmpeg's `ffmpeg-9.0.2-essentials_build.zip`, with archive SHA-256 `60f467265b1e312373dbcd92200c2618a74850f98d3d078e94296bb3fa2047ba` and executable SHA-256 `3256173f3f8bffd7df12227c68adf68025edb1832273a9530688a7bb1ed8edec`. Gyan's build page says its Windows builds are static and GPLv3. The wrapper license by itself is acceptable, but the packaged Windows runtime would introduce a GPLv3 executable and its associated redistribution obligations into this Apache-2.0 project; the repository's setuptools packaging has no approved FFmpeg artifact or licensing path, and the task prohibits changing the project's license. Therefore the dependency is not added. The implementation only discovers a locally installed `ffmpeg` executable and makes no binary/package transfer.

Sources: [imageio-ffmpeg 0.8.2 PyPI release and Windows wheel provenance](https://pypi.org/project/imageio-ffmpeg/0.8.2/), [v0.8.2 pinned FFmpeg source manifest](https://raw.githubusercontent.com/imageio/imageio-ffmpeg/v0.8.2/tools/ffmpeg-sources.json), [imageio-ffmpeg wheel contents and build process](https://github.com/imageio/imageio-ffmpeg/blob/v0.8.2/README.md), and [Gyan FFmpeg build licensing](https://www.gyan.dev/ffmpeg/builds/).

## Design

Add a focused `previews` module. It hashes source bytes in bounded chunks, writes a versioned JPEG path under the local cache, limits work to two concurrent preview jobs, resizes to at most 480×480, rejects photo decodes above 20 million pixels, and prunes least-recently-used JPEGs to a 256 MiB cap. Photo inputs are re-encoded through Pillow without metadata. Video conversion invokes only a local `ffmpeg` executable with a fixed seek, one output frame, one codec thread, metadata mapping disabled, output scaling, and an eight-second timeout; its JPEG is re-encoded through Pillow before entering the cache. Missing/corrupt/unsupported decoders return an unavailable result.

Add `/preview/{item_id}` behind the existing authentication middleware. It loads the registered item, applies the existing vault path checks, and serves only a generated cache file; it does not mount the cache as static content. Update only the gallery image source to request that route. The modal and explicit file links continue to use `/file?path=...`. A small fallback in the existing gallery script shows text when preview loading fails.

## Verification

Disposable tests cover photo output dimensions and metadata removal, hash/version cache identity, cache bounds, missing/corrupt/unsupported media, video subprocess arguments and time limits, authenticated access, vault path isolation, grid preview wiring, retained original URLs, and original byte/hash/timestamp invariance. Report synthetic transfer/time/resource evidence separately from real media measurements. Real FFmpeg video decoding and interactive Windows/browser checks are reported unavailable if the local binary or browser fixture is unavailable.

## Verification record

- Before implementation, `tests/test_previews.py` failed during collection because `localvault.previews` did not exist. Before the route/template/script patch, the gallery regressions had 5 failures and 1 pass, with the preview endpoint absent and no fallback wiring.
- On Windows with Python 3.14.4, the focused affected suite passed: 30 tests across `test_viewer_previews.py`, `test_previews.py`, `test_viewer_file_route.py`, `test_viewer_rich.py`, and `test_media_viewer_contract.py`. After adding an additional video cache-key assertion, `test_previews.py` passed again (8 tests).
- Synthetic measurement only: a generated 4,521,224-byte JPEG produced a 55,447-byte preview (98.8% smaller); local cold generation took 69.6 ms and a cached request took 5.8 ms. This is one disposable noise-image fixture, not representative real-media performance.
- The tests confirm that source and sidecar bytes, catalog SHA-256, and modification timestamps remain unchanged, and cover auth, missing/out-of-vault paths, EXIF/GPS removal, the 20 MP image ceiling, the 256 MiB LRU cap, two concurrent decoder jobs, fixed FFmpeg arguments, and timeout/error fallback.
- No real FFmpeg executable is on this machine, so video decoding was exercised only through a controlled local test runner. Automated tests ran on Windows, but no interactive browser session was performed.
