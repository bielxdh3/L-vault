//! Maintenance and automation routines of the `localvault` command line. Each one keeps its own
//! checks, lock and records there; this module starts it and reads the end of what it printed.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use crate::{runner, yaml};

// What is shown of the output; the whole of it stays in the log.
const TAIL_BYTES: u64 = 64 * 1024;
const TAIL_LINES: usize = 40;
const MISMATCHES_SHOWN: usize = 20;

#[derive(Debug, Eq, PartialEq)]
pub struct Task {
    pub group: &'static str,
    pub label: &'static str,
    pub detail: &'static str,
    pub command: &'static str,
    pub flags: &'static [&'static str],
    /// The command line takes no `--root` for it.
    pub rootless: bool,
}

const fn task(
    group: &'static str,
    label: &'static str,
    command: &'static str,
    detail: &'static str,
) -> Task {
    Task {
        group,
        label,
        detail,
        command,
        flags: &[],
        rootless: false,
    }
}

const INTEGRITY: &str = "Integridade e recuperação";
const SOURCES: &str = "Fontes e importação";
const GMAIL: &str = "Gmail";
const MEDIA: &str = "Fotos, vídeos e busca";
const AUTOMATION: &str = "Tarefas agendadas";

/// In screen order; the tasks of a group are together.
pub const TASKS: [Task; 17] = [
    task(
        INTEGRITY,
        "Testar recuperação do cofre",
        "recovery-drill",
        "Restaura uma amostra do cofre em uma pasta temporária e confere os arquivos.",
    ),
    Task {
        rootless: true,
        ..task(
            INTEGRITY,
            "Testar o mecanismo de recuperação",
            "recovery-test",
            "Ensaio com arquivos de exemplo; não lê o cofre.",
        )
    },
    task(
        INTEGRITY,
        "Limpar o índice de arquivos ausentes",
        "repair-index",
        "Remove do índice o que não está mais no disco. Confira antes se os discos estão ligados.",
    ),
    task(
        INTEGRITY,
        "Relatar duplicados",
        "dedupe",
        "Gera o relatório de arquivos repetidos. Não apaga nada.",
    ),
    task(
        SOURCES,
        "Copiar das fontes configuradas",
        "sync-sources",
        "Copia os arquivos reconhecidos das pastas de origem.",
    ),
    task(
        SOURCES,
        "Buscar Takeout nas fontes",
        "auto-takeout",
        "Move os ZIPs válidos do Google Takeout das fontes e importa cada um uma vez.",
    ),
    task(
        SOURCES,
        "Importar Takeout de fotos e Gmail",
        "ingest-takeout",
        "Importa o que está na caixa de entrada do Takeout.",
    ),
    task(
        SOURCES,
        "Abrir as caixas de entrada",
        "open-inboxes",
        "Abre no Explorador as pastas onde colocar arquivos para importar.",
    ),
    task(
        GMAIL,
        "Auditar duplicados do Gmail",
        "gmail-dedupe-audit",
        "Gera um relatório de mensagens repetidas e órfãs. Não apaga nada.",
    ),
    task(
        GMAIL,
        "Renomear arquivos de e-mail",
        "rename-gmail-files",
        "Dá nomes legíveis aos arquivos .eml já importados.",
    ),
    task(
        GMAIL,
        "Encerrar execuções travadas do Gmail",
        "gmail-repair-runs",
        "Marca como aviso as execuções paradas há mais de seis horas.",
    ),
    task(
        MEDIA,
        "Indexar mídia já presente",
        "scan-media",
        "Registra fotos e vídeos que já estão nas pastas do cofre.",
    ),
    task(
        MEDIA,
        "Atualizar o índice de busca",
        "semantic-index",
        "Reconstrói os índices de texto, OCR e transcrição habilitados na configuração.",
    ),
    task(
        AUTOMATION,
        "Listar tarefas agendadas",
        "schedule-list",
        "Mostra as tarefas do L-Vault registradas no Windows.",
    ),
    task(
        AUTOMATION,
        "Gerar os scripts de agendamento",
        "schedule",
        "Escreve os scripts no cofre para revisão; não registra nada.",
    ),
    Task {
        flags: &["--yes"],
        ..task(
            AUTOMATION,
            "Instalar tarefas agendadas",
            "schedule-install",
            "Registra no Windows as tarefas da configuração. Exige abrir o L-Vault como \
             administrador.",
        )
    },
    Task {
        flags: &["--yes"],
        ..task(
            AUTOMATION,
            "Remover tarefas agendadas",
            "schedule-remove",
            "Retira do Windows as tarefas do L-Vault. Pode exigir abrir como administrador.",
        )
    },
];

// Not in `TASKS`: each needs something chosen on its own screen.

/// Deletes one stored file; `delete_arguments` names it.
pub const DELETE: Task = Task {
    flags: &["--yes"],
    ..task(
        MEDIA,
        "Excluir arquivo do cofre",
        "delete-file",
        "Apaga o arquivo selecionado e o retira do índice. Para um e-mail, também apaga o texto, o HTML e os anexos não compartilhados. Arquivos compartilhados permanecem. Não há como desfazer.",
    )
};

/// Checks what one daily backup sealed; `verify_arguments` names the run.
pub const VERIFY: Task = task(
    INTEGRITY,
    "Verificar manifesto do backup",
    "verify-backup-manifest",
    "Confere os arquivos registrados naquele backup. Não altera nada.",
);

// A manifest with thousands of mismatches answers in one long line.
const ANSWER_LIMIT: u64 = 32 * 1024 * 1024;

/// The path goes exactly as the index records it, after `--` so it is never read as an option.
pub fn delete_arguments(stored: &str) -> Vec<OsString> {
    vec!["--".into(), stored.into()]
}

/// The run number and the optional digest, as typed.
pub fn verify_arguments(run: &str, sha256: &str) -> Result<Vec<OsString>, &'static str> {
    let run = run.trim();
    if !run.parse::<i64>().is_ok_and(|number| number > 0) {
        return Err("O número do backup é um inteiro positivo.");
    }
    let sha256 = sha256.trim();
    let mut arguments = Vec::new();
    if !sha256.is_empty() {
        if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("O SHA-256 tem 64 caracteres, de 0 a 9 e de A a F.");
        }
        arguments.extend(["--sha256".into(), sha256.into()]);
    }
    arguments.push(run.into());
    Ok(arguments)
}

/// The command line's JSON answer to a manifest check, in words.
pub fn verify_summary(output: &str) -> Option<String> {
    let answer = output.lines().rev().find_map(|line| {
        let line = line.trim();
        if !line.starts_with('{') {
            return None;
        }
        yaml::load_json(line).filter(|answer| answer["status"].as_str().is_some())
    })?;
    if let Some(error) = answer["error"].as_str() {
        return Some(match error {
            "manifest_not_found" => "Este backup não tem manifesto registrado.".to_owned(),
            "manifest_digest_mismatch" => "O manifesto não confere com o SHA-256.".to_owned(),
            "catalog_unavailable" => "Não foi possível ler o índice do cofre.".to_owned(),
            other => format!("Não foi possível verificar ({other})."),
        });
    }
    let objects = answer["objects"].as_i64()?;
    let mismatches = answer["mismatches"].as_vec()?;
    let digest = answer["sha256"].as_str().unwrap_or("não informado");
    let mut summary = if mismatches.is_empty() && answer["status"].as_str() == Some("ok") {
        format!("Manifesto conferido: {objects} arquivo(s), todos iguais.")
    } else {
        format!("{} de {objects} arquivo(s) não conferem.", mismatches.len())
    };
    for item in mismatches.iter().take(MISMATCHES_SHOWN) {
        summary.push_str(&format!(
            "\nItem {}: {}",
            item["id"].as_i64().unwrap_or(0),
            item["reason"].as_str().unwrap_or("motivo desconhecido")
        ));
    }
    summary.push_str(&format!("\nSHA-256 do manifesto: {digest}"));
    Some(summary)
}

/// How a routine ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Outcome {
    pub code: Option<i32>,
    /// The last lines it printed.
    pub output: String,
    /// Empty when a short read-only command was captured without a vault log.
    pub log: PathBuf,
}

/// Runs one routine and waits for it. The output goes to a file in the vault's logs, so closing
/// the window does not interrupt it.
pub fn run(
    program: &Path,
    root: &Path,
    task: &Task,
    arguments: &[OsString],
) -> Result<Outcome, String> {
    let mut options: Vec<OsString> = task.flags.iter().map(OsString::from).collect();
    options.extend_from_slice(arguments);
    if task.command == "data-clone-status" {
        let captured = runner::run_capture(program, root, task.command, &options)
            .map_err(|error| format!("Não foi possível iniciar a linha de comando: {error}."))?;
        let mut output = String::from_utf8_lossy(&captured.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&captured.stderr);
        if !stderr.is_empty() {
            if !output.is_empty() {
                output.push('\n');
            }
            output.push_str(&stderr);
        }
        return Ok(Outcome {
            code: captured.status.code(),
            output,
            log: PathBuf::new(),
        });
    }
    let started = if task.rootless {
        runner::launch_rootless(program, root, task.command)
    } else {
        runner::launch_command(program, root, task.command, &options)
    };
    let (done, log) = started
        .map_err(|error| format!("Não foi possível iniciar a linha de comando: {error}."))?;
    let code = done.recv().ok().flatten();
    let unreadable = |error: io::Error| format!("Não foi possível ler {}: {error}.", log.display());
    let summary = if task.command == VERIFY.command {
        let mut answer = Vec::new();
        File::open(&log)
            .and_then(|file| file.take(ANSWER_LIMIT).read_to_end(&mut answer))
            .map_err(unreadable)?;
        verify_summary(&String::from_utf8_lossy(&answer))
    } else {
        None
    };
    let output = match summary {
        Some(summary) => summary,
        None => tail(&log).map_err(unreadable)?,
    };
    Ok(Outcome {
        code,
        output,
        log,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_data_clone_status_does_not_leave_a_log_in_the_vault() {
        let root = std::env::temp_dir().join(format!(
            "lvault-data-clone-status-log-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("db")).expect("create synthetic vault");
        std::fs::write(root.join("db/localvault.sqlite"), "").expect("create synthetic index");
        let task = Task {
            group: "Clone de dados",
            label: "Operação do clone de dados",
            detail: "Consulta de estado",
            command: "data-clone-status",
            flags: &[],
            rootless: false,
        };

        assert!(run(&root.join("missing-localvault.exe"), &root, &task, &[]).is_err());
        assert!(!root.join("logs").exists());

        std::fs::remove_dir_all(root).expect("remove synthetic vault");
    }
}

fn tail(log: &Path) -> io::Result<String> {
    let mut file = File::open(log)?;
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(TAIL_BYTES)))?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.trim_end().lines().collect();
    Ok(lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n"))
}
