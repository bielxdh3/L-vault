# Issue #18 media gallery and indexing research

Snapshot date: 2026-12-04. L-vault main at the snapshot: `50390c4cfa91e326f27bc51d2549229ee12343ec`. Immich reference: pinned main snapshot `a703878dd77033f004c065951ab13622e35190bf`. Issue #18 is open. The owner approved research, not full Immich adoption.

## Finding

A small local-first extension to L-vault fits better than adopting Immich’s server stack or copying its code. Keep L-vault as the source of truth for originals and Takeout sidecars. Build on the existing gallery and timeline, with rebuildable previews and predictable metadata provenance, only after the owner approves an implementation scope.

The current main already has a cross-media `/timeline` route with timestamp source and confidence evidence. Timeline creation is therefore not a new gap. The existing `/fotos` gallery filters media and pages 80 rows with offset pagination. Its entries load original media; the synthetic route probe requested file URLs and checked response lengths against declared `file_size`.

## Current L-vault behavior

- Takeout ingest hashes source media with SHA-256, skips known media, copies originals and adjacent JSON, and verifies copied bytes. Sidecar discovery handles conventional adjacent JSON names; it does not resolve every asymmetric duplicate-index naming pattern produced by Takeout.
- Photo metadata stores `creation_date`, `exif_date`, and `google_metadata_date`. The current schema has no camera, GPS, or timezone columns. The date parser reads `photoTakenTime`, then `creationTime`, then EXIF date, then file modification time; these fields have different meanings and should retain their source.
- The new timeline uses these date fields as evidence with source labels and confidence. The photo schema has no timezone column, so a naive EXIF value has no recorded source timezone.

## Immich reference and limits

Immich’s external-library scanner compares sorted filesystem paths and modification times, classifying imports, offline assets, online returns, and refreshes. Its filesystem watcher is documented as experimental and unreliable for some network drives, so periodic scans remain important. A modification-time comparison alone can miss a replacement that preserves both path and mtime.

Immich supports read-only external-library mounts. Its documentation says deleted assets are moved to trash on rescan, while moved assets can be treated as new and lose metadata stored only in Immich. These behaviors reinforce keeping L-vault’s preserved originals and sidecars authoritative.

Immich is AGPL-3.0; L-vault is Apache-2.0. Do not copy Immich code or models without a separate license review. Immich’s InsightFace note also limits third-party redistribution and commercial use of those models. This is a technical research summary, not legal advice.

## Synthetic gallery route benchmark

The available run used L-vault source at `10c61d334827e4909ed23dfce6b000e2d75728b8`. The copied `source/src` tree matches all 62 Python, template, and static files at that commit. Since then, the relevant gallery template and photo schema are unchanged; main added the timeline and the separately merged scanner dry-run fix in PR #44.

The benchmark used FastAPI `TestClient` in-process, three warmups, and 25 timed requests per page. It did not run a browser or measure network, gzip, layout, indexing, thumbnail generation, CPU, RAM, or disk throughput.

| Catalog rows | Physical files | Page 1 route median / p95 | Page 2 route median / p95 |
| ---: | ---: | ---: | ---: |
| 80 | 80 | 28.726 / 34.455 ms | 8.291 / 9.977 ms |
| 800 | 160 | 27.389 / 39.274 ms | 26.902 / 32.402 ms |
| 8,000 | 160 | 40.541 / 74.007 ms | 48.415 / 64.608 ms |

For the 8,000-row case, requesting the first page’s 80 originals sequentially returned 124,256,256 bytes; each response length matched its declared file size. The requests took 1,727.314 ms total, with a per-file route median of 13.54 ms. The 8,000-row case had only 160 physical files, so this result is not an 8,000-file library benchmark. The recorded `run3.log` JSON matches `bench-results.json`; this audit did not rerun the scripts because they write into the existing generated vault directories.

Treat these numbers as a synthetic in-process route baseline, not an end-to-end performance result. A real performance decision still needs browser and device measurements, physical-library sizes, and CPU, memory, disk, and preview-generation data.

## Bounded follow-up direction

1. Improve the existing gallery with rebuildable thumbnails keyed to verified original content; never modify originals to create previews.
2. Extend incremental scanning with deterministic path and metadata changes plus explicit offline state. Do not rely on a watcher or mtime alone.
3. Preserve date source and timezone separately. Pair Takeout sidecars deterministically and report ambiguity instead of guessing; retain sidecars unchanged.
4. Keep GPS, maps, face recognition, and semantic search separate opt-in work with local privacy, hardware, and license review.
5. Use disposable generated fixtures for conflicting dates, duplicate sidecar names, unchanged/changed/missing/restored files, same-size/same-mtime replacements, and original hash/timestamp invariance.

The earlier `scan_existing_media` dry-run finding is excluded here because PR #44 separately fixed it and merged to main as `32a89e9554b87843c2177d3f7844ceb9554e01e1`.

## Pinned sources

- L-vault gallery and current timeline: [viewer.py](https://github.com/bielxdh3/L-vault/blob/50390c4cfa91e326f27bc51d2549229ee12343ec/src/localvault/viewer.py#L601)
- L-vault photo ingest and metadata: [photos.py](https://github.com/bielxdh3/L-vault/blob/50390c4cfa91e326f27bc51d2549229ee12343ec/src/localvault/photos.py#L21)
- L-vault photo schema: [db.py](https://github.com/bielxdh3/L-vault/blob/50390c4cfa91e326f27bc51d2549229ee12343ec/src/localvault/db.py#L57)
- Immich scan diff: [library.service.ts](https://github.com/immich-app/immich/blob/a703878dd77033f004c065951ab13622e35190bf/server/src/services/library.service.ts)
- Immich external-library behavior: [libraries.md](https://github.com/immich-app/immich/blob/a703878dd77033f004c065951ab13622e35190bf/docs/docs/features/libraries.md)
- Immich EXIF date priority: [metadata.service.ts](https://github.com/immich-app/immich/blob/a703878dd77033f004c065951ab13622e35190bf/server/src/services/metadata.service.ts)
- Takeout duplicate-index sidecar report: [Immich issue #30319](https://github.com/immich-app/immich/issues/30319) (closed as not planned; this is one reported naming case, not proof that all Takeout JSON is unsupported)
- License texts: [L-vault Apache-2.0](https://github.com/bielxdh3/L-vault/blob/50390c4cfa91e326f27bc51d2549229ee12343ec/LICENSE), [Immich AGPL-3.0](https://github.com/immich-app/immich/blob/a703878dd77033f004c065951ab13622e35190bf/LICENSE)
- [Immich InsightFace use restriction](https://github.com/immich-app/immich/blob/a703878dd77033f004c065951ab13622e35190bf/machine-learning/README.md)
