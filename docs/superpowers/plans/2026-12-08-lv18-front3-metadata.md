# L-vault #18 front 3 metadata implementation plan

> **For agentic workers:** Implement this plan in the assigned front 3 worktree. Do not edit `viewer.py`, `fotos.html`, `media_viewer.js`, or `styles.css` in this increment.

**Goal:** Preserve Takeout and EXIF metadata with explicit capture/import provenance, safe timezone handling, deterministic sidecar association, and reusable camera/location filter queries.

**Architecture:** Put metadata parsing and photo query contracts in a focused `photo_metadata.py` module. Persist extracted fields through `photos.py` and additive `db.py` migrations; keep existing auth middleware as the access boundary and add no HTTP route or gallery UI in this increment.

**Tech Stack:** Python 3.12, SQLite, Pillow, pytest, FastAPI test client.

**Spec:** Issue #18 checklist and `docs/research/issue-18-media-indexing.md`; coordinator approved backend-only scope and assigned `db.py` migration ownership.

## Global Constraints

- Preserve originals, sidecars, their hashes, and timestamps; metadata extraction is read-only.
- Store source capture and Takeout creation times separately from database `imported_at`.
- Preserve a known timezone offset; leave a missing offset absent.
- Do not guess ambiguous sidecar associations or conflicting source values.
- Keep location local and authenticated, with no geocoding or maps.
- Keep front 1's preview and rendering files untouched; no changes to search, backup, restore, replicas, or auth/session/CSRF behavior.

## Review Focus

- Asymmetric Takeout duplicate indices pair only to the matching sidecar.
- Multiple equally plausible sidecars produce an ambiguity result rather than a guess.
- Conflicting Takeout and EXIF dates retain both evidence values and a source for the selected capture time.
- EXIF offsets survive while offset-free EXIF remains naive.
- Legacy photo rows retain values and `imported_at` through additive schema migration.
- Camera/location filters expose only available catalog values and remain behind the existing authenticated viewer boundary.

---

### Task 1: Pin metadata and query contracts with tests

**Files:**
- Create: `tests/test_photo_metadata.py`
- Create: `tests/test_photo_metadata_queries.py`
- Modify: `tests/test_photo_migration.py`
- Modify: `tests/test_viewer_timeline.py`
- Modify: `tests/test_photos_takeout.py`

**Interfaces:** Test the planned `match_takeout_sidecar`, `extract_photo_metadata`, `photo_filter_options`, and `query_photo_page` contracts against real disposable files and SQLite fixtures.

- [x] Write tests and run them once to confirm expected missing behavior.

### Task 2: Implement extraction, migration, ingestion, and filter contracts

**Files:**
- Create: `src/localvault/photo_metadata.py`
- Modify: `src/localvault/db.py`
- Modify: `src/localvault/photos.py`
- Modify: `src/localvault/timeline_query.py` only to show location filtering when values exist.

- [x] Add additive metadata columns and preserve existing rows.
- [x] Extract EXIF/Takeout capture, creation, camera, and location evidence without mutating source files.
- [x] Match supported duplicate-index sidecars deterministically and report ambiguity.
- [x] Add parameterized camera/location query helpers with bounded pagination and data-derived filter options.
- [x] Run focused tests after each red-green change.

### Task 3: Document the integration contract and verify

**Files:**
- Create: `docs/photo-metadata.md`

- [x] Document provenance fields, filter helper contracts, auth requirements, and later gallery integration points.
- [x] Run focused metadata/migration/filter/access/integrity checks plus the broader Python suite once for this persistence and ingest change.
- [x] Review the final diff and report unavailable physical Windows/browser checks.
