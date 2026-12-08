# Photo metadata contract

## Stored timestamps and provenance

`photo_items.capture_time` is the selected capture timestamp, and `capture_time_source` records `takeout_photo_taken_time`, `exif_datetime_original`, or `exif_datetime`. A numeric Takeout `photoTakenTime.timestamp` is an absolute UTC instant. EXIF `DateTimeOriginal` is kept with `OffsetTimeOriginal` when present; when the offset is absent the stored ISO timestamp remains naive. An explicit `-00:00` offset remains written as `-00:00` to preserve its unknown-offset meaning. `DateTimeDigitized` is not promoted to capture time.

`photo_items.exif_date` retains the EXIF timestamp evidence. `google_metadata_date` now contains only Takeout `photoTakenTime`; `takeout_creation_time` separately retains Takeout `creationTime`. `capture_time_conflict` is true when available capture sources disagree after comparing known-zone instants; if one source has no known zone, it is not assumed to represent the same instant as a zoned value. The Takeout creation timestamp is not treated as a capture date. `imported_at` remains the SQLite catalog insertion time. `creation_date` is kept for existing path/timeline compatibility and must not be used as the new capture source when `capture_time` is empty.

Existing rows are migrated additively. Their old date values and `imported_at` are left untouched because older `google_metadata_date` values may have represented either `photoTakenTime` or `creationTime`; the migration does not invent provenance.

## EXIF, location, and Takeout sidecars

The extractor reads EXIF capture dates, camera make/model, GPS, and dimensions without writing to the source file. It reads Takeout `geoDataExif` first, then EXIF GPS, then Takeout `geoData`. Location is stored as a local-only `latitude,longitude` pair rounded to six decimal places. There is no geocoding, map, or third-party transfer.

Sidecar association accepts conventional adjacent JSON names, an exact JSON `title`, and the asymmetric duplicate-index form `name(N).ext` with `name.ext.supplemental-metadata(N).json` (including shortened `.supp...` suffixes with the same final index). If multiple candidates match, ingest skips that sidecar and records a warning; it does not choose one by order.

## Backend filter contract

`photo_filter_options(connection)` returns distinct non-empty camera and location values present in the catalog. `query_photo_page(connection, *, camera=None, location=None, page=1, page_size=80)` applies exact, parameterized filters and returns a stable page containing item IDs and display metadata, without archive paths or hashes. It validates positive pages and page sizes from 1 to 100.

These are internal SQLite helpers, not HTTP endpoints and not authorization checks. A later gallery route must call them only after the existing viewer authentication middleware has authorized the request. The existing timeline's location filter is also shown only when a non-empty location value exists. Gallery controls and preview wiring remain for a later coordinated increment.

## Incremental media scan

`scan-media` indexes every regular file under the existing photo and video vault roots in `files`; recognized image and video extensions also receive metadata rows in `photo_items`. Each pass verifies media and associated sidecar bytes with SHA-256, so a replacement that keeps the same path, size, and mtime is still detected. The scan hashes each path once per pass and skips metadata extraction and `photo_items` writes when media and sidecar content are unchanged. `mtime_ns` records the observed media modification time, `sidecar_sha256` records the matched sidecar content, and `is_available` records whether the media path was present in the last complete scan.

Each file's catalog updates commit independently so a later scan can resume after an interrupted or unreadable file. Missing paths are marked unavailable only after both roots were traversed without errors; an incomplete scan does not infer removals. Restored files are marked available when scanned again. The scanner reads source files and sidecars without modifying their bytes or timestamps, does not follow symbolic links or junction directories, and preserves existing `files.source` and `files.original_path` provenance. `is_available` is an internal index signal; gallery projection remains in the separately coordinated viewer change.

## Validation evidence

The automated tests use generated, disposable JPEG and JSON fixtures. They check offset/no-offset timestamps, conflicting sources, duplicate and ambiguous sidecars, exact camera/location filter results, additive migration, authenticated location-filter access, and source/copy SHA-256 plus source and sidecar timestamps. A synthetic matcher microbenchmark associated 1,000 media names with 1,000 sidecars in 0.008 seconds; this measures only in-memory name matching, not ingestion or browser performance. No physical photo archive or browser performance is represented.
