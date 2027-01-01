//! Read-only content search through the command line's JSON answer.

use std::ffi::OsString;
use std::path::Path;

use yaml_rust2::Yaml;

use crate::{runner, yaml};

pub(crate) const TOP_K: usize = 10;
const MAX_PAYLOAD_BYTES: usize = 2_500_000;
const MAX_RESULTS: usize = 50;
const MAX_REF_CHARS: usize = 1024;
const MAX_TEXT_CHARS: usize = 100_000;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SearchHit {
    pub title: String,
    pub kind: &'static str,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SearchIndex {
    #[default]
    Ready,
    Missing,
    Disabled,
    Unavailable,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SearchData {
    pub hits: Vec<SearchHit>,
    pub index: SearchIndex,
}

pub(crate) fn search_arguments(query: &str) -> Vec<OsString> {
    vec![
        "--top-k".into(),
        TOP_K.to_string().into(),
        "--".into(),
        query.into(),
    ]
}

pub(crate) fn read_search(program: &Path, root: &Path, query: &str) -> Result<SearchData, String> {
    let output = runner::run_capture(program, root, "semantic-search", &search_arguments(query))
        .map_err(|_| "Não foi possível buscar no conteúdo do cofre.".to_owned())?;
    if !output.status.success() {
        return Err("Não foi possível buscar no conteúdo do cofre.".to_owned());
    }
    if output.stdout.len() > MAX_PAYLOAD_BYTES {
        return Err("A resposta da busca ultrapassa o limite permitido.".to_owned());
    }
    let payload = String::from_utf8(output.stdout)
        .map_err(|_| "A resposta da busca não está em UTF-8 válido.".to_owned())?;
    parse_search_payload(&payload)
}

pub(crate) fn parse_search_payload(payload: &str) -> Result<SearchData, String> {
    let value = yaml::load_json(payload)
        .ok_or_else(|| "A resposta da busca não contém JSON válido.".to_owned())?;
    let status = value["status"]
        .as_str()
        .ok_or_else(|| "A resposta da busca não tem situação.".to_owned())?;
    if !matches!(status, "results" | "no_results") {
        return Err("A situação da busca não é conhecida.".to_owned());
    }
    let index = match value["index_status"].as_str() {
        Some("ready") => SearchIndex::Ready,
        Some("missing") => SearchIndex::Missing,
        Some("disabled") => SearchIndex::Disabled,
        Some("unavailable") => SearchIndex::Unavailable,
        _ => return Err("A resposta da busca não diz se o índice está pronto.".to_owned()),
    };
    let results = value["results"]
        .as_vec()
        .ok_or_else(|| "A resposta da busca não contém resultados.".to_owned())?;
    if results.len() > MAX_RESULTS {
        return Err("A resposta da busca contém resultados demais.".to_owned());
    }
    if (status == "results") != !results.is_empty() {
        return Err("A resposta da busca contradiz a própria situação.".to_owned());
    }
    if !results.is_empty() && index != SearchIndex::Ready {
        return Err("A resposta da busca traz resultados sem um índice pronto.".to_owned());
    }
    let hits = results
        .iter()
        .map(search_hit)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(SearchData { hits, index })
}

fn search_hit(value: &Yaml) -> Result<SearchHit, String> {
    let source_ref = value["source_ref"]
        .as_str()
        .filter(|text| !text.is_empty() && text.chars().count() <= MAX_REF_CHARS)
        .ok_or_else(|| "Um resultado da busca não tem origem.".to_owned())?;
    let text = value["text"]
        .as_str()
        .filter(|text| text.chars().count() <= MAX_TEXT_CHARS)
        .ok_or_else(|| "Um resultado da busca não tem texto.".to_owned())?;
    let metadata = &value["metadata"];
    let meta = |key: &str| {
        metadata[key]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let kind = hit_kind(source_ref, metadata);
    let title = meta("filename")
        .or_else(|| meta("subject"))
        .filter(|text| text.chars().count() <= MAX_REF_CHARS)
        .map(str::to_owned)
        .unwrap_or_else(|| kind.to_owned());
    Ok(SearchHit {
        title,
        kind,
        text: text.to_owned(),
    })
}

fn hit_kind(source_ref: &str, metadata: &Yaml) -> &'static str {
    if source_ref.starts_with("gmail:") {
        "E-mail"
    } else if source_ref.starts_with("photos://") {
        if metadata["media_type"].as_str() == Some("video") {
            "Vídeo"
        } else {
            "Foto"
        }
    } else if source_ref.starts_with("attachments://") {
        "Anexo"
    } else {
        "Arquivo"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{"status":"results","embedding_status":"disabled","index_status":"ready","fallback_reason":"","warnings":[],"results":[
        {"source_ref":"file:17","chunk_id":"chunk-000002","score":0.84,"evidence":"lexical","lexical_score":0.5,"vector_score":null,"text":"A domestic feline rests near the window.","metadata":{"filename":"notes.txt","source_kind":"file"}},
        {"source_ref":"gmail:abc","chunk_id":"chunk-000000","score":0.4,"evidence":"lexical","text":"Assunto do e-mail","metadata":{"subject":"Fatura de março"}},
        {"source_ref":"photos://4","chunk_id":"chunk-000000","score":0.3,"evidence":"lexical","text":"Texto reconhecido na foto","metadata":{"media_type":"video"}}
    ]}"#;

    #[test]
    fn search_payload_keeps_only_plain_titles_and_text() {
        let data = parse_search_payload(FIXTURE).expect("valid search payload");

        assert_eq!(data.index, SearchIndex::Ready);
        assert_eq!(data.hits.len(), 3);
        assert_eq!(
            (
                &data.hits[0].title[..],
                data.hits[0].kind,
                &data.hits[0].text[..]
            ),
            (
                "notes.txt",
                "Arquivo",
                "A domestic feline rests near the window."
            )
        );
        assert_eq!(
            (&data.hits[1].title[..], data.hits[1].kind),
            ("Fatura de março", "E-mail")
        );
        assert_eq!(
            (&data.hits[2].title[..], data.hits[2].kind),
            ("Vídeo", "Vídeo")
        );
        for (status, index) in [
            ("ready", SearchIndex::Ready),
            ("disabled", SearchIndex::Disabled),
            ("missing", SearchIndex::Missing),
            ("unavailable", SearchIndex::Unavailable),
        ] {
            let data = parse_search_payload(&format!(
                r#"{{"status":"no_results","index_status":"{status}","results":[]}}"#
            ))
            .expect("valid index status payload");
            assert!(data.hits.is_empty());
            assert_eq!(data.index, index);
        }
    }

    #[test]
    fn search_payload_rejects_contradictions_and_malformed_entries() {
        for payload in [
            r#"{"status":"no_results","results":[]}"#,
            r#"{"status":"no_results","index_status":"unknown","results":[]}"#,
            r#"{"status":"results","index_status":"disabled","results":[{"source_ref":"file:1","text":"x"}]}"#,
            r#"{"status":"results","index_status":"missing","results":[{"source_ref":"file:1","text":"x"}]}"#,
            r#"{"status":"results","index_status":"unavailable","results":[{"source_ref":"file:1","text":"x"}]}"#,
            r#"{"status":"results","index_status":"ready","results":[]}"#,
            r#"{"status":"no_results","index_status":"ready","results":[{"source_ref":"file:1","text":"x"}]}"#,
            r#"{"status":"done","index_status":"ready","results":[]}"#,
            r#"{"status":"results","index_status":"ready","results":{}}"#,
            r#"{"status":"results","index_status":"ready","results":[{"source_ref":"file:1","text":1}]}"#,
            r#"{"status":"results","index_status":"ready","results":[{"source_ref":"","text":"x"}]}"#,
            r#"{"status":"results","index_status":"ready","results":[{"source_ref":"file:1"}]}"#,
        ] {
            assert!(
                parse_search_payload(payload).is_err(),
                "invalid payload accepted: {payload}"
            );
        }
    }

    #[test]
    fn search_arguments_keep_a_query_that_looks_like_an_option() {
        let arguments = search_arguments("--root another");
        let shown: Vec<String> = arguments
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert_eq!(shown, ["--top-k", "10", "--", "--root another"]);
    }
}
