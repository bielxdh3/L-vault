//! Gmail OAuth desktop-client setup from the Configuração screen.
//!
//! The secret goes to the command line through standard input, never in the process arguments,
//! and the written credential file is never read back by the desktop.

use std::ffi::OsString;
use std::path::Path;

use crate::runner;
use crate::settings::json_string;

const COMMAND: &str = "write-gmail-oauth";
const OPTIONS: [&str; 1] = ["--from-stdin"];
const FIELD_LIMIT: usize = 4096;

#[derive(Clone, Default)]
pub(crate) struct OAuthDraft {
    pub(crate) client_id: String,
    pub(crate) client_secret: String,
    pub(crate) project_id: String,
}

impl OAuthDraft {
    pub(crate) fn problem(&self) -> Option<&'static str> {
        let client_id = self.client_id.trim();
        let secret = self.client_secret.trim();
        let project_id = self.project_id.trim();
        if [client_id, secret, project_id]
            .iter()
            .any(|value| value.chars().count() > FIELD_LIMIT)
        {
            return Some("Os dados OAuth são longos demais.");
        }
        if !client_id.ends_with(".apps.googleusercontent.com") {
            return Some("O Client ID deve terminar em .apps.googleusercontent.com.");
        }
        if secret.chars().count() < 20 || !secret.starts_with("GOCSPX-") {
            return Some("O Client Secret deve começar com GOCSPX- e ter ao menos 20 caracteres.");
        }
        None
    }

    pub(crate) fn input_json(&self) -> Result<String, &'static str> {
        if let Some(problem) = self.problem() {
            return Err(problem);
        }
        let mut output = String::from("{\"client_id\":");
        json_string(&mut output, self.client_id.trim());
        output.push_str(",\"client_secret\":");
        json_string(&mut output, self.client_secret.trim());
        output.push_str(",\"project_id\":");
        json_string(&mut output, self.project_id.trim());
        output.push('}');
        Ok(output)
    }
}

fn arguments() -> Vec<OsString> {
    OPTIONS.iter().map(OsString::from).collect()
}

pub(crate) fn write_gmail_oauth(
    program: &Path,
    root: &Path,
    draft: &OAuthDraft,
) -> Result<(), String> {
    let input = draft.input_json().map_err(str::to_owned)?;
    let output = runner::run_capture_stdin(program, root, COMMAND, &arguments(), input.as_bytes());
    match output {
        Ok(output) if output.status.success() => Ok(()),
        _ => Err("Não foi possível salvar as credenciais OAuth do Gmail.".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> OAuthDraft {
        OAuthDraft {
            client_id: " synthetic-client.apps.googleusercontent.com ".to_owned(),
            client_secret: " GOCSPX-synthetic-client-secret ".to_owned(),
            project_id: " synthetic-project ".to_owned(),
        }
    }

    #[test]
    fn oauth_draft_builds_trimmed_json_for_valid_credentials() {
        assert_eq!(valid().problem(), None);
        assert_eq!(
            valid().input_json().expect("valid OAuth input"),
            r#"{"client_id":"synthetic-client.apps.googleusercontent.com","client_secret":"GOCSPX-synthetic-client-secret","project_id":"synthetic-project"}"#
        );
    }

    #[test]
    fn oauth_draft_rejects_invalid_or_oversized_credentials() {
        for draft in [
            OAuthDraft {
                client_id: "synthetic-client".to_owned(),
                ..valid()
            },
            OAuthDraft {
                client_secret: "GOCSPX-short".to_owned(),
                ..valid()
            },
            OAuthDraft {
                client_secret: "synthetic-secret-that-is-long-enough".to_owned(),
                ..valid()
            },
            OAuthDraft {
                project_id: "x".repeat(FIELD_LIMIT + 1),
                ..valid()
            },
            OAuthDraft {
                client_id: format!("{}.apps.googleusercontent.com", "\"".repeat(FIELD_LIMIT)),
                ..valid()
            },
        ] {
            assert!(draft.input_json().is_err());
        }
    }

    #[test]
    fn oauth_command_uses_standard_input_only_for_the_secret() {
        assert_eq!(arguments(), [OsString::from("--from-stdin")]);
        let root = std::env::temp_dir().join(format!("lvault-oauth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create disposable root");
        assert!(write_gmail_oauth(&root.join("missing-localvault.exe"), &root, &valid()).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
