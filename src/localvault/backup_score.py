from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime, timedelta
from typing import Sequence


FRESH_BACKUP_DAYS = 30
FRESH_RESTORE_DRILL_DAYS = 90


@dataclass(frozen=True)
class BackupCopy:
    copy_id: str
    failure_domain: str | None = None
    media_type: str | None = None
    off_device: bool | None = None
    off_site: bool | None = None
    last_backup_at: datetime | None = None
    reachable: bool | None = None
    integrity_verified: bool | None = None


@dataclass(frozen=True)
class RestoreEvidence:
    status: str | None = None
    last_drill_at: datetime | None = None


@dataclass(frozen=True)
class ScoreComponent:
    score: int
    max_score: int


@dataclass(frozen=True)
class ScoreDeduction:
    factor: str
    component: str
    points: int
    reason: str
    action: str


@dataclass(frozen=True)
class BackupScoreResult:
    score: int
    topology: ScoreComponent
    backup_evidence: ScoreComponent
    restore_evidence: ScoreComponent
    independent_copy_count: int
    deductions: tuple[ScoreDeduction, ...]
    copies: tuple[BackupCopy, ...]
    restore: RestoreEvidence | None
    as_of: datetime
    advisory_note: str = "Advisory score only; it does not guarantee recoverability."


def evaluate_backup_score(
    copies: Sequence[BackupCopy],
    restore: RestoreEvidence | None = None,
    *,
    as_of: datetime,
) -> BackupScoreResult:
    raw_copies = tuple(copies)
    _require_timezone_aware(as_of, "as_of")
    for copy in raw_copies:
        if copy.last_backup_at is not None:
            _require_timezone_aware(copy.last_backup_at, "backup timestamp")
    if restore is not None and restore.last_drill_at is not None:
        _require_timezone_aware(restore.last_drill_at, "restore-drill timestamp")

    domains = _group_by_failure_domain(raw_copies)
    independent_copy_count = len(domains)
    deductions: list[ScoreDeduction] = []

    independent_points = min(independent_copy_count, 3) * 4
    if independent_points < 12:
        deductions.append(
            ScoreDeduction(
                "independent_copies",
                "topology",
                12 - independent_points,
                f"Only {independent_copy_count} independent failure domain(s) are identified; copies sharing a domain count once.",
                "Add or identify copies in separate physical failure domains until three are represented.",
            )
        )

    media_types = {
        copy.media_type.strip().casefold()
        for copy in raw_copies
        if copy.media_type and copy.media_type.strip()
    }
    missing_media = sum(not copy.media_type or not copy.media_type.strip() for copy in raw_copies)
    if len(media_types) >= 2 and not missing_media:
        media_points = 6
    elif len(media_types) >= 2:
        media_points = 4
    elif len(media_types) == 1 and not missing_media:
        media_points = 3
    else:
        media_points = 0
    if media_points < 6:
        if len(media_types) >= 2:
            reason = f"At least two media types are identified, but {missing_media} copy/copies have a missing media type."
        elif missing_media:
            reason = f"Only {len(media_types)} distinct media type(s) are identified, and {missing_media} copy/copies have a missing media type."
        else:
            reason = f"Only {len(media_types)} distinct media type(s) are identified; two are needed for diversity."
        deductions.append(ScoreDeduction(
            "media_diversity", "topology", 6 - media_points, reason,
            "Record each copy's medium and maintain copies on at least two different media types.",
        ))

    off_device_points = _configured_location_points(raw_copies, "off_device")
    if off_device_points < 6:
        deductions.append(_location_deduction(raw_copies, "off_device", "off-device"))
    off_site_points = _configured_location_points(raw_copies, "off_site")
    if off_site_points < 6:
        deductions.append(_location_deduction(raw_copies, "off_site", "off-site"))

    topology = ScoreComponent(independent_points + media_points + off_device_points + off_site_points, 30)

    fresh_domains = sum(_domain_state(group, "last_backup_at", as_of, FRESH_BACKUP_DAYS) == "fresh" for group in domains.values())
    freshness_points = (0, 3, 5, 8)[min(fresh_domains, 3)]
    if freshness_points < 8:
        stale_domains = sum(_domain_state(group, "last_backup_at", as_of, FRESH_BACKUP_DAYS) == "stale" for group in domains.values())
        unknown_domains = independent_copy_count - fresh_domains - stale_domains
        deductions.append(ScoreDeduction(
            "freshness", "backup_evidence", 8 - freshness_points,
            f"Only {fresh_domains} of 3 target independent domains have a backup within {FRESH_BACKUP_DAYS} days; {stale_domains} are stale and {unknown_domains} are unknown.",
            f"Run and record a successful backup within {FRESH_BACKUP_DAYS} days for three independent domains.",
        ))

    reachable_domains = sum(_domain_state(group, "reachable") == "yes" for group in domains.values())
    reachability_points = min(reachable_domains, 3) * 2
    if reachability_points < 6:
        unreachable_domains = sum(_domain_state(group, "reachable") == "no" for group in domains.values())
        unknown_domains = independent_copy_count - reachable_domains - unreachable_domains
        reachability_actions = []
        if unreachable_domains:
            reachability_actions.append(
                f"Reconnect and verify a copy in each of {unreachable_domains} unreachable independent failure domain(s)."
            )
        if unknown_domains:
            reachability_actions.append(
                f"Record a successful reachability check in each of {unknown_domains} unknown independent failure domain(s)."
            )
        if independent_copy_count < 3:
            reachability_actions.append(
                f"Add or identify {3 - independent_copy_count} more independent failure domain(s) with reachable copies."
            )
        deductions.append(ScoreDeduction(
            "reachability", "backup_evidence", 6 - reachability_points,
            f"Only {reachable_domains} of 3 target independent domains are reachable; {unreachable_domains} are unreachable and {unknown_domains} are unknown.",
            " ".join(reachability_actions),
        ))

    verified_domains = sum(_domain_state(group, "integrity_verified") == "yes" for group in domains.values())
    integrity_points = min(verified_domains, 3) * 2
    if integrity_points < 6:
        unverified_domains = sum(_domain_state(group, "integrity_verified") == "no" for group in domains.values())
        unknown_domains = independent_copy_count - verified_domains - unverified_domains
        deductions.append(ScoreDeduction(
            "integrity_verification", "backup_evidence", 6 - integrity_points,
            f"Only {verified_domains} of 3 target independent domains have a verified copy; {unverified_domains} are unverified and {unknown_domains} are unknown.",
            "Run and record an integrity verification for a copy in each of three independent domains.",
        ))

    backup_evidence = ScoreComponent(freshness_points + reachability_points + integrity_points, 20)

    restore_status_points = _restore_status_points(restore)
    if restore_status_points < 25:
        if restore is not None and restore.status == "failed":
            status_reason = "The recorded restore-drill status is failed."
            status_action = "Investigate the failed restore drill, correct the cause, and record a successful drill."
        else:
            status_reason = "Restore-drill status is missing or unknown."
            status_action = "Run and record a restore drill with an explicit passed or failed result."
        deductions.append(ScoreDeduction(
            "restore_status", "restore_evidence", 25, status_reason, status_action,
        ))

    restore_freshness_points, restore_freshness_reason = _restore_freshness(restore, as_of)
    if restore_freshness_points < 25:
        deductions.append(ScoreDeduction(
            "restore_freshness", "restore_evidence", 25, restore_freshness_reason,
            "Run a new restore drill and record its completion time.",
        ))
    restore_evidence = ScoreComponent(restore_status_points + restore_freshness_points, 50)
    score = topology.score + backup_evidence.score + restore_evidence.score

    return BackupScoreResult(
        score=score,
        topology=topology,
        backup_evidence=backup_evidence,
        restore_evidence=restore_evidence,
        independent_copy_count=independent_copy_count,
        deductions=tuple(deductions),
        copies=raw_copies,
        restore=restore,
        as_of=as_of,
    )


def _group_by_failure_domain(copies: tuple[BackupCopy, ...]) -> dict[str, list[BackupCopy]]:
    domains: dict[str, list[BackupCopy]] = {}
    for copy in copies:
        if copy.failure_domain and copy.failure_domain.strip():
            key = copy.failure_domain.strip().casefold()
            domains.setdefault(key, []).append(copy)
    return domains


def _require_timezone_aware(value: datetime, label: str) -> None:
    if value.tzinfo is None or value.utcoffset() is None:
        raise ValueError(f"{label} must be timezone-aware")


def _domain_state(
    copies: list[BackupCopy],
    attribute: str,
    as_of: datetime | None = None,
    fresh_days: int | None = None,
) -> str:
    values = [getattr(copy, attribute) for copy in copies]
    if attribute == "last_backup_at":
        known = [value for value in values if isinstance(value, datetime) and value <= as_of]
        if any(as_of - value <= timedelta(days=fresh_days) for value in known):
            return "fresh"
        return "stale" if known else "unknown"
    if any(value is True for value in values):
        return "yes"
    if all(value is False for value in values):
        return "no"
    return "unknown"


def _configured_location_points(copies: tuple[BackupCopy, ...], attribute: str) -> int:
    return 6 if any(getattr(copy, attribute) is True for copy in copies) else 0


def _location_deduction(copies: tuple[BackupCopy, ...], attribute: str, label: str) -> ScoreDeduction:
    if not copies or any(getattr(copy, attribute) is None for copy in copies):
        reason = f"No {label} copy is confirmed; the configuration evidence is missing or unknown."
    else:
        reason = f"No copy is configured as {label}."
    return ScoreDeduction(
        attribute, "topology", 6, reason,
        f"Configure and record at least one {label} copy.",
    )


def _restore_status_points(restore: RestoreEvidence | None) -> int:
    return 25 if restore is not None and restore.status == "passed" else 0


def _restore_freshness(restore: RestoreEvidence | None, as_of: datetime) -> tuple[int, str]:
    if restore is None or restore.last_drill_at is None:
        return 0, "Restore-drill freshness is unknown because no completion timestamp is recorded."
    if restore.last_drill_at > as_of:
        return 0, "Restore-drill timestamp is later than as_of and cannot establish freshness."
    if as_of - restore.last_drill_at > timedelta(days=FRESH_RESTORE_DRILL_DAYS):
        return 0, f"The latest restore drill is older than {FRESH_RESTORE_DRILL_DAYS} days."
    return 25, ""
