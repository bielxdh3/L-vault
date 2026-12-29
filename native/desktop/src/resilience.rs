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
    pub advisory_note: String,
}

#[cfg(test)]
mod tests {
    use super::parse_resilience_payload;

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
            }],
            "topology_config_errors": [],
            "deductions": [{
                "factor": "restore_status",
                "component": "restore_evidence",
                "points": 25,
                "reason": "Restore-drill status is missing or unknown.",
                "action": "Run and record a restore drill with an explicit passed or failed result."
            }],
            "advisory_note": "Advisory score only; it does not guarantee recoverability."
        }"#;

        let result = parse_resilience_payload(payload).expect("valid resilience payload");

        assert_eq!(result.score, 33);
        assert_eq!(result.topology.score, 26);
        assert_eq!(result.topology.max_score, 30);
        assert_eq!(result.backup_evidence.score, 7);
        assert_eq!(result.restore_evidence.max_score, 50);
        assert_eq!(result.independent_copy_count, 2);
        assert_eq!(result.copies.len(), 1);
        assert_eq!(result.copies[0].copy_id, "vault");
        assert_eq!(
            result.copies[0].failure_domain.as_deref(),
            Some("workstation-disk")
        );
        assert_eq!(result.copies[0].off_site, Some(false));
        assert_eq!(result.deductions[0].factor, "restore_status");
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
            "deductions": [],
            "advisory_note": "Advisory score only; it does not guarantee recoverability."
        }"#;

        let result = parse_resilience_payload(payload).expect("valid empty topology payload");

        assert_eq!(result.score, 0);
        assert_eq!(result.topology.max_score, 30);
        assert_eq!(result.backup_evidence.max_score, 20);
        assert_eq!(result.restore_evidence.max_score, 50);
        assert_eq!(result.independent_copy_count, 0);
        assert!(result.copies.is_empty());
        assert!(result.deductions.is_empty());
        assert_eq!(
            result.advisory_note,
            "Advisory score only; it does not guarantee recoverability."
        );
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
    Ok(ResilienceData::default())
}
