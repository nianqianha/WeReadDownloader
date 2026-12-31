//! Parse the settings data table without evaluating Lua or reading files.
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum SettingValue {
    Str(String),
    Table(BTreeMap<String, SettingValue>),
}

fn tokenize(text: &str) -> Result<Vec<String>, String> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = i;
            i += 1;
            let mut ok = false;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    ok = true;
                    break;
                }
                i += 1;
            }
            if !ok {
                return Err("Unsupported settings string".into());
            }
            tokens.push(text[start..i].to_string());
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(text[start..i].to_string());
            continue;
        }
        if b"{}[]=,;".contains(&b) {
            tokens.push((b as char).to_string());
            i += 1;
            continue;
        }
        return Err("Unsupported settings syntax".into());
    }
    Ok(tokens)
}

fn parse_string_token(tok: &str) -> Result<String, String> {
    let bytes = tok.as_bytes();
    if bytes.len() < 2 || (bytes[0] != b'"' && bytes[0] != b'\'') {
        return Err("Unsupported settings string".into());
    }
    let quote = bytes[0];
    let inner = &tok[1..tok.len() - 1];
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let esc = chars.next().ok_or("Unsupported settings string")?;
            match esc {
                '\\' => out.push('\\'),
                '\'' => out.push('\''),
                '"' => out.push('"'),
                'a' => out.push('\x07'),
                'b' => out.push('\x08'),
                'f' => out.push('\x0c'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'v' => out.push('\x0b'),
                _ => return Err("Unsupported settings string".into()),
            }
        } else if ch == quote as char {
            return Err("Unsupported settings string".into());
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_table(
    tokens: &[String],
    idx: &mut usize,
    depth: usize,
) -> Result<BTreeMap<String, SettingValue>, String> {
    if depth > 16 {
        return Err("Settings table is too deeply nested".into());
    }
    if tokens.get(*idx).map(|s| s.as_str()) != Some("{") {
        return Err("Malformed settings table".into());
    }
    *idx += 1;
    let mut result = BTreeMap::new();
    while *idx < tokens.len() && tokens[*idx] != "}" {
        let key_tok = tokens.get(*idx).ok_or("Malformed settings table")?;
        let key = if key_tok == "[" {
            *idx += 1;
            let s = parse_string_token(tokens.get(*idx).ok_or("Malformed settings table")?)?;
            *idx += 1;
            if tokens.get(*idx).map(|s| s.as_str()) != Some("]") {
                return Err("Malformed settings table".into());
            }
            *idx += 1;
            s
        } else {
            if !key_tok.chars().enumerate().all(|(i, c)| {
                c == '_' || c.is_ascii_alphanumeric() && (i > 0 || !c.is_ascii_digit())
            }) || key_tok.is_empty()
            {
                return Err("Unsupported settings key".into());
            }
            let k = key_tok.clone();
            *idx += 1;
            k
        };
        if tokens.get(*idx).map(|s| s.as_str()) != Some("=") {
            return Err("Malformed settings table".into());
        }
        *idx += 1;
        let val_tok = tokens.get(*idx).ok_or("Malformed settings table")?;
        let value = if val_tok == "{" {
            SettingValue::Table(parse_table(tokens, idx, depth + 1)?)
        } else {
            let s = parse_string_token(val_tok)?;
            *idx += 1;
            SettingValue::Str(s)
        };
        result.insert(key, value);
        if *idx < tokens.len() && (tokens[*idx] == "," || tokens[*idx] == ";") {
            *idx += 1;
        } else if *idx >= tokens.len() || tokens[*idx] != "}" {
            return Err("Missing settings separator".into());
        }
    }
    if tokens.get(*idx).map(|s| s.as_str()) != Some("}") {
        return Err("Malformed settings table".into());
    }
    *idx += 1;
    Ok(result)
}

pub fn parse_settings_literal(text: &str) -> Result<BTreeMap<String, SettingValue>, String> {
    let tokens = tokenize(text)?;
    let mut idx = 0usize;
    let result = parse_table(&tokens, &mut idx, 0)?;
    if idx != tokens.len() {
        return Err("Unexpected text after settings table".into());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_literals_preserve_escapes_and_last_value() {
        let table = parse_settings_literal(
            r#"{
            -- The same key may be written in either form.
            name = 'old'; ["name"] = "新值",
            nested = { ["a-b"] = 'line\n\'two\'\\', empty = {} },
        }"#,
        )
        .unwrap();
        assert_eq!(table["name"], SettingValue::Str("新值".into()));
        let SettingValue::Table(nested) = &table["nested"] else {
            panic!()
        };
        assert_eq!(nested["a-b"], SettingValue::Str("line\n\'two\'\\".into()));
        assert_eq!(nested["empty"], SettingValue::Table(BTreeMap::new()));
    }

    #[test]
    fn rejects_malformed_or_executable_input() {
        for (input, error) in [
            (r#"{a = '\q'}"#, "Unsupported settings string"),
            ("{a = 'unfinished}", "Unsupported settings string"),
            ("{a = 'a' b = 'b'}", "Missing settings separator"),
            ("{} more", "Unexpected text after settings table"),
            ("{a = true}", "Unsupported settings string"),
            ("{a = f()}", "Unsupported settings syntax"),
            ("{a = 'x' .. 'y'}", "Unsupported settings syntax"),
        ] {
            assert_eq!(parse_settings_literal(input).unwrap_err(), error, "{input}");
        }
    }

    #[test]
    fn nested_tables_stop_at_depth_sixteen() {
        let literal = |n| format!("{}{}{}", "{key=".repeat(n), "{}", "}".repeat(n));
        assert!(parse_settings_literal(&literal(16)).is_ok());
        assert_eq!(
            parse_settings_literal(&literal(17)).unwrap_err(),
            "Settings table is too deeply nested"
        );
    }
}
