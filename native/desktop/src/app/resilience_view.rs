use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use super::{Reader, Stamp, announced};
use crate::dashboard::DashboardError;
use crate::resilience::{
    IncompleteRun, RecoveryData, RecoverySource, ResilienceData, RestoreDrillSummary,
};
use crate::resilience::{SyntheticTest, read_resilience};
use crate::watch::{Version, Watch};

const MINIMUM_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

pub(super) struct ResilienceView {
    pub(super) data: Option<ResilienceData>,
    read: Reader<ResilienceData>,
    stamp: Stamp,
    last_started: Option<Instant>,
    pub(super) failed: bool,
}

impl Default for ResilienceView {
    fn default() -> Self {
        Self {
            data: None,
            read: Reader::new("lvault-resilience-read"),
            stamp: Stamp::default(),
            last_started: None,
            failed: false,
        }
    }
}

impl ResilienceView {
    pub(super) fn load(&mut self, watch: &Watch, root: PathBuf, program: fn() -> Option<PathBuf>) {
        if self.read.pending() {
            return;
        }
        let program = program();
        let read = self.stamp.before(watch, &root, move |root| {
            let Some(program) = program else {
                return Err(DashboardError::IndexUnreadable);
            };
            read_resilience(&program, root).map_err(|_| DashboardError::IndexUnreadable)
        });
        self.last_started = Some(Instant::now());
        self.read.start(read);
    }

    pub(super) fn refresh_due(&self, version: Option<Version>) -> bool {
        !self.read.pending()
            && self.stamp.outdated(version)
            && self
                .last_started
                .is_none_or(|started| started.elapsed() >= MINIMUM_REFRESH_INTERVAL)
    }

    pub(super) fn forget(&mut self) {
        self.data = None;
        self.read = Reader::new("lvault-resilience-read");
        self.stamp = Stamp::default();
        self.last_started = None;
        self.failed = false;
    }

    pub(super) fn poll(&mut self, context: &egui::Context) {
        let Some(result) = self.read.poll(context) else {
            return;
        };
        self.stamp.finish(result.is_ok());
        self.failed = result.is_err();
        if let Ok(data) = result {
            self.data = Some(data);
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        let failed = self.failed;
        let pending = self.read.pending();
        if let Some(data) = &self.data {
            let state = recovery_state(&data.recovery);
            let title = if failed {
                format!("Centro de recuperação · {state} · leitura anterior")
            } else if pending {
                format!("Centro de recuperação · {state} · atualizando")
            } else {
                format!("Centro de recuperação · {state}")
            };
            let details = egui::CollapsingHeader::new(title).show(ui, |ui| {
                if failed {
                    announced(ui, "A atualização falhou; exibindo a leitura anterior.");
                } else if pending {
                    announced(ui, "Atualizando as evidências de recuperação…");
                }
                show_recovery(ui, &data.recovery);
            });
            if details.header_response.gained_focus() {
                details.header_response.scroll_to_me(None);
            }
            ui.add_space(6.0);
        }

        let title = match &self.data {
            Some(data) if failed => {
                format!(
                    "Resiliência indicativa · {}/100 · leitura anterior",
                    data.score
                )
            }
            Some(data) if pending => {
                format!("Resiliência indicativa · {}/100 · atualizando", data.score)
            }
            Some(data) => format!("Resiliência indicativa · {}/100", data.score),
            None if pending => "Resiliência · carregando".to_owned(),
            None => "Resiliência · indisponível".to_owned(),
        };
        let details = egui::CollapsingHeader::new(title).show(ui, |ui| match &self.data {
            Some(data) => {
                if failed {
                    announced(ui, "A atualização falhou; exibindo a leitura anterior.");
                } else if pending {
                    announced(ui, "Atualizando a pontuação de resiliência…");
                }
                show_data(ui, data);
            }
            None if pending => {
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

fn recovery_state(recovery: &RecoveryData) -> &'static str {
    if recovery.healthy
        && !recovery.low_space
        && recovery.incomplete_runs.is_empty()
        && recovery.stale_interrupted_run_count == 0
    {
        "Evidências atuais"
    } else {
        "Requer atenção"
    }
}

fn show_recovery(ui: &mut egui::Ui, recovery: &RecoveryData) {
    // Keep the recent-files heading and the start of its list on screen below the center; the
    // Dashboard page itself does not scroll.
    let max_height = (ui.available_height() - 120.0).max(64.0);
    egui::ScrollArea::vertical()
        .id_salt("recovery-details")
        .max_height(max_height)
        .show(ui, |ui| {
            focusable_recovery_label(
                ui,
                format!(
                    "Espaço livre: {:.1} GB · mínimo: {:.1} GB",
                    gib(recovery.free_bytes),
                    recovery.minimum_free_gb
                ),
            );
            if recovery.low_space {
                focusable_recovery_label(ui, "Abaixo do mínimo configurado.".to_owned());
            }
            focusable_recovery_label(
                ui,
                format!(
                    "Execuções incompletas: {} · interrupções antigas: {}",
                    recovery.incomplete_runs.len(),
                    recovery.stale_interrupted_run_count
                ),
            );
            if recovery.restore_drill.synthetic {
                focusable_recovery_label(
                    ui,
                    "Resultado sintético não conta como restauração real.".to_owned(),
                );
            } else if recovery.restore_drill.status == "unknown" {
                focusable_recovery_label(ui, "Sem evidência durável de restauração.".to_owned());
            }

            ui.add_space(8.0);
            ui.label("Frescor por origem");
            for (label, source) in recovery_sources(recovery) {
                focusable_recovery_label(ui, recovery_source_row(label, source));
            }
            focusable_recovery_label(
                ui,
                format!(
                    "Teste de restauração real: {}",
                    restore_drill_label(&recovery.restore_drill)
                ),
            );
            if !recovery.incomplete_runs.is_empty() {
                ui.label("Execuções incompletas ou sinalizadas");
                for run in &recovery.incomplete_runs {
                    focusable_recovery_label(ui, incomplete_run_label(run));
                }
            }
            if let Some(test) = &recovery.latest_synthetic_test {
                focusable_recovery_label(ui, synthetic_test_label(test));
            }
        });
}

fn focusable_recovery_label(ui: &mut egui::Ui, text: String) {
    let response = ui.add(
        egui::Label::new(text.clone())
            .wrap()
            .sense(egui::Sense::focusable_noninteractive()),
    );
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, &text));
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            ui.visuals().widgets.noninteractive.corner_radius,
            ui.visuals().selection.stroke,
            egui::StrokeKind::Inside,
        );
    }
}

fn recovery_sources(recovery: &RecoveryData) -> [(&'static str, &RecoverySource); 4] {
    [
        ("Backup diário", &recovery.daily_backup),
        ("Verificação integral", &recovery.full_verification),
        ("Réplica", &recovery.replica),
        ("Teste de restauração", &recovery.restore_drill_source),
    ]
}

fn recovery_source_row(label: &'static str, source: &RecoverySource) -> String {
    let situation = recovery_situation(source);
    match source.timestamp.as_deref().map(readable_or_raw) {
        Some(timestamp) => format!("{label}: {situation} · {timestamp}"),
        None => format!("{label}: {situation}"),
    }
}

fn recovery_situation(source: &RecoverySource) -> &'static str {
    if source.status == "current" {
        return "atual";
    }
    if source.status == "stale" {
        return "fora do prazo";
    }
    match source.reason.as_str() {
        "backup_run_missing" | "restore_evidence_missing" => "nunca feito",
        "verification_run_missing" => "nunca feita",
        "backup_run_failed" => "falhou",
        "verification_run_failed" => "falhou",
        "replica_manifest_failed" => "falhou",
        "restore_drill_failed" => "falhou",
        "backup_run_incomplete" | "verification_run_incomplete" => "não terminou",
        "capture_manifest_missing" => "sem manifesto",
        "capture_evidence_failed" => "não foi possível conferir o backup",
        "capture_evidence_unknown" => "conferência do backup desconhecida",
        "replica_status_missing" | "replica_not_configured" => "não configurada",
        "replica_unavailable" => "indisponível",
        "replica_manifest_stale" => "fora do prazo",
        "replica_status_unrecognized" => "situação desconhecida",
        "replica_manifest_verification_missing" => "sem conferência do manifesto",
        "replica_manifest_verification_invalid" => "conferência do manifesto inválida",
        "replica_timestamp_missing" => "sem data",
        "restore_status_unrecognized" => "resultado desconhecido",
        "synthetic_restore_evidence_not_real" => "resultado sintético",
        "timestamp_missing_or_invalid" => "sem data válida",
        "timestamp_in_future" => "data no futuro",
        _ => match source.status.as_str() {
            "failed" => "falhou",
            "missing" => "ausente",
            _ => "desconhecido",
        },
    }
}

fn restore_drill_label(summary: &RestoreDrillSummary) -> String {
    if summary.synthetic {
        return "desconhecido · resultado sintético não conta como restauração real.".to_owned();
    }
    match summary.status.as_str() {
        "passed" => format!(
            "aprovado · {} arquivo(s) verificado(s).",
            summary.verified_count
        ),
        "stale" => format!(
            "desatualizado · {} arquivo(s) verificado(s).",
            summary.verified_count
        ),
        "failed" => summary
            .failure_summary
            .as_deref()
            .and_then(restore_failure_label)
            .unwrap_or_else(|| "falhou.".to_owned()),
        _ => "desconhecido · sem evidência durável validada.".to_owned(),
    }
}

fn restore_failure_label(summary: &str) -> Option<String> {
    let rest = summary.strip_prefix("Failed stage: ")?;
    let (stage, file_class) = match rest.split_once(" (") {
        Some((stage, file_class)) => (stage, file_class.strip_suffix(')')),
        None => (rest, None),
    };
    let stage = match stage {
        "preflight" => "preparação",
        "ingestion" => "importação",
        "integrity" => "integridade",
        "restore" => "restauração",
        "verification" => "verificação",
        "cleanup" => "limpeza",
        _ => return None,
    };
    let file_class = file_class.and_then(|class| match class {
        "photo" => Some("fotos"),
        "video" => Some("vídeos"),
        "email" => Some("e-mails"),
        "gmail-attachment" => Some("anexos do Gmail"),
        "takeout-archive" => Some("arquivos do Takeout"),
        "mailbox" => Some("caixas de e-mail"),
        "indexed-file" => Some("arquivos do cofre"),
        "vault-index" => Some("índice do cofre"),
        "restore-output" => Some("saída da restauração"),
        "temporary-storage" => Some("armazenamento temporário"),
        "restored-file" => Some("arquivos restaurados"),
        "photo-ingestion" => Some("fotos importadas"),
        "email-ingestion" => Some("e-mails importados"),
        _ => None,
    });
    Some(match file_class {
        Some(file_class) => format!("falhou na etapa de {stage} de {file_class}."),
        None => format!("falhou na etapa de {stage}."),
    })
}

fn incomplete_run_label(run: &IncompleteRun) -> String {
    let finished = match &run.finished_at {
        Some(timestamp) => readable_or_raw(timestamp),
        None => "não concluída".to_owned(),
    };
    format!(
        "{} · {} · {} · início: {} · conclusão: {} · falhas: {}",
        run_source_label(&run.source),
        run_mode_label(&run.mode),
        run_status_label(&run.status),
        readable_or_raw(&run.started_at),
        finished,
        run.failed_count
    )
}

fn run_source_label(value: &str) -> &'static str {
    match value {
        "localvault" => "Cofre local",
        "vault" => "Cofre",
        "source_sync" => "Fontes configuradas",
        "photos_takeout" => "Takeout de fotos",
        "gmail" => "Gmail",
        "google_takeout" => "Google Takeout",
        "all_sources" => "Todas as fontes",
        "synthetic" => "Teste sintético",
        "recovery" => "Teste de restauração",
        _ => "Outra origem",
    }
}

fn run_mode_label(value: &str) -> String {
    let (value, dry_run) = match value.strip_suffix("_dry_run") {
        Some(base) => (base, true),
        None => (value, false),
    };
    let label = match value {
        "api" => "backup do Gmail",
        "auto_takeout" => "busca de Takeout",
        "daily_backup" => "backup diário",
        "dedupe" => "relatório de duplicados",
        "dedupe_audit" => "auditoria de duplicados do Gmail",
        "ingest_all" => "importação do inbox",
        "photos_and_gmail" => "importação do Takeout",
        "rename_files" => "renomeação de arquivos",
        "repair_runs" => "encerramento de execuções travadas do Gmail",
        "scan_media" => "indexação de mídia",
        "sync_sources" => "sincronização de fontes",
        "takeout" => "importação do Takeout",
        "recovery_ingest" => "importação de teste",
        "recovery" => "teste de restauração",
        "verify_full" => "verificação integral",
        "verify_sample" => "verificação por amostra",
        _ => "execução",
    };
    if dry_run {
        format!("{label} (simulação)")
    } else {
        label.to_owned()
    }
}

fn run_status_label(value: &str) -> &'static str {
    match value {
        "ok" => "concluída",
        "warning" => "com avisos",
        "failed" => "falhou",
        "interrupted" => "interrompida",
        "running" => "em andamento",
        _ => "situação desconhecida",
    }
}

fn synthetic_test_label(test: &SyntheticTest) -> String {
    let finished = test
        .finished_at
        .as_deref()
        .map(readable_or_raw)
        .unwrap_or_else(|| "data não registrada".to_owned());
    let status = match test.status.as_str() {
        "ok" => "concluído",
        "warning" => "com avisos",
        "failed" => "falhou",
        "interrupted" => "interrompido",
        "running" => "em andamento",
        _ => "situação desconhecida",
    };
    format!("Teste sintético: {status} em {finished} · não é evidência de restauração real.")
}

fn readable_or_raw(timestamp: &str) -> String {
    readable_timestamp(timestamp).unwrap_or_else(|| timestamp.to_owned())
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / 1_073_741_824.0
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
    if !data.copies.is_empty() {
        let spacing = 8.0;
        let table_width = (ui.available_width() - spacing * 3.0).max(0.0);
        let column_widths = [
            table_width * 0.17,
            table_width * 0.25,
            table_width * 0.23,
            table_width * 0.35,
        ];
        egui::Grid::new("resilience-copies")
            .num_columns(4)
            .spacing([spacing, 6.0])
            .striped(true)
            .show(ui, |ui| {
                for (header, width) in [
                    ("Cópia / origem", column_widths[0]),
                    ("Domínio / mídia", column_widths[1]),
                    ("Fora do dispositivo / do local", column_widths[2]),
                    ("Estados", column_widths[3]),
                ] {
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        ui.add(egui::Label::new(egui::RichText::new(header).strong()).wrap());
                    });
                }
                ui.end_row();

                for copy in &data.copies {
                    ui.vertical(|ui| {
                        ui.set_width(column_widths[0]);
                        ui.label(&copy.copy_id);
                        ui.label(source_label(&copy.evidence_source));
                    });
                    ui.vertical(|ui| {
                        ui.set_width(column_widths[1]);
                        ui.add(
                            egui::Label::new(format!(
                                "{} · {}",
                                copy.failure_domain.as_deref().unwrap_or("—"),
                                copy.media_type.as_deref().unwrap_or("—")
                            ))
                            .wrap(),
                        );
                    });
                    ui.vertical(|ui| {
                        ui.set_width(column_widths[2]);
                        ui.label(format!(
                            "{} · {}",
                            bool_label(copy.off_device),
                            bool_label(copy.off_site)
                        ));
                    });
                    ui.vertical(|ui| {
                        ui.set_width(column_widths[3]);
                        ui.label(format!("Backup: {}", state_label(&copy.freshness_status)));
                        if let Some(timestamp) = copy
                            .freshness_timestamp
                            .as_deref()
                            .and_then(readable_timestamp)
                        {
                            ui.label(timestamp);
                        }
                        ui.label(format!(
                            "Alcance: {} · verificação: {}",
                            state_label(&copy.reachability_status),
                            state_label(&copy.verification_status)
                        ));
                        if let Some(timestamp) = copy
                            .verification_timestamp
                            .as_deref()
                            .and_then(readable_timestamp)
                        {
                            ui.label(timestamp);
                        }
                    });
                    ui.end_row();
                }
            });
    }
    for error in &data.topology_config_errors {
        ui.add(egui::Label::new(format!("{} — {}", error.message, error.action)).wrap());
    }
    for deduction in &data.deductions {
        ui.add(
            egui::Label::new(format!(
                "−{} pts · {} — {}",
                deduction.points, deduction.reason, deduction.action
            ))
            .wrap(),
        );
    }
}

fn readable_timestamp(timestamp: &str) -> Option<String> {
    let (date, time_with_zone) = timestamp.split_once('T')?;
    let mut date_parts = date.split('-');
    let year = date_parts.next()?.parse::<u32>().ok()?;
    let month = date_parts.next()?.parse::<u32>().ok()?;
    let day = date_parts.next()?.parse::<u32>().ok()?;
    if date_parts.next().is_some() || year == 0 || !(1..=12).contains(&month) {
        return None;
    }
    let leap_year = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        2 if leap_year => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day == 0 || day > days_in_month {
        return None;
    }

    let (clock, zone) = if let Some(clock) = time_with_zone.strip_suffix('Z') {
        (clock, "UTC".to_owned())
    } else {
        let offset_start = time_with_zone.find(['+', '-'])?;
        let (clock, offset) = time_with_zone.split_at(offset_start);
        (clock, utc_offset_label(offset)?)
    };
    let clock = clock.split('.').next()?;
    let mut clock_parts = clock.split(':');
    let hour = clock_parts.next()?.parse::<u32>().ok()?;
    let minute = clock_parts.next()?.parse::<u32>().ok()?;
    let second = clock_parts.next()?.parse::<u32>().ok()?;
    if clock_parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some(format!(
        "{day:02}/{month:02}/{year:04} {hour:02}:{minute:02} {zone}"
    ))
}

fn utc_offset_label(offset: &str) -> Option<String> {
    let (sign, digits) = match offset.as_bytes().first()? {
        b'+' => ('+', &offset[1..]),
        b'-' => ('-', &offset[1..]),
        _ => return None,
    };
    if !digits.is_ascii() {
        return None;
    }
    let (hours, minutes) = match digits.split_once(':') {
        Some((hours, minutes)) if hours.len() == 2 && minutes.len() == 2 => {
            (hours.parse::<u32>().ok()?, minutes.parse::<u32>().ok()?)
        }
        None if digits.len() == 4 => (
            digits[..2].parse::<u32>().ok()?,
            digits[2..].parse::<u32>().ok()?,
        ),
        _ => return None,
    };
    if hours > 23 || minutes > 59 {
        return None;
    }
    if hours == 0 && minutes == 0 {
        return Some("UTC".to_owned());
    }
    Some(format!("UTC{sign}{hours:02}:{minutes:02}"))
}

fn bool_label(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "sim",
        Some(false) => "não",
        None => "—",
    }
}

fn source_label(value: &str) -> &'static str {
    match value {
        "local_vault" => "cofre local",
        "replica" => "réplica",
        _ => "—",
    }
}

fn state_label(value: &str) -> &'static str {
    match value {
        "current" => "atual",
        "stale" => "desatualizado",
        "verified" => "verificada",
        "failed" => "falhou",
        "missing" => "ausente",
        "invalid" => "inválido",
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
                verification_timestamp: Some("2026-12-29T13:00:00+00:00".to_owned()),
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
        recovery: fixture_recovery(),
    }
}

#[cfg(test)]
fn fixture_recovery() -> RecoveryData {
    fn source(
        status: &str,
        evidence_source: &str,
        timestamp: Option<&str>,
        max_age_days: u64,
        age_days: Option<f64>,
        reason: &str,
    ) -> RecoverySource {
        RecoverySource {
            status: status.to_owned(),
            evidence_source: evidence_source.to_owned(),
            timestamp: timestamp.map(str::to_owned),
            max_age_days,
            age_days,
            reason: reason.to_owned(),
        }
    }
    RecoveryData {
        healthy: false,
        daily_backup: source(
            "current",
            "backup_runs + backup_manifests.run_id",
            Some("2026-12-29T12:00:00+00:00"),
            30,
            Some(1.5),
            "evidence_current",
        ),
        full_verification: source(
            "missing",
            "backup_runs[source=vault,mode=verify_full]",
            None,
            30,
            None,
            "verification_run_missing",
        ),
        replica: source(
            "failed",
            "replica_status manifest",
            None,
            30,
            None,
            "replica_manifest_failed",
        ),
        restore_drill_source: source(
            "failed",
            "durable restore-drill record",
            Some("2026-12-29T13:00:00+00:00"),
            90,
            None,
            "restore_drill_failed",
        ),
        gaps: vec![
            crate::resilience::RecoveryGap {
                source: "full_verification".to_owned(),
                status: "missing".to_owned(),
                reason: "verification_run_missing".to_owned(),
            },
            crate::resilience::RecoveryGap {
                source: "replica".to_owned(),
                status: "failed".to_owned(),
                reason: "replica_manifest_failed".to_owned(),
            },
            crate::resilience::RecoveryGap {
                source: "restore_drill".to_owned(),
                status: "failed".to_owned(),
                reason: "restore_drill_failed".to_owned(),
            },
        ],
        free_bytes: 10 * 1_073_741_824,
        minimum_free_bytes: 20 * 1_073_741_824,
        low_space: true,
        minimum_free_gb: 20.0,
        stale_interrupted_run_count: 2,
        incomplete_runs: vec![IncompleteRun {
            source: "localvault".to_owned(),
            mode: "daily_backup".to_owned(),
            status: "failed".to_owned(),
            started_at: "2026-12-29T12:00:00+00:00".to_owned(),
            finished_at: Some("2026-12-29T12:05:00+00:00".to_owned()),
            failed_count: 3,
        }],
        latest_synthetic_test: Some(SyntheticTest {
            status: "ok".to_owned(),
            finished_at: Some("2026-12-29T12:10:00+00:00".to_owned()),
        }),
        restore_drill: RestoreDrillSummary {
            status: "failed".to_owned(),
            verified_count: 0,
            failure_summary: Some("Failed stage: restore (photo)".to_owned()),
            synthetic: false,
        },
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
    fn dashboard_resilience_preserves_diagnostic_details_in_compact_copy_rows() {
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
        harness.get_by_label("Cópia / origem");
        harness.get_by_label("Domínio / mídia");
        harness.get_by_label("Fora do dispositivo / do local");
        harness.get_by_label("Estados");
        harness.get_by_label("vault");
        harness.get_by_label("cofre local");
        harness.get_by_label("workstation-disk · internal-disk");
        harness.get_by_label("não · não");
        harness.get_by_label("Backup: atual");
        harness.get_by_label("29/12/2026 12:00 UTC");
        harness.get_by_label("Alcance: sim · verificação: atual");
        harness.get_by_label("29/12/2026 13:00 UTC");
        harness.get_by_label("archive");
        harness.get_by_label("—");
        harness.get_by_label("cloud-account · object-storage");
        harness.get_by_label("sim · sim");
        harness.get_by_label("Backup: desconhecido");
        harness.get_by_label("Alcance: desconhecido · verificação: desconhecido");
        assert!(
            harness
                .query_by_label("Pontuação indicativa; não garante recuperação.")
                .is_none()
        );
        assert!(harness.query_by_label("Cópias").is_none());
        assert!(harness.query_by_label("Problemas na topologia").is_none());
        assert!(harness.query_by_label("Deduções").is_none());
        harness.get_by_label(
            "Entrada inválida em backup_topology.copies[2]. — Revise a configuração das cópias.",
        );
        harness.get_by_label(
            "−25 pts · O status do exercício de restauração não foi registrado. — Registre o resultado de um exercício de restauração.",
        );
        assert!(
            harness
                .query_by_label("Backup em: 2026-12-29T12:00:00+00:00")
                .is_none()
        );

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
    fn dashboard_recovery_center_shows_evidence_capacity_runs_and_synthetic_warning() {
        let mut data = fixture();
        data.recovery.restore_drill_source.status = "unknown".to_owned();
        data.recovery.restore_drill_source.reason =
            "synthetic_restore_evidence_not_real".to_owned();
        data.recovery.restore_drill = crate::resilience::RestoreDrillSummary {
            status: "unknown".to_owned(),
            verified_count: 0,
            failure_summary: None,
            synthetic: true,
        };
        let view = ResilienceView {
            data: Some(data),
            ..ResilienceView::default()
        };
        let mut harness =
            Harness::new_ui_state(|ui, view: &mut ResilienceView| view.show(ui), view);

        let header = harness.get_by_label("Centro de recuperação · Requer atenção");
        header.click();
        harness.step();

        harness.get_by_label("Espaço livre: 10.0 GB · mínimo: 20.0 GB");
        harness.get_by_label("Abaixo do mínimo configurado.");
        harness.get_by_label("Execuções incompletas: 1 · interrupções antigas: 2");
        harness.get_by_label("Frescor por origem");
        harness.get_by_label("Backup diário: atual · 29/12/2026 12:00 UTC");
        harness.get_by_label("Verificação integral: nunca feita");
        harness.get_by_label("Réplica: falhou");
        harness.get_by_label("Teste de restauração: resultado sintético · 29/12/2026 13:00 UTC");
        assert!(harness.query_by_label("Lacunas de frescor").is_none());
        assert!(
            harness
                .query_by_label(
                    "Backup diário: atual · fonte: backup_runs + backup_manifests.run_id · concluído em: 29/12/2026 12:00 UTC · idade: 1.5 dias"
                )
                .is_none()
        );
        assert!(
            harness
                .query_by_label("Verificação integral: ausente — verification_run_missing")
                .is_none()
        );
        assert!(
            harness
                .query_by_label("Réplica: falhou — replica_manifest_failed")
                .is_none()
        );
        harness.get_by_label(
            "Teste de restauração real: desconhecido · resultado sintético não conta como restauração real.",
        );
        harness.get_by_label("Execuções incompletas ou sinalizadas");
        harness.get_by_label(
            "Cofre local · backup diário · falhou · início: 29/12/2026 12:00 UTC · conclusão: 29/12/2026 12:05 UTC · falhas: 3",
        );
        harness.get_by_label(
            "Teste sintético: concluído em 29/12/2026 12:10 UTC · não é evidência de restauração real.",
        );

        harness
            .get_by_label("Centro de recuperação · Requer atenção")
            .click();
        harness.step();
        assert!(harness.query_by_label("Frescor por origem").is_none());
        assert!(
            harness
                .query_by_label("Espaço livre: 10.0 GB · mínimo: 20.0 GB")
                .is_none()
        );
    }

    #[test]
    fn dashboard_recovery_center_reports_current_evidence() {
        let mut data = fixture();
        data.recovery.healthy = true;
        data.recovery.low_space = false;
        data.recovery.free_bytes = 30 * 1_073_741_824;
        data.recovery.minimum_free_bytes = 20 * 1_073_741_824;
        data.recovery.incomplete_runs.clear();
        data.recovery.stale_interrupted_run_count = 0;
        for source in [
            &mut data.recovery.daily_backup,
            &mut data.recovery.full_verification,
            &mut data.recovery.replica,
            &mut data.recovery.restore_drill_source,
        ] {
            source.status = "current".to_owned();
            source.timestamp = Some("2026-12-29T12:00:00+00:00".to_owned());
            source.age_days = Some(2.0);
        }
        data.recovery.gaps.clear();
        data.recovery.latest_synthetic_test = None;
        data.recovery.restore_drill = crate::resilience::RestoreDrillSummary {
            status: "passed".to_owned(),
            verified_count: 2,
            failure_summary: None,
            synthetic: false,
        };
        let view = ResilienceView {
            data: Some(data),
            ..ResilienceView::default()
        };
        let mut harness =
            Harness::new_ui_state(|ui, view: &mut ResilienceView| view.show(ui), view);

        harness
            .get_by_label("Centro de recuperação · Evidências atuais")
            .click();
        harness.step();

        harness.get_by_label("Espaço livre: 30.0 GB · mínimo: 20.0 GB");
        assert!(
            harness
                .query_by_label("Abaixo do mínimo configurado.")
                .is_none()
        );
        assert!(
            harness
                .query_by_label("Resultado sintético não conta como restauração real.")
                .is_none()
        );
        assert!(harness.query_by_label("Lacunas de frescor").is_none());
        assert!(
            harness
                .query_by_label("Execuções incompletas ou sinalizadas")
                .is_none()
        );
        harness.get_by_label("Teste de restauração real: aprovado · 2 arquivo(s) verificado(s).");
        harness.get_by_label("Backup diário: atual · 29/12/2026 12:00 UTC");
        harness.get_by_label("Verificação integral: atual · 29/12/2026 12:00 UTC");
        harness.get_by_label("Réplica: atual · 29/12/2026 12:00 UTC");
        harness.get_by_label("Teste de restauração: atual · 29/12/2026 12:00 UTC");
    }

    #[test]
    fn recovery_rows_translate_reasons_failures_and_run_codes() {
        use crate::resilience::{
            IncompleteRun, RecoverySource, RestoreDrillSummary, SyntheticTest,
        };

        let source =
            |status: &str, reason: &str, timestamp: Option<&str>, age_days: Option<f64>| {
                RecoverySource {
                    status: status.to_owned(),
                    evidence_source: "raw-source-name".to_owned(),
                    timestamp: timestamp.map(str::to_owned),
                    max_age_days: 30,
                    age_days,
                    reason: reason.to_owned(),
                }
            };
        assert_eq!(
            super::recovery_source_row(
                "Backup diário",
                &source(
                    "current",
                    "evidence_current",
                    Some("2026-12-29T12:00:00+00:00"),
                    Some(1.5),
                ),
            ),
            "Backup diário: atual · 29/12/2026 12:00 UTC"
        );
        assert_eq!(
            super::recovery_source_row(
                "Verificação integral",
                &source("missing", "verification_run_missing", None, None),
            ),
            "Verificação integral: nunca feita"
        );
        assert_eq!(
            super::recovery_source_row(
                "Réplica",
                &source("failed", "replica_manifest_failed", None, None),
            ),
            "Réplica: falhou"
        );
        assert_eq!(
            super::recovery_source_row(
                "Teste de restauração",
                &source("unknown", "restore_status_unrecognized", None, None),
            ),
            "Teste de restauração: resultado desconhecido"
        );
        assert_eq!(
            super::recovery_source_row("Réplica", &source("failed", "raw_reason_code", None, None),),
            "Réplica: falhou"
        );
        assert_eq!(
            super::recovery_source_row(
                "Verificação integral",
                &source(
                    "failed",
                    "verification_run_failed",
                    Some("2026-12-29T12:00:00+00:00"),
                    None,
                ),
            ),
            "Verificação integral: falhou · 29/12/2026 12:00 UTC"
        );
        assert!(
            super::recovery_source_row(
                "Teste de restauração",
                &source("failed", "restore_drill_failed", None, None),
            )
            .starts_with("Teste de restauração: falhou")
        );
        for row in [
            super::recovery_source_row(
                "Backup diário",
                &source("stale", "evidence_stale", None, Some(45.0)),
            ),
            super::recovery_source_row(
                "Backup diário",
                &source("missing", "backup_run_missing", None, None),
            ),
            super::recovery_source_row(
                "Réplica",
                &source("missing", "replica_not_configured", None, None),
            ),
            super::recovery_source_row(
                "Teste de restauração",
                &source("unknown", "synthetic_restore_evidence_not_real", None, None),
            ),
        ] {
            assert!(!row.contains("concluído em:"), "{row}");
            assert!(!row.contains("idade:"), "{row}");
            assert!(!row.contains("não registrado"), "{row}");
            assert!(!row.contains("não disponível"), "{row}");
        }
        assert_eq!(
            super::restore_failure_label("Failed stage: restore (photo)").as_deref(),
            Some("falhou na etapa de restauração de fotos.")
        );
        assert_eq!(
            super::restore_failure_label("Failed stage: verification").as_deref(),
            Some("falhou na etapa de verificação.")
        );
        assert_eq!(
            super::restore_failure_label("Failed stage: restore (unknown-class)").as_deref(),
            Some("falhou na etapa de restauração.")
        );
        assert_eq!(super::restore_failure_label("raw failure"), None);
        assert_eq!(
            super::restore_drill_label(&RestoreDrillSummary {
                status: "failed".to_owned(),
                verified_count: 0,
                failure_summary: Some("Failed stage: restore (photo)".to_owned()),
                synthetic: false,
            }),
            "falhou na etapa de restauração de fotos."
        );
        assert_eq!(
            super::incomplete_run_label(&IncompleteRun {
                source: "localvault".to_owned(),
                mode: "daily_backup".to_owned(),
                status: "failed".to_owned(),
                started_at: "2026-12-29T12:00:00+00:00".to_owned(),
                finished_at: Some("2026-12-29T12:05:00+00:00".to_owned()),
                failed_count: 3,
            }),
            "Cofre local · backup diário · falhou · início: 29/12/2026 12:00 UTC · conclusão: 29/12/2026 12:05 UTC · falhas: 3"
        );
        assert_eq!(
            super::incomplete_run_label(&IncompleteRun {
                source: "google_takeout".to_owned(),
                mode: "ingest_all_dry_run".to_owned(),
                status: "warning".to_owned(),
                started_at: "2026-12-29T12:00:00+00:00".to_owned(),
                finished_at: None,
                failed_count: 1,
            }),
            "Google Takeout · importação do inbox (simulação) · com avisos · início: 29/12/2026 12:00 UTC · conclusão: não concluída · falhas: 1"
        );
        assert_eq!(
            super::synthetic_test_label(&SyntheticTest {
                status: "ok".to_owned(),
                finished_at: Some("2026-12-29T12:10:00+00:00".to_owned()),
            }),
            "Teste sintético: concluído em 29/12/2026 12:10 UTC · não é evidência de restauração real."
        );
        for (code, label) in [
            ("localvault", "Cofre local"),
            ("vault", "Cofre"),
            ("source_sync", "Fontes configuradas"),
            ("photos_takeout", "Takeout de fotos"),
            ("gmail", "Gmail"),
            ("google_takeout", "Google Takeout"),
            ("all_sources", "Todas as fontes"),
            ("synthetic", "Teste sintético"),
            ("recovery", "Teste de restauração"),
            ("raw_source", "Outra origem"),
        ] {
            assert_eq!(super::run_source_label(code), label, "{code}");
        }
        for (code, label) in [
            ("api", "backup do Gmail"),
            ("auto_takeout", "busca de Takeout"),
            ("daily_backup", "backup diário"),
            ("dedupe", "relatório de duplicados"),
            ("dedupe_audit", "auditoria de duplicados do Gmail"),
            ("ingest_all", "importação do inbox"),
            ("photos_and_gmail", "importação do Takeout"),
            ("rename_files", "renomeação de arquivos"),
            ("repair_runs", "encerramento de execuções travadas do Gmail"),
            ("scan_media", "indexação de mídia"),
            ("sync_sources", "sincronização de fontes"),
            ("takeout", "importação do Takeout"),
            ("recovery_ingest", "importação de teste"),
            ("recovery", "teste de restauração"),
            ("verify_full", "verificação integral"),
            ("verify_sample", "verificação por amostra"),
        ] {
            assert_eq!(super::run_mode_label(code), label, "{code}");
        }
        assert_eq!(
            super::run_mode_label("verify_sample_dry_run"),
            "verificação por amostra (simulação)"
        );
        assert_eq!(super::run_mode_label("raw_mode"), "execução");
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
        assert!(
            harness
                .query_by_label("Pontuação indicativa; não garante recuperação.")
                .is_none()
        );
    }

    #[test]
    fn resilience_timestamp_uses_a_readable_date_and_time_zone() {
        assert_eq!(
            super::readable_timestamp("2026-12-29T12:00:00+00:00"),
            Some("29/12/2026 12:00 UTC".to_owned())
        );
        assert_eq!(
            super::readable_timestamp("2026-12-29T12:00:00-04:00"),
            Some("29/12/2026 12:00 UTC-04:00".to_owned())
        );
        assert_eq!(super::readable_timestamp("2026-13-29T12:00:00Z"), None);
    }

    #[test]
    fn failed_resilience_read_stays_visible_and_retries_after_the_minimum_interval() {
        use std::time::Instant;

        let mut view = ResilienceView {
            data: Some(fixture()),
            failed: true,
            ..ResilienceView::default()
        };
        view.stamp.finish(false);
        view.last_started = Some(Instant::now());

        assert!(!view.refresh_due(None));
        view.last_started = Some(Instant::now() - super::MINIMUM_REFRESH_INTERVAL);
        assert!(view.refresh_due(None));

        let mut harness =
            Harness::new_ui_state(|ui, view: &mut ResilienceView| view.show(ui), view);
        harness.get_by_label("Resiliência indicativa · 33/100 · leitura anterior");
    }

    #[test]
    fn load_does_not_queue_while_a_resilience_read_is_in_flight() {
        use std::path::PathBuf;
        use std::sync::mpsc;
        use std::time::Duration;

        use crate::watch::Watch;

        let (release, wait) = mpsc::channel();
        let (completed, done) = mpsc::channel();
        let mut view = ResilienceView::default();
        view.read.start(move || {
            wait.recv().expect("release the in-flight resilience read");
            let data = fixture();
            completed
                .send(())
                .expect("report the completed fixture read");
            Ok(data)
        });
        assert!(view.read.pending());

        view.load(&Watch::default(), PathBuf::from("synthetic-vault"), || None);

        assert!(view.read.queued.is_none());
        release
            .send(())
            .expect("complete the in-flight resilience read");
        done.recv_timeout(Duration::from_secs(2))
            .expect("the in-flight resilience read completes");
    }
}
