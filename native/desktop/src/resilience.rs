use std::path::Path;

use yaml_rust2::Yaml;

use crate::{runner, yaml};

const MAX_PAYLOAD_BYTES: usize = 128 * 1024;
const MAX_COPIES: usize = 20;
const MAX_DEDUCTIONS: usize = 9;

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

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ResilienceData {
    pub score: u64,
    pub topology: ComponentScore,
    pub backup_evidence: ComponentScore,
    pub restore_evidence: ComponentScore,
    pub independent_copy_count: u64,
    pub copies: Vec<CopyEvidence>,
    pub topology_config_errors: Vec<TopologyError>,
    pub deductions: Vec<ScoreDeduction>,
}

#[cfg(test)]
mod tests {
    use super::{ScoreDeduction, TopologyError, parse_resilience_payload};

    #[test]
    fn parse_resilience_payload_preserves_component_and_copy_values() {
        let payload = r#"{
            "schema": 1,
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
            }]
        }"#;

        let result = parse_resilience_payload(payload).expect("valid resilience payload");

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
    }

    #[test]
    fn parse_resilience_payload_preserves_empty_topology() {
        let payload = r#"{
            "schema": 1,
            "score": 0,
            "topology": {"score": 0, "max_score": 30},
            "backup_evidence": {"score": 0, "max_score": 20},
            "restore_evidence": {"score": 0, "max_score": 50},
            "independent_copy_count": 0,
            "copies": [],
            "topology_config_errors": [],
            "deductions": []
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
    }
}

pub(crate) fn parse_resilience_payload(_payload: &str) -> Result<ResilienceData, String> {
    let value = yaml::load_json(_payload)
        .ok_or_else(|| "A resposta da pontuação não contém JSON válido.".to_owned())?;
    if value["schema"].as_i64() != Some(1) {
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

    Ok(ResilienceData {
        score,
        topology,
        backup_evidence,
        restore_evidence,
        independent_copy_count,
        copies,
        topology_config_errors,
        deductions,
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
