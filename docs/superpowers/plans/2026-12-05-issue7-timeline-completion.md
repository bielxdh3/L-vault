# Issue #7 timeline completion implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Deduplicate identical catalog media and return bounded, deterministic timeline pages while preserving source links and timestamp provenance.

**Architecture:** Add a read-only SQLite query layer that normalizes rows through the existing timestamp rules, groups by source/media/content hash before filtering and paging, then returns only the requested page plus the total. Keep the pure projection for general normalized inputs and use the existing authenticated viewer for rendering.

**Tech Stack:** Python, SQLite, FastAPI, Jinja templates, pytest.

**Spec:** `docs/superpowers/specs/2026-12-05-issue7-timeline-completion-design.md`

## Global Constraints

- Use only the local database and synthetic fixtures; never access a live vault.
- Preserve source-level identities, source links, and selected timestamp field/source/confidence.
- Deduplicate only records with a valid source/media/content hash; records without one stay distinct.
- Apply deduplication before filters and `LIMIT`/`OFFSET`.
- Do not mutate source rows or introduce a migration or dependency.
- Location filtering is conditional because the current photo schema has no location field.
- Commit and push this work to its own branch; open a draft PR against `main`; do not merge, release, or deploy.

## Review Focus

- Equal hashes with different timestamps select a deterministic best-provenance representative and retain every detail link.
- Missing hashes do not collapse distinct source identities.
- Date-only, timezone-aware, malformed, and missing timestamps keep existing semantics.
- An empty Gmail or photo source does not prevent the other source from rendering.
- A request for one page returns no more than that page's rows, including when the catalog contains many records.
- Location controls are absent without metadata and work only when an optional location column exists.

---

### Task 1: Bounded timeline query and duplicate links

**Files:**
- Create: `src/localvault/timeline_query.py`
- Modify: `src/localvault/viewer.py`
- Modify: `src/localvault/templates/timeline.html`
- Create: `tests/test_timeline_query.py`
- Modify: `tests/test_viewer_timeline.py`
- Create: `docs/timeline.md`

**Interfaces:**
- `query_timeline_page(connection, *, source, media_type, date_from, date_to, entity, location, page, page_size) -> TimelinePage` returns at most `page_size` projected dictionaries and the filtered total.
- The viewer supplies the authenticated connection and validated filters; the query returns local detail URLs, timestamp provenance, and duplicate links without physical paths or hashes.

- [x] **Step 1: Write failing synthetic tests** for same-hash media grouping before page boundaries, retained detail links/provenance, missing-hash identity preservation, 1,000-row bounded pages, source partial availability, and conditional location behavior.
- [x] **Step 2: Run the focused timeline tests** and confirm the new behavior fails against the current full-table in-memory route.
- [x] **Step 3: Implement the read-only SQLite query** with deterministic ranking, duplicate grouping, filtering, ordering, total count, and final `LIMIT`/`OFFSET`; keep candidate paths and hashes internal.
- [x] **Step 4: Route `/timeline` through the query** and render duplicate links in an accessible disclosure; show the location control only when the schema provides location metadata.
- [x] **Step 5: Document the source coverage and absent location metadata** in `docs/timeline.md`.
- [x] **Step 6: Run focused synthetic tests, the full test suite, formatting/diff checks, and a bounded publication review; commit the coherent change.**
