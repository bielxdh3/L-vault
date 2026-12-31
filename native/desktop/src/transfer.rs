//! Restore and file replica. Both are done by the `localvault` command line, which owns the path
//! checks, the hash verification and the lock; this module builds the call and reads its answer.

use std::ffi::OsString;
use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use yaml_rust2::Yaml;

use crate::{runner, yaml};

/// The most files one restore takes, as `restore.py` does.
pub const RESTORE_LIMIT: usize = 1000;
// A replica of ten thousand files answers with a few megabytes.
const ANSWER_LIMIT: u64 = 32 * 1024 * 1024;
const ERRORS_SHOWN: usize = 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Restore,
    Replica,
}

/// What was filled in on the screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Order {
    pub kind: Kind,
    pub destination: String,
    pub media: String,
    pub conflict: String,
    pub limit: String,
    pub backup_run: String,
}

impl Order {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            destination: String::new(),
            media: "all".to_owned(),
            conflict: "skip".to_owned(),
            limit: String::new(),
            backup_run: String::new(),
        }
    }

    /// Why this cannot be asked for yet.
    pub fn problem(&self) -> Option<&'static str> {
        let destination = self.destination.trim();
        if destination.is_empty() {
            // The replica may use the destination written in the configuration.
            return (self.kind == Kind::Restore).then_some("Escolha a pasta de destino.");
        }
        // The command runs inside the vault, where a relative path would land.
        if !Path::new(destination).is_absolute() {
            return Some("Use o caminho completo da pasta de destino.");
        }
        let number = |text: &str, most: usize| {
            let text = text.trim();
            text.is_empty()
                || text
                    .parse::<usize>()
                    .is_ok_and(|number| (1..=most).contains(&number))
        };
        if self.kind == Kind::Restore && !number(&self.limit, RESTORE_LIMIT) {
            return Some("O limite vai de 1 a 1000 arquivos.");
        }
        if self.kind == Kind::Restore && !number(&self.backup_run, usize::MAX) {
            return Some("O número do backup é um inteiro positivo.");
        }
        None
    }

    pub fn command(&self, execute: bool) -> &'static str {
        match (self.kind, execute) {
            (Kind::Restore, false) => "restore-plan",
            (Kind::Restore, true) => "restore",
            (Kind::Replica, false) => "replica-plan",
            (Kind::Replica, true) => "replica",
        }
    }

    /// The options after the command and the vault.
    pub fn options(&self) -> Vec<OsString> {
        let mut options = Vec::new();
        let mut add = |name: &str, value: &str| {
            if !value.is_empty() {
                options.push(OsString::from(name));
                options.push(OsString::from(value));
            }
        };
        add("--destination", self.destination.trim());
        if self.kind == Kind::Restore {
            add("--media-type", &self.media);
            add("--conflict", &self.conflict);
            add("--limit", self.limit.trim());
            add("--backup-run-id", self.backup_run.trim());
        }
        options
    }
}

/// The command line's answer.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Report {
    pub status: String,
    /// Where a replica goes, as the command line resolved it.
    pub destination: Option<String>,
    pub counts: Vec<(&'static str, i64)>,
    pub errors: Vec<String>,
    /// A plan that may be carried out.
    pub executable: bool,
    /// The restore stopped at its file limit.
    pub capped: bool,
}

impl Report {
    pub fn status_text(&self) -> Option<&'static str> {
        match self.status.as_str() {
            // A replica plan is also incomplete, with no error, over what a failed copy left.
            "incomplete" if self.errors.is_empty() => Some(
                "Uma cópia anterior que falhou deixou uma pasta temporária \
                     (.localvault_replica_staging_…) ao lado do destino.",
            ),
            "planned" | "completed" => None,
            "stale" => {
                Some("Há itens que sumiram da origem; as cópias no destino são preservadas.")
            }
            "partial" => Some("Concluído em parte: há itens com erro."),
            "incomplete" => Some("Incompleto: veja os erros."),
            "rejected" => Some("Recusado pelas proteções da linha de comando."),
            "low_space" => Some("Sem espaço livre suficiente no destino."),
            "lock_conflict" => Some("Há um backup em andamento neste cofre."),
            _ => Some("Situação desconhecida."),
        }
    }
}

/// Reads the last line that answers in the output, which may also hold warnings.
pub fn parse(kind: Kind, execute: bool, output: &str) -> Option<Report> {
    let answer = output.lines().rev().find_map(|line| {
        let line = line.trim();
        if !line.starts_with('{') {
            return None;
        }
        yaml::load_json(line).filter(|answer| answer["status"].as_str().is_some())
    })?;
    let status = answer["status"].as_str()?.to_owned();
    let items = answer["items"].as_vec().map_or(&[][..], Vec::as_slice);
    let number = |key: &str| answer["counts"][key].as_i64().unwrap_or(0);
    let acting = |action: &str| {
        items
            .iter()
            .filter(|item| {
                item["action"].as_str() == Some(action) && item["status"].as_str() != Some("error")
            })
            .count() as i64
    };
    let counts = match (kind, execute) {
        (Kind::Restore, false) => vec![
            ("Selecionados", number("selected")),
            ("Novos", acting("copy")),
            ("Mantidos como estão no destino", acting("skip")),
            ("Sobrescritos", acting("overwrite")),
            ("Copiados com outro nome", acting("rename")),
            ("Com erro", number("errors")),
        ],
        (Kind::Restore, true) => vec![
            ("Selecionados", number("selected")),
            ("Copiados", number("copied")),
            ("Pulados", number("skipped")),
            ("Sobrescritos", number("overwritten")),
            ("Copiados com outro nome", number("renamed")),
            ("Com erro", number("errors")),
            ("Bytes copiados", number("bytes")),
        ],
        (Kind::Replica, false) => vec![
            ("Selecionados", number("selected")),
            ("Preservados sem origem", number("preserved")),
            ("Com erro", number("failed")),
        ],
        (Kind::Replica, true) => vec![
            ("Selecionados", number("selected")),
            ("Copiados", number("copied")),
            ("Já iguais", number("skipped")),
            ("Preservados sem origem", number("preserved")),
            ("Com erro", number("failed")),
            ("Bytes copiados", number("bytes")),
        ],
    };
    let listed = answer["errors"].as_vec().map_or(&[][..], Vec::as_slice);
    // A result repeats its items' errors in the list, where a replica does not shorten them.
    let unlisted = items
        .iter()
        .filter_map(|item| item["error"].as_str())
        .filter(|error| {
            !listed
                .iter()
                .filter_map(Yaml::as_str)
                .any(|line| line.starts_with(error))
        });
    let errors: Vec<String> = listed
        .iter()
        .filter_map(Yaml::as_str)
        .chain(unlisted)
        .take(ERRORS_SHOWN)
        .map(str::to_owned)
        .collect();
    let executable = !execute
        && match kind {
            Kind::Restore => status == "planned" && number("selected") > number("errors"),
            // The command line rejects a replica whose plan has errors of its own.
            Kind::Replica => number("selected") > 0 && listed.is_empty() && status != "rejected",
        };
    Some(Report {
        destination: answer["destination"].as_str().map(str::to_owned),
        capped: kind == Kind::Restore && number("selected") >= RESTORE_LIMIT as i64,
        status,
        counts,
        errors,
        executable,
    })
}

#[cfg(test)]
mod tests {
    use super::Report;

    #[test]
    fn planned_and_completed_copies_have_no_normal_status_text() {
        for status in ["planned", "completed"] {
            let report = Report {
                status: status.to_owned(),
                ..Report::default()
            };

            assert_eq!(report.status_text(), None);
        }
        let blocked = Report {
            status: "low_space".to_owned(),
            ..Report::default()
        };
        assert_eq!(
            blocked.status_text(),
            Some("Sem espaço livre suficiente no destino.")
        );
    }
}

/// Runs one step and waits for it. The output goes to a file in the vault's logs, so closing the
/// window does not interrupt a copy.
pub fn run(program: &Path, root: &Path, order: &Order, execute: bool) -> Result<Report, String> {
    let (done, log) =
        runner::launch_command(program, root, order.command(execute), &order.options())
            .map_err(|error| format!("Não foi possível iniciar a linha de comando: {error}."))?;
    let code = done.recv().ok().flatten();
    let mut output = Vec::new();
    File::open(&log)
        .and_then(|file| file.take(ANSWER_LIMIT).read_to_end(&mut output))
        .map_err(|error| format!("Não foi possível ler {}: {error}.", log.display()))?;
    parse(order.kind, execute, &String::from_utf8_lossy(&output)).ok_or_else(|| {
        let code = code.map_or_else(|| "desconhecido".to_owned(), |code| code.to_string());
        format!(
            "A linha de comando não respondeu como esperado (código {code}). Veja {}.",
            log.display()
        )
    })
}
