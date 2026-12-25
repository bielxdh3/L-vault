//! The one way YAML and JSON from a vault are loaded: the vault may come from someone else.
//!
//! Anchors and aliases can grow a small file without bound and deep nesting can exhaust the stack.
//! The product writes neither, so the events are checked first and such a text is not loaded.

use yaml_rust2::parser::{Event, Parser, Tag};
use yaml_rust2::scanner::TScalarStyle;
use yaml_rust2::yaml::Hash;
use yaml_rust2::{Yaml, YamlLoader};

const DEPTH_LIMIT: usize = 32;

/// One document read as the product reads `config.yaml`, with PyYAML's YAML 1.1: plain words are
/// booleans or numbers, quoted ones stay text and the last of repeated keys wins. No document is
/// `Null`. The standard `!!` tags of `safe_load` are followed. `None` for what `load` refuses, more
/// than one document, merge keys, any other tag and a value its tag does not fit.
pub(crate) fn load_config(text: &str) -> Option<Yaml> {
    // The events are checked first, which bounds the recursion below.
    check(text)?;
    let mut parser = Parser::new_from_str(text);
    let mut document = None;
    loop {
        match parser.next_token().ok()?.0 {
            Event::StreamEnd => return Some(document.unwrap_or(Yaml::Null)),
            Event::StreamStart | Event::DocumentStart | Event::DocumentEnd => {}
            _ if document.is_some() => return None,
            first => document = Some(node(first, &mut parser)?),
        }
    }
}

// The standard type a tag names: `""` for no tag or the plain `!`, `None` for any other tag.
fn standard(tag: Option<&Tag>) -> Option<&str> {
    match tag {
        None => Some(""),
        Some(tag) if tag.handle.is_empty() && tag.suffix == "!" => Some(""),
        Some(tag) if tag.handle == "tag:yaml.org,2002:" => Some(&tag.suffix),
        Some(_) => None,
    }
}

// A scalar with a standard tag, converted as `safe_load` converts it.
fn tagged(kind: &str, text: String) -> Option<Yaml> {
    match kind {
        // Text is what the screen shows for a date or for binary data.
        "str" | "timestamp" | "binary" => Some(Yaml::String(text)),
        "null" => Some(Yaml::Null),
        "bool" => match text.to_ascii_lowercase().as_str() {
            "yes" | "true" | "on" => Some(Yaml::Boolean(true)),
            "no" | "false" | "off" => Some(Yaml::Boolean(false)),
            _ => None,
        },
        "int" => integer(text.trim()).map(Yaml::Integer),
        "float" => {
            let digits = text.trim().replace('_', "").to_ascii_lowercase();
            let number = match digits.as_str() {
                ".inf" | "+.inf" => f64::INFINITY,
                "-.inf" => f64::NEG_INFINITY,
                ".nan" => f64::NAN,
                _ => digits.parse().ok()?,
            };
            Some(Yaml::Real(printed(number)))
        }
        _ => None,
    }
}

fn node(event: Event, parser: &mut Parser<std::str::Chars<'_>>) -> Option<Yaml> {
    match event {
        Event::Scalar(text, style, _, tag) => match standard(tag.as_ref())? {
            "" if style == TScalarStyle::Plain => plain(text),
            "" => Some(Yaml::String(text)),
            kind => tagged(kind, text),
        },
        Event::SequenceStart(_, tag)
            if matches!(standard(tag.as_ref())?, "" | "seq" | "omap" | "pairs") =>
        {
            let mut items = Vec::new();
            loop {
                match parser.next_token().ok()?.0 {
                    Event::SequenceEnd => return Some(Yaml::Array(items)),
                    next => items.push(node(next, parser)?),
                }
            }
        }
        Event::MappingStart(_, tag) if matches!(standard(tag.as_ref())?, "" | "map" | "set") => {
            let mut hash = Hash::new();
            loop {
                let key = match parser.next_token().ok()?.0 {
                    Event::MappingEnd => return Some(Yaml::Hash(hash)),
                    next => node(next, parser)?,
                };
                if key.as_str() == Some("<<") {
                    return None;
                }
                let value = node(parser.next_token().ok()?.0, parser)?;
                hash.replace(key, value);
            }
        }
        _ => None,
    }
}

// How PyYAML resolves a scalar written without quotes.
fn plain(text: String) -> Option<Yaml> {
    Some(match text.as_str() {
        "" | "~" | "null" | "Null" | "NULL" => Yaml::Null,
        "yes" | "Yes" | "YES" | "true" | "True" | "TRUE" | "on" | "On" | "ON" => {
            Yaml::Boolean(true)
        }
        "no" | "No" | "NO" | "false" | "False" | "FALSE" | "off" | "Off" | "OFF" => {
            Yaml::Boolean(false)
        }
        _ => match integer(&text) {
            Some(number) => Yaml::Integer(number),
            None => match decimal(&text) {
                Some(real) => Yaml::Real(real),
                None => Yaml::String(text),
            },
        },
    })
}

// Binary, octal with a leading zero, decimal, hexadecimal and base 60 (`12:30` is 750).
fn integer(text: &str) -> Option<i64> {
    let (sign, digits) = match text.as_bytes().first()? {
        b'-' => (-1, &text[1..]),
        b'+' => (1, &text[1..]),
        _ => (1, text),
    };
    if !digits.starts_with(|first: char| first.is_ascii_digit()) {
        return None;
    }
    let radix = |digits: &str, radix| {
        let digits = digits.replace('_', "");
        if digits.starts_with(['+', '-']) {
            return None;
        }
        i64::from_str_radix(&digits, radix).ok()
    };
    let number = if digits == "0" {
        0
    } else if let Some(binary) = digits.strip_prefix("0b") {
        radix(binary, 2)?
    } else if let Some(hexadecimal) = digits.strip_prefix("0x") {
        radix(hexadecimal, 16)?
    } else if let Some(octal) = digits.strip_prefix('0') {
        radix(octal, 8)?
    } else if digits.contains(':') {
        let mut parts = digits.split(':');
        let mut total = radix(parts.next()?, 10)?;
        for part in parts {
            if part.is_empty() || part.len() > 2 || part.contains('_') {
                return None;
            }
            let part = radix(part, 10).filter(|part| *part < 60)?;
            total = total.checked_mul(60)?.checked_add(part)?;
        }
        total
    } else {
        radix(digits, 10)?
    };
    Some(sign * number)
}

// A number with a decimal point, written as Python prints it.
fn decimal(text: &str) -> Option<String> {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if !unsigned.starts_with(|first: char| first.is_ascii_digit() || first == '.')
        || !unsigned.contains('.')
    {
        return None;
    }
    text.replace('_', "").parse().ok().map(printed)
}

fn printed(number: f64) -> String {
    if number.fract() == 0.0 {
        format!("{number:.1}")
    } else {
        number.to_string()
    }
}

/// `None` when the text is not valid, uses an anchor or an alias, or nests too deep.
pub(crate) fn load(text: &str) -> Option<Vec<Yaml>> {
    check(text)?;
    YamlLoader::load_from_str(text).ok()
}

fn check(text: &str) -> Option<()> {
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
    Some(())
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
    fn config_scalars_are_read_as_the_product_reads_them() {
        for (text, expected) in [
            ("off", Yaml::Boolean(false)),
            ("True", Yaml::Boolean(true)),
            ("'no'", Yaml::String("no".to_owned())),
            ("", Yaml::Null),
            ("~", Yaml::Null),
            ("12:30", Yaml::Integer(750)),
            ("02:00", Yaml::String("02:00".to_owned())),
            ("010", Yaml::Integer(8)),
            ("0x1F", Yaml::Integer(31)),
            ("8_787", Yaml::Integer(8787)),
            ("-5", Yaml::Integer(-5)),
            ("1.50", Yaml::Real("1.5".to_owned())),
            ("2.0", Yaml::Real("2.0".to_owned())),
            ("127.0.0.1", Yaml::String("127.0.0.1".to_owned())),
            ("!!str 5", Yaml::String("5".to_owned())),
        ] {
            assert_eq!(load_config(text), Some(expected), "{text}");
        }
        for (text, expected) in [
            ("!!int 9000", Yaml::Integer(9000)),
            ("!!int '12:30'", Yaml::Integer(750)),
            ("!!bool 'Yes'", Yaml::Boolean(true)),
            ("!!bool off", Yaml::Boolean(false)),
            ("!!float 3", Yaml::Real("3.0".to_owned())),
            ("!!null x", Yaml::Null),
            (
                "!!timestamp 2020-01-01",
                Yaml::String("2020-01-01".to_owned()),
            ),
            ("! 12", Yaml::Integer(12)),
            ("!!seq [1]", Yaml::Array(vec![Yaml::Integer(1)])),
        ] {
            assert_eq!(load_config(text), Some(expected), "{text}");
        }
        let map = load_config("!!map {port: !!int 9000, on: !!bool true}").expect("tags");
        assert_eq!(map["port"], Yaml::Integer(9000));
        for text in [
            "!!int many",
            "!!bool 1",
            "!!int [1]",
            "!!seq {a: 1}",
            "!!python/name:os.system x",
            "!str x",
            "%TAG !! tag:example.com,2000:\n---\n!!int 1",
        ] {
            assert_eq!(load_config(text), None, "{text}");
        }
        let last = load_config("a: 1\na: 2").expect("repeated keys");
        assert_eq!(last["a"], Yaml::Integer(2));
        for text in [
            "a: &x 1",
            "<<: {a: 1}",
            "a: 1\n---\nb: 2",
            "a: !custom 1",
            "a: [",
        ] {
            assert_eq!(load_config(text), None, "{text}");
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
