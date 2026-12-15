# Issue #18 acceptance evidence

**Snapshot:** `main` at `2d73a9d31474669eb229c560bf499dba3c8c38e0`, verified against `origin/main` on 2026-12-14. The issue remains open; this evidence record does not edit or close it.

PRs [#91](https://github.com/bielxdh3/L-vault/pull/91), [#92](https://github.com/bielxdh3/L-vault/pull/92), [#94](https://github.com/bielxdh3/L-vault/pull/94), [#95](https://github.com/bielxdh3/L-vault/pull/95), and [#96](https://github.com/bielxdh3/L-vault/pull/96) are merged into this snapshot.

## Checklist mapping

| Issue checklist item | Current implementation | Acceptance evidence | Disposition and limits |
| --- | --- | --- | --- |
| **1. Thumbnails and performance** | [`previews.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/src/localvault/previews.py) generates on-demand JPEGs keyed by source SHA-256, format, and `v2`; dimensions, input, decoded memory, concurrency, output, and cache are bounded. [`viewer.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/src/localvault/viewer.py#L898) serves catalog-backed previews through the authenticated route, while [`fotos.html`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/src/localvault/templates/fotos.html#L64) keeps original URLs for the viewer and file actions. | [`test_previews.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/tests/test_previews.py) covers content/version cache identity, corruption, size limits, decoder fallback, and concurrency. [`test_viewer_previews.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/tests/test_viewer_previews.py) covers authentication, path rejection, metadata removal, and original/sidecar invariance. | Covered by merged #96 and current-main tests. Real FFmpeg video decoding was not tested; the video path uses a controlled runner in the automated tests. |
| **2. Gallery** | [`viewer.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/src/localvault/viewer.py#L690) reuses the existing gallery route and filters. [`media_viewer.js`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/src/localvault/static/media_viewer.js) loads adjacent pages, retains a three-page window, groups dates by available precision, and supports viewer button and arrow-key navigation. | [`test_gallery_navigation.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/tests/test_gallery_navigation.py) covers bounded stable pages, filter retention, day/month/year grouping, keyboard controls, and focus restoration. | Covered by merged #91 and #94. Browser and screen-reader interaction were not run; automated source and route checks do not establish those manual outcomes. |
| **3. Metadata** | [`photo_metadata.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/src/localvault/photo_metadata.py) separates capture, import, and Takeout creation time; preserves known EXIF offsets; reports conflicts and ambiguous sidecars; and provides camera/location filter queries. [`photos.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/src/localvault/photos.py) integrates those results into the existing SQLite catalog. | [`test_photo_metadata.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/tests/test_photo_metadata.py), [`test_photo_metadata_queries.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/tests/test_photo_metadata_queries.py), and [`test_photos_takeout.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/tests/test_photos_takeout.py) cover duplicate names, ambiguous matches, conflicting sources, timezone handling, filters, and source preservation. | Covered by merged #94 and #95. A recorded synthetic matcher check in [`photo-metadata.md`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/docs/photo-metadata.md) matched 1,000 media names to 1,000 sidecars in 0.008 s; this is in-memory matching only, not archive indexing. |
| **4. Incremental indexing** | [`photos.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/src/localvault/photos.py#L65) uses the existing SQLite catalog and SHA-256 checks for media and sidecars. Per-file commits support resumption; unavailable rows are reconciled only after a complete scan. | [`test_photos_scanner.py`](https://github.com/bielxdh3/L-vault/blob/2d73a9d31474669eb229c560bf499dba3c8c38e0/tests/test_photos_scanner.py) covers unchanged extraction skips, same-size/same-mtime replacements, sidecar changes, missing/restored files, interrupted scans, and source invariance. | Covered by merged #92 and current-main tests. No representative archive-scale indexing throughput measurement is recorded. |

## Completion checks

The issue's disposable-fixture, original/sidecar invariance, privacy, backup, restoration, and timeline criteria were checked with one focused Windows run on this snapshot:

```powershell
$env:PYTHONPATH = 'src'
$tests = @(
  'tests/test_previews.py', 'tests/test_viewer_previews.py', 'tests/test_gallery_navigation.py',
  'tests/test_photo_metadata.py', 'tests/test_photo_metadata_queries.py',
  'tests/test_photos_scanner.py', 'tests/test_photos_takeout.py', 'tests/test_restore.py',
  'tests/test_viewer_timeline.py', 'tests/test_timeline_projection.py', 'tests/test_timeline_query.py',
  'tests/test_media_viewer_contract.py', 'tests/test_viewer_file_route.py', 'tests/test_viewer_rich.py',
  'tests/test_cli_exit_codes.py::test_daily_backup_preserves_missing_photo_index_for_restore'
)
python -m pytest -q $tests
# 107 passed in 49.50s
```

The run used generated fixtures only and peaked at 84.9% host RAM. Preview-route tests confirm session authentication, vault-path checks, `private, no-store` responses, metadata-free JPEG output, and unchanged original/sidecar bytes, hashes, and timestamps. The preview cache is not mounted as a static directory. PR #94 preserves unavailable photo metadata during daily-backup cleanup; its regression test, media restore tests, and timeline tests were included. No real backup, restore, timeline, ACL, or vault data was accessed or changed.

## Synthetic preview measurement

One cold and one cached preview request were measured on this snapshot using a generated 4000 × 3000 noise JPEG with synthetic EXIF. The original was 9,321,995 bytes; the metadata-free 480 × 360 preview was 29,734 bytes (99.68% smaller). Cold generation took 93.01 ms and a cached lookup took 7.94 ms. Source bytes, SHA-256, and modification time were unchanged.

This is one local synthetic sample, not a statistically characterized result or a real-library, browser-transfer, browser-rendering, device-memory, or video-decoding measurement. No personal media, production backup, or real vault was used. Filesystem ACLs on a real vault were not inspected; the verified privacy boundary here is the existing authenticated route, path containment, and private HTTP cache policy.

This acceptance follow-up adds documentation only. The audited feature work adds no external service or dependency and does not change the project's license, original or sidecar bytes, replicas, or semantic search. PR #94's bounded daily-backup metadata-preservation change is covered above. The issue remains open under the dispatch instruction.
