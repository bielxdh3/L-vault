# Issue #7 timeline completion design

## Intent

Complete the remaining timeline guarantees while keeping the local catalog as the source of truth. A page request should return only its page, exact duplicate media should appear once, and the event must retain timestamp provenance and access to each catalog identity in the duplicate group.

## Goals and limits

- Keep Gmail, photo, video, and imported Takeout records in the existing local database.
- Deduplicate by a valid content SHA-256, then paginate; records without a valid hash remain distinct by source identity.
- Preserve deterministic timestamp selection, source references, and detail links.
- Read only synthetic fixtures during validation.
- The current `photo_items` schema has no location column or extracted GPS metadata. Expose a location filter only when a compatible metadata column exists; do not add location extraction or schema changes here.
- Do not change underlying archive rows or add network access.

## Approaches

1. Load all rows into Python and reuse the in-memory projection. This is the smallest patch, but each page still materializes the full catalog.
2. Use a parameterized SQLite query over the existing Gmail and photo tables. Normalize candidate evidence, group duplicate hashes, apply filters, sort deterministically, and use `LIMIT`/`OFFSET` only after grouping. This avoids a schema migration and returns a bounded page, so this is the selected approach.
3. Add a persistent derived timeline index. This can reduce repeated scans further, but requires index lifecycle, migration/rebuild behavior, and invalidation. Add it only if the query approach fails the bounded-page acceptance check.

## Security and privacy

The timeline remains behind the existing authenticated local viewer. Query values are parameters; output contains archive IDs and local detail URLs, never physical archive paths or file hashes.
