//! The one way YAML and JSON from a vault are loaded: the vault may come from someone else.
//!
//! Anchors and aliases can grow a small file without bound and deep nesting can exhaust the stack.
//! The product writes neither, so the events are checked first and such a text is not loaded.

use yaml_rust2::parser::{Event, Parser};
use yaml_rust2::{Yaml, YamlLoader};

const DEPTH_LIMIT: usize = 32;

/// `None` when the text is not valid, uses an anchor or an alias, or nests too deep.
pub(crate) fn load(text: &str) -> Option<Vec<Yaml>> {
    let mut parser = Parser::new_from_str(text);
    let mut depth = 0_usize;
    loop {
        // One event at a time, which does not recurse however deep the text goes.
        match parser.next_token().ok()?.0 {
            Event::StreamEnd => break,
            Event::Alias(_) => return None,
            Event::Scalar(_, _, anchor, _) if anchor > 0 => return None,
            Event::SequenceStart(anchor, _) | Event::MappingStart(anchor, _) => {
                depth += 1;
                if anchor > 0 || depth > DEPTH_LIMIT {
                    return None;
                }
            }
            Event::SequenceEnd | Event::MappingEnd => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    YamlLoader::load_from_str(text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_aliases_and_deep_nesting_are_refused() {
        for text in [
            "a: &x 1".to_owned(),
            "a: &x [1]\nb: *x".to_owned(),
            "base: &b {c: 1}\nd: {<<: *b}".to_owned(),
            "[".repeat(100_000),
            format!("{}{}", "[".repeat(33), "]".repeat(33)),
            format!("{}x", "- ".repeat(100_000)),
        ] {
            assert!(load(&text).is_none(), "{:.40}", text);
        }
    }

    #[test]
    fn what_the_product_writes_is_loaded() {
        let nested = format!("{}{}", "[".repeat(32), "]".repeat(32));
        for text in [
            "",
            "# only a comment\n",
            "viewer:\n  port: 8787\n  note: 'a & b * c'\n",
            r#"{"status": "ok", "files": [{"path": "a"}]}"#,
            nested.as_str(),
        ] {
            assert!(load(text).is_some(), "{text}");
        }
    }
}
