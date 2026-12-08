# Issue 18 gallery and indexing evaluation

> **Historical research snapshot (2026-12-04).** This report describes L-vault `main` at `10c61d3`; the capability gaps and recommendations below apply to that historical tree, not current `main`. At this PR's base (`main` at `8e5ba36`), L-vault already has generated previews ([`previews.py`](https://github.com/bielxdh3/L-vault/blob/8e5ba3657b8d76ffc523a4f659557c50224f8490/src/localvault/previews.py)), a `/timeline` route ([`viewer.py`](https://github.com/bielxdh3/L-vault/blob/8e5ba3657b8d76ffc523a4f659557c50224f8490/src/localvault/viewer.py#L796)), and camera/location catalog fields ([`db.py`](https://github.com/bielxdh3/L-vault/blob/8e5ba3657b8d76ffc523a4f659557c50224f8490/src/localvault/db.py#L63)). See the [related Issue 18 media-indexing research](https://github.com/bielxdh3/L-vault/blob/8e5ba3657b8d76ffc523a4f659557c50224f8490/docs/research/issue-18-media-indexing.md) for its separately pinned snapshot; recheck source before using either report to plan implementation.

- Research snapshot: 2026-12-04
- Issue: [#18: evaluate Immich as a gallery and indexing reference](https://github.com/bielxdh3/L-vault/issues/18)
- Published L-vault base: `main` at `10c61d334827e4909ed23dfce6b000e2d75728b8` (verified with `git ls-remote origin refs/heads/main`).
- Immich reference snapshot: `fdb3d017847ecca2eaaed331ecfc727379eb5275` (upstream `main` examined for the earlier 2026-11-30 research snapshot).

## Recommendation

**GO** for a separately approved, incremental local gallery improvement study. Keep L-vault as the source of truth and first explore rebuildable thumbnails, date grouping, and incremental read-only indexing over its existing SQLite catalog and preserved files. **NO-GO** for adopting or deploying the full Immich stack as part of this issue, copying Immich code, enabling cloud/third-party processing, or changing backup behavior. Issue #18 authorizes research; it does not authorize implementation or deployment.

The benchmark supports investigating thumbnailing because the current page includes original media responses. It does not establish browser smoothness, perceived latency, a production capacity limit, or the benefit of a particular replacement.

## Baseline at the published L-vault base

At `10c61d3`, the existing gallery provides media-type, album, and date filters; free-text matching over filename, album, and date fields; sort options for name and file size; 80-row offset pagination; and a native modal. The template points image and video elements at the original-file route. It does not generate a dedicated thumbnail variant or implement a grouped timeline, virtual scrolling, viewer navigation, or bulk selection. Ingest verifies copied-file SHA-256, skips duplicates, recognizes a limited subset of Takeout date sidecars, and stores EXIF date and dimensions; the schema does not retain camera, GPS, or timezone fields.

These are repository-source observations, not claims of browser acceptance. The route and template are pinned below. The merge at `10c61d3` changed backup-manifest functionality and did not change the gallery source under review.

## Captured synthetic benchmark

The following values are retained from the research snapshot at L-vault `10c61d334827e4909ed23dfce6b000e2d75728b8`:

| Measurement | Captured result | Scope |
| --- | ---: | --- |
| HTML response for a page of 80 originals | 275–277 KB | Synthetic 8,000-row fixture |
| In-process route p95 | Up to 74 ms | Same synthetic benchmark; not a browser timing |
| Aggregate original-media response bodies for all 80 items | 118.5 MiB | Same fixture; originals, not thumbnail output |

**Evidence boundary:** the benchmark runner, raw output, and machine/runtime record were not preserved with this report. The figures are an unverified historical record and cannot be independently reproduced from the repository. The original notes describe an 8,000-row synthetic fixture and say no personal media or production backups were used, but that characterization cannot be independently checked without the missing artifacts. These figures do not establish a statistically characterized performance guarantee.

**Browser behavior is unmeasured.** The in-process p95 excludes browser rendering, image decode, layout/paint, JavaScript scheduling, user interaction, accessibility behavior, cache state, and end-to-end transport. The reported response-body total is not a measured browser transfer total and does not establish how many items a user actually opens. No claim is made about scrolling smoothness, time to first useful image, memory use, mobile behavior, or perceived responsiveness.

To turn this into a reproducible browser result, a future approved study should preserve the fixture generator and raw timing output, record OS/hardware/runtime and warm/cold cache conditions, and drive a named browser against disposable synthetic media. Measure navigation, first visible thumbnail, scrolling, full-size opening, decoded memory, and transferred bytes separately. Keep that work isolated from real vault paths.

## Capability comparison

| Capability | L-vault at `10c61d3` | Immich reference at `fdb3d01` | Issue 18 implication |
| --- | --- | --- | --- |
| Browse and filter | Existing single gallery with filters and 80-row offset pages | Timeline-oriented gallery with richer browsing features | Preserve L-vault's local viewer/auth model; consider a date-grouped index and efficient page/window loading |
| Preview media | Gallery uses original media URLs; no generated thumbnail variant | Separate thumbnail/media processing paths | Borrow the thumbnailing concept; keep previews rebuildable and never substitute them for verified originals |
| Metadata and dates | Existing date/filter support; limited Takeout JSON subset; date/dimensions only in the described catalog fields | Broader metadata extraction and location-oriented features | Define precedence for embedded EXIF versus sidecar/import dates, timezone handling, and incremental reindex semantics before coding |
| External files | Existing vault files and catalog are the preservation boundary | External-library mode can index files owned elsewhere in its deployment | A future design must be strictly read-only against L-vault originals and must not create a second source of truth |
| Semantic search, faces, maps | Not part of current gallery | Immich includes ML-backed search/recognition and location features | Defer; optional only after hardware, privacy, model-license, and data-retention review |
| Mobile backup | Not part of this issue's immediate scope | Immich has a mobile backup workflow | Separate future decision; synchronization is not proof of a restorable, verified backup |

The Immich comparison is a reference to features and implementation shape at the pinned commit, not a statement that every capability is suitable for this Windows/local-first application. Takeout sidecar parity and correct handling of conflicting dates/timezones remain explicit verification items rather than assumed wins for either implementation.

## Cost and license matrix

| Option | Software/license cost | Resource and operating cost | License and scope risk |
| --- | --- | --- | --- |
| Keep current L-vault gallery | No new software purchase; existing project is Apache-2.0 | Existing local process and storage; captured original-media response volume is above. No new CPU/disk estimate. | Lowest change surface; continue protecting authenticated/local file access and original hashes. |
| Add a small L-vault preview/index feature (future approval required) | No separate service or subscription assumed; new project code remains under the repository's licensing policy | Thumbnail generation CPU/time, preview disk, cache invalidation, and maintenance are unmeasured. Avoid adding a service dependency unless measurements justify it. | Use independently authored code or approved compatible dependencies; do not transplant Immich code. Review dependency licenses before adoption. |
| Run Immich separately | No upstream software fee is modeled; Immich source is AGPL-3.0 | Separate Docker Compose application and its database, cache/queue, media processing, storage, updates, backup, and operations. The actual local hardware, power, storage, and maintenance costs were not measured for this workload. | Separate product and data/control plane; do not point it at writable vault originals or imply adoption approval. Review AGPL obligations and the ML README's third-party InsightFace licensing caveat before any distribution or commercial use. |

No dollar total is claimed: there is no agreed hardware, power rate, storage growth, support plan, or deployment topology to price. The matrix compares cost drivers and licensing boundaries, not a vendor quote or legal opinion. This is not a full dependency/license inventory or an SBOM.

## Synthetic validation boundary for any follow-up

If an implementation is approved, keep fixtures temporary and generated for the test. Include synthetic JPEG/PNG/video samples, conflicting embedded and sidecar dates, timezone offsets, absent or malformed metadata, duplicate content, missing files, corrupted images, and paths with traversal-like or encoded characters. Use generated GPS/camera values only. Verify original SHA-256 values and file bytes before and after indexing, preview generation, refresh, and deletion flows.

Tests should prove that reads remain within the configured vault root, protected routes still require the existing authentication/session/CSRF controls where applicable, malformed files fail safely, metadata sent to the page is minimized, and no network/AI provider receives media or metadata. Preview files must be disposable and rebuildable from verified originals; removing a preview must not alter an original or its backup record. Do not use real personal media or production backups in synthetic tests.

## Pinned primary sources

- [Issue #18 scope and owner decision](https://github.com/bielxdh3/L-vault/issues/18) — source issue; opened 2026-11-04; issue remained open when checked for this report.
- L-vault at published base [`src/localvault/viewer.py`](https://github.com/bielxdh3/L-vault/blob/10c61d334827e4909ed23dfce6b000e2d75728b8/src/localvault/viewer.py), [`src/localvault/templates/fotos.html`](https://github.com/bielxdh3/L-vault/blob/10c61d334827e4909ed23dfce6b000e2d75728b8/src/localvault/templates/fotos.html), [`src/localvault/photos.py`](https://github.com/bielxdh3/L-vault/blob/10c61d334827e4909ed23dfce6b000e2d75728b8/src/localvault/photos.py), [`src/localvault/db.py`](https://github.com/bielxdh3/L-vault/blob/10c61d334827e4909ed23dfce6b000e2d75728b8/src/localvault/db.py), and [`LICENSE`](https://github.com/bielxdh3/L-vault/blob/10c61d334827e4909ed23dfce6b000e2d75728b8/LICENSE).
- Immich [`README.md`](https://github.com/immich-app/immich/blob/fdb3d017847ecca2eaaed331ecfc727379eb5275/README.md), [`LICENSE`](https://github.com/immich-app/immich/blob/fdb3d017847ecca2eaaed331ecfc727379eb5275/LICENSE), [thumbnail service](https://github.com/immich-app/immich/blob/fdb3d017847ecca2eaaed331ecfc727379eb5275/server/src/services/asset-media.service.ts#L265), [metadata service](https://github.com/immich-app/immich/blob/fdb3d017847ecca2eaaed331ecfc727379eb5275/server/src/services/metadata.service.ts#L43), and [machine-learning README](https://github.com/immich-app/immich/blob/fdb3d017847ecca2eaaed331ecfc727379eb5275/machine-learning/README.md#L38).
- [Immich external-library documentation](https://docs.immich.app/features/libraries/) — official documentation, live rather than commit-pinned; consulted 2026-12-04 for its operational caveats. Recheck against a chosen release before relying on it.
- [Immich requirements documentation](https://github.com/immich-app/immich/blob/main/docs/docs/install/requirements.md) — official, moving `main` reference for deployment/resource requirements; consulted 2026-12-04. It is not an immutable citation. No numeric hardware requirement from it is used as a cost estimate in this report.
- [Immich issue #30319](https://github.com/immich-app/immich/issues/30319) — upstream Google Takeout JSON handling report; an issue is evidence of a compatibility question, not proof of current behavior.

## Decision boundary

Research only. No gallery implementation, real-data inspection, backup/configuration modification, Immich deployment, merge, or issue closure was performed. Before implementation, obtain explicit scope approval, agree on metadata/date semantics and browser acceptance criteria, and perform a focused dependency/license review.
