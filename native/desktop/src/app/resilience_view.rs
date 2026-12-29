use std::path::PathBuf;

use eframe::egui;

use super::{Reader, announced};
use crate::dashboard::DashboardError;
use crate::resilience::{ResilienceData, read_resilience};

pub(super) struct ResilienceView {
    pub(super) data: Option<ResilienceData>,
    read: Reader<ResilienceData>,
    failed: bool,
}

impl Default for ResilienceView {
    fn default() -> Self {
        Self {
            data: None,
            read: Reader::new("lvault-resilience-read"),
            failed: false,
        }
    }
}

impl ResilienceView {
    pub(super) fn load(&mut self, root: PathBuf, program: fn() -> Option<PathBuf>) {
        self.failed = false;
        let Some(program) = program() else {
            self.read = Reader::new("lvault-resilience-read");
            self.failed = true;
            return;
        };
        self.read.start(move || {
            read_resilience(&program, &root).map_err(|_| DashboardError::IndexUnreadable)
        });
    }

    pub(super) fn forget(&mut self) {
        self.data = None;
        self.read = Reader::new("lvault-resilience-read");
        self.failed = false;
    }

    pub(super) fn poll(&mut self, context: &egui::Context) {
        let Some(result) = self.read.poll(context) else {
            return;
        };
        self.failed = result.is_err();
        if let Ok(data) = result {
            self.data = Some(data);
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        let title = match &self.data {
            Some(data) => format!("Resiliência indicativa · {}/100", data.score),
            None if self.read.pending() => "Resiliência · carregando".to_owned(),
            None => "Resiliência · indisponível".to_owned(),
        };
        let details = egui::CollapsingHeader::new(title).show(ui, |ui| match &self.data {
            Some(data) => {
                if self.failed {
                    announced(ui, "A atualização falhou; exibindo a leitura anterior.");
                } else if self.read.pending() {
                    announced(ui, "Atualizando a pontuação de resiliência…");
                }
                show_data(ui, data);
            }
            None if self.read.pending() => {
                announced(ui, "Lendo a pontuação de resiliência…");
                ui.spinner();
            }
            None => announced(ui, "Pontuação de resiliência indisponível."),
        });
        if details.header_response.gained_focus() {
            details.header_response.scroll_to_me(None);
        }
    }
}

fn show_data(ui: &mut egui::Ui, data: &ResilienceData) {
    ui.horizontal_wrapped(|ui| {
        ui.label(format!(
            "Topologia: {}/{}",
            data.topology.score, data.topology.max_score
        ));
        ui.label(format!(
            "Backup: {}/{}",
            data.backup_evidence.score, data.backup_evidence.max_score
        ));
        ui.label(format!(
            "Restauração: {}/{}",
            data.restore_evidence.score, data.restore_evidence.max_score
        ));
    });
    ui.label(format!(
        "Cópias independentes: {}",
        data.independent_copy_count
    ));
    for copy in &data.copies {
        ui.label(format!(
            "Cópia: {} · domínio de falha: {} · mídia: {}",
            copy.copy_id,
            copy.failure_domain
                .as_deref()
                .unwrap_or("domínio não informado"),
            copy.media_type.as_deref().unwrap_or("mídia não informada")
        ));
        ui.label(format!(
            "Fora do dispositivo: {} · fora do local: {} · fonte: {}",
            bool_label(copy.off_device),
            bool_label(copy.off_site),
            source_label(&copy.evidence_source)
        ));
        ui.label(format!(
            "Backup: {} · alcance: {} · verificação: {}",
            state_label(&copy.freshness_status),
            state_label(&copy.reachability_status),
            state_label(&copy.verification_status)
        ));
        if let Some(timestamp) = &copy.freshness_timestamp {
            ui.label(format!("Backup em: {timestamp}"));
        }
        if let Some(timestamp) = &copy.verification_timestamp {
            ui.label(format!("Verificação em: {timestamp}"));
        }
    }
    for error in &data.topology_config_errors {
        ui.label(format!("Problema: {}", error.message));
        ui.label(format!("Ação: {}", error.action));
    }
    for deduction in &data.deductions {
        ui.label(format!(
            "−{} pontos: {}",
            deduction.points, deduction.reason
        ));
        ui.label(format!("Ação: {}", deduction.action));
    }
    ui.label(&data.advisory_note);
}

fn bool_label(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "sim",
        Some(false) => "não",
        None => "sem dado",
    }
}

fn source_label(value: &str) -> &'static str {
    match value {
        "local_vault" => "cofre local",
        "replica" => "réplica",
        _ => "desconhecida",
    }
}

fn state_label(value: &str) -> &'static str {
    match value {
        "current" => "atual",
        "stale" => "antiga",
        "verified" => "verificada",
        "failed" => "falhou",
        "mismatch" => "divergente",
        "yes" => "sim",
        "no" => "não",
        _ => "desconhecido",
    }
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
            ..ResilienceView::default()
        };
        let mut harness =
            Harness::new_ui_state(|ui, view: &mut ResilienceView| view.show(ui), view);

        let heading = harness.get_by_label("Resiliência indicativa · 33/100");
        heading.focus();
        harness.step();
        harness.key_press(egui::Key::Enter);
        harness.step();

        harness.get_by_role_and_label(Role::Label, "Topologia: 26/30");
        harness.get_by_role_and_label(Role::Label, "Backup: 7/20");
        harness.get_by_role_and_label(Role::Label, "Restauração: 0/50");
        harness.get_by_role_and_label(Role::Label, "Cópias independentes: 2");
        harness.get_by_label(
            "Cópia: vault · domínio de falha: workstation-disk · mídia: internal-disk",
        );
        harness.get_by_label(
            "Cópia: archive · domínio de falha: cloud-account · mídia: object-storage",
        );
        harness.get_by_label("Problema: Entrada inválida em backup_topology.copies[2].");
        harness.get_by_label("Ação: Revise a configuração das cópias.");
        harness
            .get_by_label("−25 pontos: O status do exercício de restauração não foi registrado.");
        harness.get_by_label("Pontuação indicativa; não garante recuperação.");

        harness
            .get_by_label("Resiliência indicativa · 33/100")
            .focus();
        harness.step();
        harness.key_press(egui::Key::Enter);
        harness.step();
        assert!(harness.query_by_label("Topologia: 26/30").is_none());
        harness
            .get_by_label("Resiliência indicativa · 33/100")
            .focus();
        harness.step();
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
            ..ResilienceView::default()
        };
        let mut harness =
            Harness::new_ui_state(|ui, view: &mut ResilienceView| view.show(ui), view);

        harness
            .get_by_label("Resiliência indicativa · 0/100")
            .click();
        harness.step();
        harness.get_by_role_and_label(Role::Label, "Topologia: 0/30");
        harness.get_by_role_and_label(Role::Label, "Backup: 0/20");
        harness.get_by_role_and_label(Role::Label, "Restauração: 0/50");
        harness.get_by_role_and_label(Role::Label, "Cópias independentes: 0");
    }
}
