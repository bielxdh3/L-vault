use std::path::Path;

use yaml_rust2::Yaml;

use crate::{runner, yaml};

const MAX_PAYLOAD_BYTES: usize = 128 * 1024;
const MAX_COPIES: usize = 20;
const MAX_DEDUCTIONS: usize = 9;
const MAX_INCOMPLETE_RUNS: usize = 10;
const MAX_GAPS: usize = 4;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ComponentScore {
    pub score: u64,
    pub max_score: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CopyEvidence {
    pub copy_id: String,
    pub failure_domain: Option<String>,
    pub media_type: Option<String>,
    pub off_device: Option<bool>,
    pub off_site: Option<bool>,
    pub evidence_source: String,
    pub freshness_status: String,
    pub freshness_timestamp: Option<String>,
    pub reachability_status: String,
    pub verification_status: String,
    pub verification_timestamp: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TopologyError {
    pub message: String,
    pub action: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ScoreDeduction {
    pub factor: String,
    pub component: String,
    pub points: u64,
    pub reason: String,
    pub action: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ResilienceData {
    pub score: u64,
    pub topology: ComponentScore,
    pub backup_evidence: ComponentScore,
    pub restore_evidence: ComponentScore,
    pub independent_copy_count: u64,
    pub copies: Vec<CopyEvidence>,
    pub topology_config_errors: Vec<TopologyError>,
    pub deductions: Vec<ScoreDeduction>,
    pub recovery: RecoveryData,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RecoveryData {
    pub healthy: bool,
    pub daily_backup: RecoverySource,
    pub full_verification: RecoverySource,
    pub replica: RecoverySource,
    pub restore_drill_source: RecoverySource,
    pub gaps: Vec<RecoveryGap>,
    pub free_bytes: u64,
    pub minimum_free_bytes: u64,
    pub low_space: bool,
    pub minimum_free_gb: f64,
    pub stale_interrupted_run_count: u64,
    pub incomplete_runs: Vec<IncompleteRun>,
    pub latest_synthetic_test: Option<SyntheticTest>,
    pub restore_drill: RestoreDrillSummary,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RecoverySource {
    pub status: String,
    pub evidence_source: String,
    pub timestamp: Option<String>,
    pub max_age_days: u64,
    pub age_days: Option<f64>,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RecoveryGap {
    pub source: String,
    pub status: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct IncompleteRun {
    pub source: String,
    pub mode: String,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub failed_count: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SyntheticTest {
    pub status: String,
    pub finished_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RestoreDrillSummary {
    pub status: String,
    pub verified_count: u64,
    pub failure_summary: Option<String>,
    pub synthetic: bool,
}

#[cfg(test)]
mod tests {
    use super::{RecoveryGap, ScoreDeduction, TopologyError, parse_resilience_payload};

    const VALID_PAYLOAD: &str = r#"{
            "schema": 2,
            "score": 33,
            "topology": {"score": 26, "max_score": 30},
            "backup_evidence": {"score": 7, "max_score": 20},
            "restore_evidence": {"score": 0, "max_score": 50},
            "independent_copy_count": 2,
            "copies": [{
                "copy_id": "vault",
                "failure_domain": "workstation-disk",
                "media_type": "internal-disk",
                "off_device": false,
                "off_site": false,
                "evidence_source": "local_vault",
                "freshness_status": "current",
                "freshness_timestamp": "2026-12-29T12:00:00+00:00",
                "reachability_status": "yes",
                "verification_status": "current",
                "verification_timestamp": "2026-12-29T12:00:00+00:00"
            }, {
                "copy_id": "archive",
                "failure_domain": "cloud-account",
                "media_type": "object-storage",
                "off_device": true,
                "off_site": true,
                "evidence_source": "unknown",
                "freshness_status": "unknown",
                "freshness_timestamp": null,
                "reachability_status": "unknown",
                "verification_status": "unknown",
                "verification_timestamp": null
            }],
            "topology_config_errors": [{
                "message": "Invalid backup topology entry.",
                "action": "Review the backup topology."
            }],
            "deductions": [{
                "factor": "restore_status",
                "component": "restore_evidence",
                "points": 25,
                "reason": "Restore-drill status is missing or unknown.",
                "action": "Run and record a restore drill with an explicit passed or failed result."
            }],
            "recovery": {
                "freshness": {
                    "healthy": false,
                    "sources": {
                        "daily_backup": {
                            "status": "current",
                            "evidence_source": "backup_runs + backup_manifests.run_id",
                            "timestamp": "2026-12-29T12:00:00+00:00",
                            "max_age_days": 30,
                            "age_days": 1.5,
                            "reason": "evidence_current"
                        },
                        "full_verification": {
                            "status": "missing",
                            "evidence_source": "backup_runs[source=vault,mode=verify_full]",
                            "timestamp": null,
                            "max_age_days": 30,
                            "age_days": null,
                            "reason": "verification_run_missing"
                        },
                        "replica": {
                            "status": "failed",
                            "evidence_source": "replica_status manifest",
                            "timestamp": null,
                            "max_age_days": 30,
                            "age_days": null,
                            "reason": "replica_manifest_failed"
                        },
                        "restore_drill": {
                            "status": "failed",
                            "evidence_source": "durable restore-drill record",
                            "timestamp": "2026-12-29T13:00:00+00:00",
                            "max_age_days": 90,
                            "age_days": null,
                            "reason": "restore_drill_failed"
                        }
                    },
                    "gaps": [
                        {"source": "full_verification", "status": "missing", "reason": "verification_run_missing"},
                        {"source": "replica", "status": "failed", "reason": "replica_manifest_failed"},
                        {"source": "restore_drill", "status": "failed", "reason": "restore_drill_failed"}
                    ]
                },
                "filesystem": {"free_bytes": 10, "minimum_free_bytes": 20, "low_space": true},
                "minimum_free_gb": 20.5,
                "stale_interrupted_run_count": 2,
                "incomplete_runs": [{
                    "source": "localvault",
                    "mode": "daily_backup",
                    "status": "failed",
                    "started_at": "2026-12-29T12:00:00+00:00",
                    "finished_at": "2026-12-29T12:05:00+00:00",
                    "failed_count": 3
                }],
                "latest_synthetic_test": {
                    "status": "ok",
                    "finished_at": "2026-12-29T12:10:00+00:00"
                },
                "restore_drill": {
                    "status": "failed",
                    "verified_count": 0,
                    "failure_summary": "Failed stage: restore (photo)",
                    "synthetic": false
                }
            }
        }"#;

    #[test]
    fn parse_resilience_payload_preserves_component_and_copy_values() {
        let result = parse_resilience_payload(VALID_PAYLOAD).expect("valid resilience payload");

        assert_eq!(result.score, 33);
        assert_eq!(result.topology.score, 26);
        assert_eq!(result.topology.max_score, 30);
        assert_eq!(result.backup_evidence.score, 7);
        assert_eq!(result.restore_evidence.max_score, 50);
        assert_eq!(result.independent_copy_count, 2);
        assert_eq!(result.copies.len(), 2);
        assert_eq!(result.copies[0].copy_id, "vault");
        assert_eq!(
            result.copies[0].failure_domain.as_deref(),
            Some("workstation-disk")
        );
        assert_eq!(result.copies[0].off_site, Some(false));
        assert_eq!(result.copies[1].copy_id, "archive");
        assert_eq!(
            result.topology_config_errors,
            vec![TopologyError {
                message: "Invalid backup topology entry.".to_owned(),
                action: "Review the backup topology.".to_owned(),
            }]
        );
        assert_eq!(
            result.deductions,
            vec![ScoreDeduction {
                factor: "restore_status".to_owned(),
                component: "restore_evidence".to_owned(),
                points: 25,
                reason: "Restore-drill status is missing or unknown.".to_owned(),
                action: "Run and record a restore drill with an explicit passed or failed result."
                    .to_owned(),
            }]
        );
        let recovery = &result.recovery;
        assert!(!recovery.healthy);
        assert_eq!(recovery.daily_backup.status, "current");
        assert_eq!(
            recovery.daily_backup.evidence_source,
            "backup_runs + backup_manifests.run_id"
        );
        assert_eq!(recovery.daily_backup.max_age_days, 30);
        assert_eq!(recovery.daily_backup.age_days, Some(1.5));
        assert_eq!(recovery.full_verification.status, "missing");
        assert_eq!(recovery.full_verification.timestamp, None);
        assert_eq!(recovery.replica.status, "failed");
        assert_eq!(recovery.restore_drill_source.status, "failed");
        assert_eq!(
            recovery.restore_drill_source.timestamp.as_deref(),
            Some("2026-12-29T13:00:00+00:00")
        );
        assert_eq!(
            recovery.gaps,
            vec![
                RecoveryGap {
                    source: "full_verification".to_owned(),
                    status: "missing".to_owned(),
                    reason: "verification_run_missing".to_owned(),
                },
                RecoveryGap {
                    source: "replica".to_owned(),
                    status: "failed".to_owned(),
                    reason: "replica_manifest_failed".to_owned(),
                },
                RecoveryGap {
                    source: "restore_drill".to_owned(),
                    status: "failed".to_owned(),
                    reason: "restore_drill_failed".to_owned(),
                },
            ]
        );
        assert_eq!(recovery.free_bytes, 10);
        assert_eq!(recovery.minimum_free_bytes, 20);
        assert!(recovery.low_space);
        assert_eq!(recovery.minimum_free_gb, 20.5);
        assert_eq!(recovery.stale_interrupted_run_count, 2);
        assert_eq!(recovery.incomplete_runs.len(), 1);
        assert_eq!(recovery.incomplete_runs[0].mode, "daily_backup");
        assert_eq!(recovery.incomplete_runs[0].failed_count, 3);
        let synthetic = recovery
            .latest_synthetic_test
            .as_ref()
            .expect("latest synthetic test");
        assert_eq!(synthetic.status, "ok");
        assert_eq!(recovery.restore_drill.status, "failed");
        assert_eq!(
            recovery.restore_drill.failure_summary.as_deref(),
            Some("Failed stage: restore (photo)")
        );
        assert!(!recovery.restore_drill.synthetic);
    }

    #[test]
    fn parse_resilience_payload_preserves_empty_topology() {
        let payload = r#"{
            "schema": 2,
            "score": 0,
            "topology": {"score": 0, "max_score": 30},
            "backup_evidence": {"score": 0, "max_score": 20},
            "restore_evidence": {"score": 0, "max_score": 50},
            "independent_copy_count": 0,
            "copies": [],
            "topology_config_errors": [],
            "deductions": [],
            "recovery": {
                "freshness": {
                    "healthy": true,
                    "sources": {
                        "daily_backup": {"status": "current", "evidence_source": "backup_runs + backup_manifests.run_id", "timestamp": "2026-12-29T12:00:00+00:00", "max_age_days": 30, "age_days": 0.5, "reason": "evidence_current"},
                        "full_verification": {"status": "current", "evidence_source": "backup_runs[source=vault,mode=verify_full]", "timestamp": "2026-12-29T12:00:00+00:00", "max_age_days": 30, "age_days": 0.5, "reason": "evidence_current"},
                        "replica": {"status": "current", "evidence_source": "replica_status manifest", "timestamp": "2026-12-29T12:00:00+00:00", "max_age_days": 30, "age_days": 0.5, "reason": "evidence_current"},
                        "restore_drill": {"status": "current", "evidence_source": "durable restore-drill record", "timestamp": "2026-12-29T12:00:00+00:00", "max_age_days": 90, "age_days": 0.5, "reason": "evidence_current"}
                    },
                    "gaps": []
                },
                "filesystem": {"free_bytes": 100, "minimum_free_bytes": 20, "low_space": false},
                "minimum_free_gb": 20,
                "stale_interrupted_run_count": 0,
                "incomplete_runs": [],
                "latest_synthetic_test": null,
                "restore_drill": {"status": "passed", "verified_count": 2, "failure_summary": null, "synthetic": false}
            }
        }"#;

        let result = parse_resilience_payload(payload).expect("valid empty topology payload");

        assert_eq!(result.score, 0);
        assert_eq!(result.topology.max_score, 30);
        assert_eq!(result.backup_evidence.max_score, 20);
        assert_eq!(result.restore_evidence.max_score, 50);
        assert_eq!(result.independent_copy_count, 0);
        assert!(result.copies.is_empty());
        assert!(result.topology_config_errors.is_empty());
        assert!(result.deductions.is_empty());
        assert!(result.recovery.healthy);
        assert!(result.recovery.gaps.is_empty());
        assert!(result.recovery.incomplete_runs.is_empty());
        assert!(result.recovery.latest_synthetic_test.is_none());
        assert_eq!(result.recovery.restore_drill.status, "passed");
        assert_eq!(result.recovery.restore_drill.verified_count, 2);
        assert_eq!(result.recovery.restore_drill.failure_summary, None);
    }

    #[test]
    fn rejects_incomplete_resilience_payload() {
        for payload in [
            "not JSON",
            r#"{"schema": 2}"#,
            r#"{"schema": 1, "score": 33}"#,
        ] {
            assert!(
                parse_resilience_payload(payload).is_err(),
                "payload unexpectedly accepted: {payload}"
            );
        }
        for (from, to) in [
            (r#""schema": 2"#, r#""schema": 1"#),
            (r#""healthy": false"#, r#""healthy": true"#),
            (r#""low_space": true"#, r#""low_space": false"#),
            (r#""free_bytes": 10"#, r#""free_bytes": null"#),
            (r#""age_days": 1.5"#, r#""age_days": -1"#),
            (r#""failed_count": 3"#, r#""failed_count": 1000001"#),
            (r#""synthetic": false"#, r#""synthetic": "false""#),
            (
                r#""sources": {"daily_backup""#,
                r#""sources": {"unexpected""#,
            ),
        ] {
            let payload = VALID_PAYLOAD.replace(from, to);
            assert!(
                parse_resilience_payload(&payload).is_err(),
                "malformed payload unexpectedly accepted: {from} -> {to}"
            );
        }
    }
}

pub(crate) fn parse_resilience_payload(_payload: &str) -> Result<ResilienceData, String> {
    let value = yaml::load_json(_payload)
        .ok_or_else(|| "A resposta da pontuação não contém JSON válido.".to_owned())?;
    if value["schema"].as_i64() != Some(2) {
        return Err("A versão da resposta da pontuação não é compatível.".to_owned());
    }

    let topology = component(&value["topology"], "topology", 30)?;
    let backup_evidence = component(&value["backup_evidence"], "backup_evidence", 20)?;
    let restore_evidence = component(&value["restore_evidence"], "restore_evidence", 50)?;
    let score = integer(&value, "score", 100)?;
    if score != topology.score + backup_evidence.score + restore_evidence.score {
        return Err("A pontuação não corresponde aos totais dos componentes.".to_owned());
    }

    let copies = value["copies"]
        .as_vec()
        .ok_or_else(|| "A resposta não contém uma lista de cópias.".to_owned())?;
    if copies.len() > MAX_COPIES {
        return Err("A resposta contém cópias demais.".to_owned());
    }
    let copies = copies
        .iter()
        .map(copy_evidence)
        .collect::<Result<Vec<_>, _>>()?;

    let independent_copy_count = integer(&value, "independent_copy_count", MAX_COPIES as u64)?;
    if independent_copy_count > copies.len() as u64 {
        return Err("A contagem de domínios independentes é inválida.".to_owned());
    }
    let topology_config_errors = value["topology_config_errors"]
        .as_vec()
        .ok_or_else(|| "A resposta não contém a lista de erros de topologia.".to_owned())?
        .iter()
        .map(topology_error)
        .collect::<Result<Vec<_>, _>>()?;
    let deductions = value["deductions"]
        .as_vec()
        .ok_or_else(|| "A resposta não contém a lista de deduções.".to_owned())?;
    if deductions.len() > MAX_DEDUCTIONS {
        return Err("A resposta contém deduções demais.".to_owned());
    }
    let deductions = deductions
        .iter()
        .map(score_deduction)
        .collect::<Result<Vec<_>, _>>()?;
    let recovery = recovery_data(&value["recovery"])?;

    Ok(ResilienceData {
        score,
        topology,
        backup_evidence,
        restore_evidence,
        independent_copy_count,
        copies,
        topology_config_errors,
        deductions,
        recovery,
    })
}

pub(crate) fn read_resilience(program: &Path, root: &Path) -> Result<ResilienceData, String> {
    let output = runner::run_capture(program, root, "dashboard-resilience", &[])
        .map_err(|_| "Não foi possível consultar a pontuação de resiliência.".to_owned())?;
    if !output.status.success() {
        return Err("Não foi possível consultar a pontuação de resiliência.".to_owned());
    }
    if output.stdout.len() > MAX_PAYLOAD_BYTES {
        return Err("A resposta da pontuação ultrapassa o limite permitido.".to_owned());
    }
    let payload = String::from_utf8(output.stdout)
        .map_err(|_| "A resposta da pontuação não está em UTF-8 válido.".to_owned())?;
    parse_resilience_payload(&payload)
}

fn component(value: &Yaml, name: &str, expected_max: u64) -> Result<ComponentScore, String> {
    let max_score = integer(value, "max_score", expected_max)?;
    if max_score != expected_max {
        return Err(format!("O limite do componente {name} é inválido."));
    }
    Ok(ComponentScore {
        score: integer(value, "score", max_score)?,
        max_score,
    })
}

fn integer(value: &Yaml, field: &str, max: u64) -> Result<u64, String> {
    value[field]
        .as_i64()
        .filter(|number| *number >= 0 && (*number as u64) <= max)
        .map(|number| number as u64)
        .ok_or_else(|| format!("O campo {field} da pontuação é inválido."))
}

fn required_text(value: &Yaml, field: &str, max: usize) -> Result<String, String> {
    value[field]
        .as_str()
        .filter(|text| !text.is_empty() && text.chars().count() <= max)
        .map(str::to_owned)
        .ok_or_else(|| format!("O campo {field} da pontuação é inválido."))
}

fn optional_text(value: &Yaml, field: &str, max: usize) -> Result<Option<String>, String> {
    match &value[field] {
        Yaml::BadValue | Yaml::Null => Ok(None),
        Yaml::String(text) if text.chars().count() <= max => Ok(Some(text.clone())),
        _ => Err(format!("O campo {field} da cópia é inválido.")),
    }
}

fn optional_bool(value: &Yaml, field: &str) -> Result<Option<bool>, String> {
    match &value[field] {
        Yaml::BadValue | Yaml::Null => Ok(None),
        Yaml::Boolean(enabled) => Ok(Some(*enabled)),
        _ => Err(format!("O campo {field} da cópia é inválido.")),
    }
}

fn copy_evidence(value: &Yaml) -> Result<CopyEvidence, String> {
    if value.as_hash().is_none() {
        return Err("A resposta contém uma cópia inválida.".to_owned());
    }
    Ok(CopyEvidence {
        copy_id: required_text(value, "copy_id", 64)?,
        failure_domain: optional_text(value, "failure_domain", 128)?,
        media_type: optional_text(value, "media_type", 64)?,
        off_device: optional_bool(value, "off_device")?,
        off_site: optional_bool(value, "off_site")?,
        evidence_source: required_text(value, "evidence_source", 32)?,
        freshness_status: required_text(value, "freshness_status", 32)?,
        freshness_timestamp: optional_text(value, "freshness_timestamp", 64)?,
        reachability_status: required_text(value, "reachability_status", 32)?,
        verification_status: required_text(value, "verification_status", 32)?,
        verification_timestamp: optional_text(value, "verification_timestamp", 64)?,
    })
}

fn topology_error(value: &Yaml) -> Result<TopologyError, String> {
    if value.as_hash().is_none() {
        return Err("A resposta contém um erro de topologia inválido.".to_owned());
    }
    Ok(TopologyError {
        message: required_text(value, "message", 512)?,
        action: required_text(value, "action", 256)?,
    })
}

fn score_deduction(value: &Yaml) -> Result<ScoreDeduction, String> {
    if value.as_hash().is_none() {
        return Err("A resposta contém uma dedução inválida.".to_owned());
    }
    let factor = required_text(value, "factor", 64)?;
    let component = required_text(value, "component", 64)?;
    let points = integer(value, "points", 100)?;
    Ok(ScoreDeduction {
        factor,
        component,
        points,
        reason: required_text(value, "reason", 512)?,
        action: required_text(value, "action", 512)?,
    })
}

fn recovery_data(value: &Yaml) -> Result<RecoveryData, String> {
    if value.as_hash().is_none() {
        return Err("A resposta não contém dados de recuperação.".to_owned());
    }
    let freshness = &value["freshness"];
    if freshness.as_hash().is_none() {
        return Err("A resposta não contém o frescor de recuperação.".to_owned());
    }
    let healthy = required_bool(freshness, "healthy")?;
    let sources = &freshness["sources"];
    if sources.as_hash().is_none() {
        return Err("A resposta não contém as fontes de recuperação.".to_owned());
    }
    let daily_backup = recovery_source(&sources["daily_backup"], "daily_backup")?;
    let full_verification = recovery_source(&sources["full_verification"], "full_verification")?;
    let replica = recovery_source(&sources["replica"], "replica")?;
    let restore_drill_source = recovery_source(&sources["restore_drill"], "restore_drill")?;
    let computed_healthy = [
        &daily_backup,
        &full_verification,
        &replica,
        &restore_drill_source,
    ]
    .iter()
    .all(|source| source.status == "current");
    if healthy != computed_healthy {
        return Err("O estado geral da recuperação é inválido.".to_owned());
    }
    let gaps = freshness["gaps"]
        .as_vec()
        .ok_or_else(|| "A resposta não contém as lacunas de recuperação.".to_owned())?;
    if gaps.len() > MAX_GAPS {
        return Err("A resposta contém lacunas demais.".to_owned());
    }
    let gaps = gaps
        .iter()
        .map(recovery_gap)
        .collect::<Result<Vec<_>, _>>()?;

    let filesystem = &value["filesystem"];
    if filesystem.as_hash().is_none() {
        return Err("A resposta não contém o espaço disponível.".to_owned());
    }
    let free_bytes = integer(filesystem, "free_bytes", i64::MAX as u64)?;
    let minimum_free_bytes = integer(filesystem, "minimum_free_bytes", i64::MAX as u64)?;
    let low_space = required_bool(filesystem, "low_space")?;
    if low_space != (free_bytes < minimum_free_bytes) {
        return Err("O estado de espaço livre é inválido.".to_owned());
    }
    let minimum_free_gb = number(value, "minimum_free_gb", 1_000_000_000.0)?;
    let stale_interrupted_run_count = integer(value, "stale_interrupted_run_count", 1_000_000)?;

    let incomplete_runs = value["incomplete_runs"]
        .as_vec()
        .ok_or_else(|| "A resposta não contém as execuções incompletas.".to_owned())?;
    if incomplete_runs.len() > MAX_INCOMPLETE_RUNS {
        return Err("A resposta contém execuções incompletas demais.".to_owned());
    }
    let incomplete_runs = incomplete_runs
        .iter()
        .map(incomplete_run)
        .collect::<Result<Vec<_>, _>>()?;

    let latest_synthetic_test = match &value["latest_synthetic_test"] {
        Yaml::Null => None,
        test @ Yaml::Hash(_) => Some(synthetic_test(test)?),
        Yaml::BadValue => {
            return Err("A resposta não contém o último teste sintético.".to_owned());
        }
        _ => return Err("O último teste sintético é inválido.".to_owned()),
    };
    let restore_drill = restore_drill_summary(&value["restore_drill"])?;

    Ok(RecoveryData {
        healthy,
        daily_backup,
        full_verification,
        replica,
        restore_drill_source,
        gaps,
        free_bytes,
        minimum_free_bytes,
        low_space,
        minimum_free_gb,
        stale_interrupted_run_count,
        incomplete_runs,
        latest_synthetic_test,
        restore_drill,
    })
}

fn recovery_source(value: &Yaml, key: &str) -> Result<RecoverySource, String> {
    if value.as_hash().is_none() {
        return Err(format!(
            "A resposta não contém a fonte de recuperação {key}."
        ));
    }
    let max_age_days = integer(value, "max_age_days", 3650)?;
    if max_age_days == 0 {
        return Err(format!(
            "A validade da fonte de recuperação {key} é inválida."
        ));
    }
    Ok(RecoverySource {
        status: required_text(value, "status", 32)?,
        evidence_source: required_text(value, "evidence_source", 128)?,
        timestamp: optional_text(value, "timestamp", 64)?,
        max_age_days,
        age_days: optional_number(value, "age_days", 1_000_000.0)?,
        reason: required_text(value, "reason", 64)?,
    })
}

fn recovery_gap(value: &Yaml) -> Result<RecoveryGap, String> {
    if value.as_hash().is_none() {
        return Err("A resposta contém uma lacuna de recuperação inválida.".to_owned());
    }
    let source = required_text(value, "source", 32)?;
    if !matches!(
        source.as_str(),
        "daily_backup" | "full_verification" | "replica" | "restore_drill"
    ) {
        return Err("A lacuna de recuperação tem uma fonte inválida.".to_owned());
    }
    Ok(RecoveryGap {
        source,
        status: required_text(value, "status", 32)?,
        reason: required_text(value, "reason", 64)?,
    })
}

fn incomplete_run(value: &Yaml) -> Result<IncompleteRun, String> {
    if value.as_hash().is_none() {
        return Err("A resposta contém uma execução incompleta inválida.".to_owned());
    }
    Ok(IncompleteRun {
        source: required_text(value, "source", 64)?,
        mode: required_text(value, "mode", 64)?,
        status: required_text(value, "status", 32)?,
        started_at: required_text(value, "started_at", 64)?,
        finished_at: optional_text(value, "finished_at", 64)?,
        failed_count: integer(value, "failed_count", 1_000_000)?,
    })
}

fn synthetic_test(value: &Yaml) -> Result<SyntheticTest, String> {
    if value.as_hash().is_none() {
        return Err("O último teste sintético é inválido.".to_owned());
    }
    Ok(SyntheticTest {
        status: required_text(value, "status", 32)?,
        finished_at: optional_text(value, "finished_at", 64)?,
    })
}

fn restore_drill_summary(value: &Yaml) -> Result<RestoreDrillSummary, String> {
    if value.as_hash().is_none() {
        return Err("A resposta não contém o resumo do teste de restauração.".to_owned());
    }
    Ok(RestoreDrillSummary {
        status: required_text(value, "status", 32)?,
        verified_count: integer(value, "verified_count", 1_000_000)?,
        failure_summary: optional_text(value, "failure_summary", 256)?,
        synthetic: required_bool(value, "synthetic")?,
    })
}

fn required_bool(value: &Yaml, field: &str) -> Result<bool, String> {
    match &value[field] {
        Yaml::Boolean(enabled) => Ok(*enabled),
        _ => Err(format!("O campo {field} da recuperação é inválido.")),
    }
}

fn number(value: &Yaml, field: &str, max: f64) -> Result<f64, String> {
    let parsed = match &value[field] {
        Yaml::Integer(number) => Some(*number as f64),
        Yaml::Real(text) => text.parse::<f64>().ok(),
        _ => None,
    };
    parsed
        .filter(|number| number.is_finite() && *number >= 0.0 && *number <= max)
        .ok_or_else(|| format!("O campo {field} da recuperação é inválido."))
}

fn optional_number(value: &Yaml, field: &str, max: f64) -> Result<Option<f64>, String> {
    match &value[field] {
        Yaml::BadValue | Yaml::Null => Ok(None),
        _ => number(value, field, max).map(Some),
    }
}
