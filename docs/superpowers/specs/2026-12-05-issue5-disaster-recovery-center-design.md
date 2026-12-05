# Issue #5 Disaster Recovery Center design

## Intent

Complete the existing LocalVault dashboard as the local Disaster Recovery Center. It should answer whether backups are recent, intact, replicated, and actually recoverable while keeping missing evidence visible as a gap.

## Goals

- Show separate freshness facts for the full daily backup (Gmail, photos, and Google Takeout), full integrity verification, replica, and restore drill.
- Show available capacity and incomplete or failed backup runs so the owner can see operational issues.
- Keep the default view compact and put evidence sources, timestamps, reasons, score deductions, and run details on demand.
- Link to the existing backup, health, replica, and restore planning surfaces from the recovery overview.
- Keep the dashboard local and read-only on GET; destructive recovery continues through existing plan and explicit execution boundaries.

## Non-goals

- Add a new route, database schema, external control plane, recovery executor, or dependency.
- Claim a successful real restore when only a synthetic test exists or no durable restore-drill record exists.
- Infer physical failure domains or copy locations from paths or filenames.

## Approaches

1. Extend the root dashboard. This reuses the existing resilience score, health freshness projection, replica verifier, navigation, and safe action pages; it keeps one compact operational surface. **Chosen** by the coordinator on 2026-12-05 because the existing dashboard already shows the score and the issue asks for one exception-driven surface.
2. Add a dedicated `/recovery` page. It offers a named center but creates a new route and navigation surface while duplicating existing dashboard information.

## Data and behavior

- Consume `health_snapshot(p).metrics.recovery_freshness` as the source of daily Gmail/Takeout backup, verification, replica, and restore status, source, timestamp, age, and gaps.
- Consume filesystem free-space metrics and backup-run summaries from existing health and `backup_runs` data.
- Continue to use `evaluate_backup_score`; leave copy topology unknown when no explicit failure-domain metadata exists.
- Display a recent synthetic recovery test separately from durable restore evidence. The freshness contract must continue to mark synthetic-only evidence unknown.
- Use text as well as color for status. Preserve all existing navigation and POST action boundaries.

## Acceptance

- The dashboard presents the four recovery sources independently, with explicit status, evidence source, and recorded timestamp (or an explicit not-recorded value).
- Unknown, stale, failed, or incomplete evidence never appears healthy.
- Low-space and incomplete-run conditions are visible in the compact summary; details are available on demand.
- A synthetic test is labeled synthetic and does not count as a real restore drill.
- Links to `/backups`, `/control`, `/replica`, and `/restore` are present in the recovery overview.
- Existing navigation remains intact, and GET requests do not start recovery or backup work.
