//! Maintenance and automation routines of the `localvault` command line. Each one keeps its own
//! checks, lock and records there; this module starts it and reads the end of what it printed.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use crate::runner;

// What is shown of the output; the whole of it stays in the log.
const TAIL_BYTES: u64 = 64 * 1024;
const TAIL_LINES: usize = 40;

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

/// How a routine ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Outcome {
    pub code: Option<i32>,
    /// The last lines it printed.
    pub output: String,
    pub log: PathBuf,
}

/// Runs one routine and waits for it. The output goes to a file in the vault's logs, so closing
/// the window does not interrupt it.
pub fn run(program: &Path, root: &Path, task: &Task) -> Result<Outcome, String> {
    let started = if task.rootless {
        runner::launch_rootless(program, root, task.command)
    } else {
        let flags: Vec<OsString> = task.flags.iter().map(OsString::from).collect();
        runner::launch_command(program, root, task.command, &flags)
    };
    let (done, log) = started
        .map_err(|error| format!("Não foi possível iniciar a linha de comando: {error}."))?;
    let code = done.recv().ok().flatten();
    let output =
        tail(&log).map_err(|error| format!("Não foi possível ler {}: {error}.", log.display()))?;
    Ok(Outcome { code, output, log })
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
