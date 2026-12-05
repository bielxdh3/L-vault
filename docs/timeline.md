# Life timeline

The authenticated local `/timeline` page combines archived Gmail messages with photo catalog entries. Video items use the same photo catalog with `media_type=video`; imported Takeout timestamps are read from the existing metadata fields. Each event shows the chosen timestamp value, field, source, precision, and confidence and links to its local Gmail or photo detail page.

The timeline groups media with a valid matching SHA-256 into one event before applying filters and page boundaries. It keeps the detail link for every catalog copy in an expandable list. Rows without a valid hash remain separate by catalog identity. Gmail raw message hashes are already unique in the catalog.

The database query returns only the requested page to Python and uses deterministic ordering. It still scans and ranks catalog rows inside SQLite for each filtered count and page; a persistent derived index may be needed if real archive size makes those queries slow.

The current `photo_items` schema does not store location or extracted GPS metadata, so the default timeline has no location filter. The filter appears only when a catalog version supplies a `location` column. This feature does not extract coordinates or modify source metadata.

Timeline output contains catalog identities and local detail URLs, not physical archive paths or hashes. Source rows are not modified.
