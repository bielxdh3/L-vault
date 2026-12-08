# Issue #18 Front 1 Previews Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Generate private, bounded, on-demand photo/video JPEG previews and make the gallery grid request them while original-file flows remain intact.

**Architecture:** Add a local preview/cache module and an authenticated catalog-ID route. Pillow handles photo decode and final metadata-free JPEG encoding; local FFmpeg is optional for video frames and uses fixed arguments. The existing grid keeps its original modal/detail URLs and gets a visible unavailable fallback.

**Tech Stack:** Python 3.12, FastAPI, SQLite, Pillow (already installed), optional local FFmpeg, pytest.

**Spec:** `docs/superpowers/specs/2026-12-08-issue18-front1-previews-design.md`; acceptance source: `docs/research/issue-18-media-indexing.md` and GitHub issue #18.

## Global Constraints

- Preserve originals, sidecars, SHA-256 references, timestamps, backup, restore, replicas, timeline, and existing auth/session/CSRF/path-isolation behavior.
- Do not edit metadata extraction, sidecar matching, metadata filters, or their queries.
- Do not add services, network media transfers, Immich code/stack, or a license change.
- Use disposable fixtures and compare original bytes, SHA-256, and timestamps before and after preview generation.
- Commit one coherent implementation checkpoint with exactly one `Co-authored-by: Codex <codex@openai.com>` trailer; push only the assigned branch; create one incremental draft PR against `main`, link #18, request `/orcauditor review` immediately after PR creation, and do not merge.
- Report unavailable real FFmpeg video decoding and manual Windows/browser checks accurately.

## Review Focus

- Replacing a catalog file after a cache entry exists must not return a preview for stale bytes; test the actual content hash in the key.
- A path outside the vault or a missing catalog item must not expose cache or arbitrary files; test route 403/404 behavior.
- Corrupt or unsupported media must not poison the cache or break the gallery; test 415/fallback behavior.
- Preview bytes must contain no EXIF/GPS data and originals must keep byte/hash/timestamp identity; assert both.
- Cache cleanup and parallel requests must remain inside the byte and concurrency caps; use a disposable cache and controlled runner.

---

### Task 1: Preview generation and cache

**Files:**
- Create: `src/localvault/previews.py`
- Create: `tests/test_previews.py`

**Interfaces:**
- Produce `generate_preview(source: Path, cache_root: Path, media_type: str) -> Path | None`.
- Cache key path includes `v1`, `photo-jpeg` or `video-jpeg`, and the actual lowercase SHA-256 digest.
- Shared limits: maximum dimension 480 pixels; photo decode ceiling 20,000,000 pixels; 2 concurrent jobs; 256 MiB cache; 1 MiB hash chunks; FFmpeg timeout 8 seconds and 1 thread.

- [x] Write tests for generated photo JPEG dimensions, metadata removal, content-hash identity, cache reuse, and source byte/hash/mtime invariance.
- [x] Write tests that malformed and unsupported files return `None`; video tests capture fixed FFmpeg arguments and timeout through a controlled runner, and missing FFmpeg returns `None`.
- [x] Run `pytest tests/test_previews.py -q` and confirm failures are caused by the missing module/API.
- [x] Implement only the functions and cache behavior needed by those tests, including LRU pruning to 256 MiB and atomic output replacement.
- [x] Run `pytest tests/test_previews.py -q`; confirm photo generation and failure handling pass. Record that real FFmpeg decoding is not available if it remains absent.
- [x] Commit the preview module and tests after the test output is green.

### Task 2: Authenticated route and minimal gallery wiring

**Files:**
- Modify: `src/localvault/viewer.py`
- Modify: `src/localvault/templates/fotos.html`
- Modify: `src/localvault/static/media_viewer.js`
- Modify: `src/localvault/static/styles.css`
- Create: `tests/test_viewer_previews.py`

**Interfaces:**
- Add `GET /preview/{item_id}` using the existing session middleware and catalog `photo_items` row.
- Only serve previews for registered files that pass the existing canonical vault-path check; do not expose the cache via static mounting.
- The gallery uses `/preview/{item_id}` for tile images, while `data-media-src`, `data-media-file`, details, and explicit open-file links continue using the original `/file` route.

- [x] Add tests for unauthenticated access, authenticated preview response, missing item/source, out-of-vault catalog path, grid preview URL, original viewer URL retention, and unavailable-image fallback.
- [x] Run `pytest tests/test_viewer_previews.py -q` and confirm failures before implementation.
- [x] Add the route and grid fallback without changing gallery filter or metadata-query logic.
- [x] Run `pytest tests/test_viewer_previews.py tests/test_previews.py tests/test_viewer_file_route.py tests/test_viewer_rich.py -q`; confirm all affected route, preview, and original-file checks pass.
- [x] Run a final bounded verification, inspect the diff and working tree, and confirm no shared Front 3 query/filter edits.
- [ ] Commit and push the verified work; create the draft PR through the global wrapper and request `/orcauditor review` on that PR immediately.

