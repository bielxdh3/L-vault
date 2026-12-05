# Backup resilience score policy

## Purpose and scope

The score is a deterministic, advisory summary of explicitly supplied backup topology and recovery evidence. It does not read the filesystem or database, run a backup or restore, or guarantee that data can be recovered. The evaluator requires an explicit timezone-aware `as_of`, and any supplied backup or restore timestamps must also be timezone-aware. Repeating the same inputs at the same `as_of` returns the same result.

The model reports topology, backup evidence, and restore evidence as separate components. Restore evidence carries half of the 100 points, so a strong topology cannot conceal an unknown, stale, or failed restore drill.

## Scoring policy

| Component | Factor | Points | Rule |
| --- | --- | ---: | --- |
| Topology | Independent copies | 12 | 4 points for each distinct, non-empty physical failure domain, up to three. Multiple copies in one domain count once. |
| Topology | Media diversity | 6 | 6 points for two or more known media types with no missing medium; 4 for two or more known types when any copy's medium is missing; 3 for one known type with no missing medium; otherwise 0. |
| Topology | Off-device | 6 | Awarded only when at least one copy is explicitly marked `off_device=True`. |
| Topology | Off-site | 6 | Awarded only when at least one copy is explicitly marked `off_site=True`. |
| Backup evidence | Freshness | 8 | For the number of distinct domains with a backup no older than 30 days: 0 domains = 0, 1 = 3, 2 = 5, 3 or more = 8. A future timestamp does not count as fresh. |
| Backup evidence | Reachability | 6 | 2 points per distinct domain with at least one copy explicitly marked reachable, up to three domains. |
| Backup evidence | Integrity verification | 6 | 2 points per distinct domain with at least one copy explicitly marked integrity-verified, up to three domains. |
| Restore evidence | Drill status | 25 | Awarded only for the explicit status `passed`; `failed`, missing, or unknown status earns 0. |
| Restore evidence | Drill freshness | 25 | Awarded when a drill timestamp is present, not in the future, and no older than 90 days. Status and freshness are independent factors. |

The component maxima are 30 topology points, 20 backup-evidence points, and 50 restore-evidence points. Their sum is the 0–100 advisory score. Each unmet or unknown factor returns a deduction with the points lost, a plain-language reason, and an action that can improve that factor. The earned component scores plus all deductions sum to 100.

## Evidence handling

- Failure domains must be supplied explicitly. The evaluator trims and case-folds domain labels for comparison, treats an empty label as unknown, and never infers a domain from a path.
- Media labels are compared after trimming and case-folding. Missing media is not counted as a known type.
- A missing or unknown freshness, reachability, integrity, or restore fact does not earn points. Copies without a known failure domain do not count toward independent-domain, freshness, reachability, or integrity totals.
- Evidence for freshness, reachability, and integrity is aggregated per failure domain. A domain is fresh when any copy has a backup timestamp within the 30-day window; otherwise it is stale when it has a non-future timestamp, and unknown when it has no usable timestamp. A domain is reachable or verified when any copy is explicitly `True`, is unreachable or unverified only when every copy is explicitly `False`, and is otherwise unknown. A future backup timestamp is not usable evidence.
- Deduction reasons count domains, not copies. To earn additional freshness, reachability, or integrity points, provide qualifying evidence in additional independent domains; another copy in a domain already counted does not add domain points. Reachability actions direct checks to unknown domains, and reconnection only to domains where every copy is unreachable; reconnecting a duplicate in an already reachable domain earns no points.
- The result retains the original copy facts, restore evidence, and `as_of` value; normalization is used only for scoring.

## Dashboard topology input

Declare copies in the vault config.yaml under backup_topology.copies. The dashboard reads this section and validates it before scoring. A copy requires a unique copy_id; failure_domain, media_type, off_device, and off_site are optional, so omitted facts remain unknown. failure_domain is an owner-supplied physical failure-domain label. The dashboard never derives it from a path or treats path aliases as separate copies. At most 20 declarations are accepted.

An optional evidence_source may be local_vault or replica, each at most once:

- local_vault uses the existing daily-backup timestamp and full-verification status. Reachability reflects whether the configured vault root is a directory.
- replica uses the existing replica freshness record and the verifier result tied to the current v2 manifest digest. It does not infer verification from the destination path or timestamp alone.
- A declared copy without a supported evidence source contributes only its explicit topology fields. Its freshness, reachability, and integrity remain unknown.

Invalid rows are excluded from scoring and listed with a correction action; valid rows continue to display. Duplicate evidence sources are left unknown to avoid applying one evidence record to multiple declared copies. The section is optional, preserving the existing zero-copy score for legacy configurations.

## Approach

A pass/fail checklist would be simpler but could not explain a 0–100 result. This slice uses the weighted additive model above; restore status and freshness each carry 25 points so either gap limits a fully healthy topology to at most 75 points, and both gaps limit it to at most 50.
