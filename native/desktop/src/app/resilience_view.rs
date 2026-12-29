use eframe::egui;

use crate::resilience::ResilienceData;

#[derive(Default)]
pub(super) struct ResilienceView {
    pub(super) data: Option<ResilienceData>,
}

impl ResilienceView {
    pub(super) fn show(&mut self, _ui: &mut egui::Ui) {}
}

#[cfg(test)]
pub(super) fn fixture() -> ResilienceData {
    use crate::resilience::{ComponentScore, CopyEvidence, ScoreDeduction, TopologyError};

    ResilienceData {
        score: 33,
        topology: ComponentScore {
            score: 26,
            max_score: 30,
        },
        backup_evidence: ComponentScore {
            score: 7,
            max_score: 20,
        },
        restore_evidence: ComponentScore {
            score: 0,
            max_score: 50,
        },
        independent_copy_count: 2,
        copies: vec![
            CopyEvidence {
                copy_id: "vault".to_owned(),
                failure_domain: Some("workstation-disk".to_owned()),
                media_type: Some("internal-disk".to_owned()),
                off_device: Some(false),
                off_site: Some(false),
                evidence_source: "local_vault".to_owned(),
                freshness_status: "current".to_owned(),
                freshness_timestamp: Some("2026-12-29T12:00:00+00:00".to_owned()),
                reachability_status: "yes".to_owned(),
                verification_status: "current".to_owned(),
                verification_timestamp: Some("2026-12-29T12:00:00+00:00".to_owned()),
            },
            CopyEvidence {
                copy_id: "archive".to_owned(),
                failure_domain: Some("cloud-account".to_owned()),
                media_type: Some("object-storage".to_owned()),
                off_device: Some(true),
                off_site: Some(true),
                evidence_source: "unknown".to_owned(),
                freshness_status: "unknown".to_owned(),
                freshness_timestamp: None,
                reachability_status: "unknown".to_owned(),
                verification_status: "unknown".to_owned(),
                verification_timestamp: None,
            },
        ],
        topology_config_errors: vec![TopologyError {
            message: "Entrada inválida em backup_topology.copies[2].".to_owned(),
            action: "Revise a configuração das cópias.".to_owned(),
        }],
        deductions: vec![ScoreDeduction {
            factor: "restore_status".to_owned(),
            component: "restore_evidence".to_owned(),
            points: 25,
            reason: "O status do exercício de restauração não foi registrado.".to_owned(),
            action: "Registre o resultado de um exercício de restauração.".to_owned(),
        }],
        advisory_note: "Pontuação indicativa; não garante recuperação.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui::{self, accesskit::Role};
    use egui_kittest::{
        Harness,
        kittest::{NodeT as _, Queryable as _},
    };

    use crate::resilience::{ComponentScore, ResilienceData};

    use super::{ResilienceView, fixture};

    #[test]
    fn dashboard_resilience_exposes_score_topology_errors_and_deductions() {
        let view = ResilienceView {
            data: Some(fixture()),
        };
        let mut harness = Harness::new_ui_state(
            |ui, view: &mut ResilienceView| view.show(ui),
            view,
        );

        let heading = harness.get_by_label("Resiliência · 33/100");
        heading.click();
        harness.step();

        harness.get_by_role_and_label(Role::Label, "Topologia: 26/30");
        harness.get_by_role_and_label(Role::Label, "Backup: 7/20");
        harness.get_by_role_and_label(Role::Label, "Restauração: 0/50");
        harness.get_by_role_and_label(Role::Label, "Cópias independentes: 2");
        harness.get_by_label("vault · workstation-disk · internal-disk");
        harness.get_by_label("archive · cloud-account · object-storage");
        harness.get_by_label("Problema: Entrada inválida em backup_topology.copies[2].");
        harness.get_by_label("Ação: Revise a configuração das cópias.");
        harness.get_by_label(
            "−25 pontos: O status do exercício de restauração não foi registrado.",
        );
        harness.get_by_label("Pontuação indicativa; não garante recuperação.");

        harness.key_press(egui::Key::Enter);
        harness.step();
        assert!(harness.query_by_label("Topologia: 26/30").is_none());
        harness.key_press(egui::Key::Enter);
        harness.step();
        harness.get_by_role_and_label(Role::Label, "Topologia: 26/30");
    }

    #[test]
    fn dashboard_resilience_shows_empty_topology() {
        let view = ResilienceView {
            data: Some(ResilienceData {
                score: 0,
                topology: ComponentScore {
                    score: 0,
                    max_score: 30,
                },
                backup_evidence: ComponentScore {
                    score: 0,
                    max_score: 20,
                },
                restore_evidence: ComponentScore {
                    score: 0,
                    max_score: 50,
                },
                advisory_note: "Pontuação indicativa; não garante recuperação.".to_owned(),
                ..ResilienceData::default()
            }),
        };
        let mut harness = Harness::new_ui_state(
            |ui, view: &mut ResilienceView| view.show(ui),
            view,
        );

        harness.get_by_label("Resiliência · 0/100").click();
        harness.step();
        harness.get_by_role_and_label(Role::Label, "Topologia: 0/30");
        harness.get_by_role_and_label(Role::Label, "Backup: 0/20");
        harness.get_by_role_and_label(Role::Label, "Restauração: 0/50");
        harness.get_by_role_and_label(Role::Label, "Cópias independentes: 0");
    }
}
