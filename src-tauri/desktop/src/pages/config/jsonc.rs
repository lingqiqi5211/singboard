//! JSONC source ranges for editing one module without rewriting the other modules.

use std::ops::Range;

use serde_json::Value;

pub const MODULES: &[&str] = &[
    "log",
    "dns",
    "inbounds",
    "outbounds",
    "route",
    "experimental",
    "ntp",
    "certificate",
    "endpoints",
    "services",
];

#[derive(Clone)]
struct Token {
    kind: u8,
    span: Range<usize>,
}

struct Source {
    tokens: Vec<Token>,
    value: Value,
}

impl Source {
    fn parse(text: &str) -> Result<Self, String> {
        let bytes = text.as_bytes();
        let mut cleaned = bytes.to_vec();
        let mut tokens = Vec::new();
        let mut i = 0;
        if text.starts_with('\u{feff}') {
            cleaned[..3].fill(b' ');
            i = 3;
        }
        while i < bytes.len() {
            let kind = bytes[i];
            let start = i;
            i += 1;
            match kind {
                b' ' | b'\t' | b'\r' | b'\n' => continue,
                b'"' => {
                    while i < bytes.len() {
                        let byte = bytes[i];
                        i += 1;
                        if byte == b'"' {
                            break;
                        }
                        if byte == b'\\' && i < bytes.len() {
                            i += 1;
                        }
                    }
                }
                b'/' if bytes.get(i) == Some(&b'/') => {
                    while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                        i += 1;
                    }
                    cleaned[start..i].fill(b' ');
                }
                b'/' if bytes.get(i) == Some(&b'*') => {
                    let end = text[(i + 1)..]
                        .find("*/")
                        .map(|offset| i + offset + 3)
                        .ok_or("块注释缺少结束符 */")?;
                    i = end;
                    for byte in &mut cleaned[start..i] {
                        if !matches!(*byte, b'\r' | b'\n') {
                            *byte = b' ';
                        }
                    }
                }
                b'{' | b'}' | b'[' | b']' | b',' | b':' => {}
                _ => {
                    while i < bytes.len() && !b" \t\r\n{}[],:\"/".contains(&bytes[i]) {
                        i += 1;
                    }
                }
            }
            tokens.push(Token {
                kind,
                span: start..i,
            });
        }
        // Remove optional trailing commas from the parse input, retaining byte positions.
        let mut previous: Option<&Token> = None;
        let mut before_previous: Option<&Token> = None;
        for token in tokens.iter().filter(|token| token.kind != b'/') {
            if matches!(token.kind, b']' | b'}')
                && let Some(comma) = previous.filter(|p| p.kind == b',')
                && before_previous.is_some_and(|p| !b"{[,".contains(&p.kind))
            {
                cleaned[comma.span.start] = b' ';
            }
            before_previous = previous;
            previous = Some(token);
        }
        let value = serde_json::from_slice(&cleaned).map_err(|error| error.to_string())?;
        Ok(Self { tokens, value })
    }

    fn members(&self, text: &str) -> Vec<(String, Range<usize>)> {
        let mut tokens = self
            .tokens
            .iter()
            .filter(|token| token.kind != b'/')
            .peekable();
        tokens.next(); // root opening brace
        let mut members = Vec::new();
        while let Some(key) = tokens.next().filter(|token| token.kind != b'}') {
            let name = serde_json::from_str(&text[key.span.clone()]).expect("parsed property name");
            tokens.next(); // colon
            let Some(first) = tokens.next() else { break };
            let mut end = first.span.end;
            if matches!(first.kind, b'{' | b'[') {
                let mut depth = 1;
                for token in tokens.by_ref() {
                    end = token.span.end;
                    match token.kind {
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                }
            }
            members.push((name, first.span.start..end));
            if tokens.next_if(|token| token.kind == b',').is_none() {
                break;
            }
        }
        members
    }
}

fn document(text: &str) -> Result<Source, String> {
    let source = Source::parse(text)?;
    if !source.value.is_object() {
        return Err("配置文件的顶层必须是 JSON 对象".into());
    }
    Ok(source)
}

pub fn check(text: &str) -> Result<(), String> {
    document(text).map(|_| ())
}

pub fn modules(text: &str) -> Result<Vec<String>, String> {
    let source = document(text)?;
    let mut modules: Vec<_> = MODULES.iter().map(|name| (*name).to_string()).collect();
    for (name, _) in source.members(text) {
        if !modules.contains(&name) {
            modules.push(name);
        }
    }
    Ok(modules)
}

pub fn module_text(text: &str, name: &str) -> Result<String, String> {
    let doc = document(text)?;
    if let Some((_, span)) = doc.members(text).into_iter().rfind(|(key, _)| key == name) {
        return Ok(text[span].to_string());
    }
    Ok(
        if matches!(name, "endpoints" | "inbounds" | "outbounds" | "services") {
            "[]"
        } else {
            "{}"
        }
        .into(),
    )
}

pub fn merge(text: &str, name: &str, replacement: &str) -> Result<String, String> {
    let doc = document(text)?;
    let replacement = replacement.trim_start_matches('\u{feff}').trim();
    let parsed = Source::parse(replacement)?;
    let suffix = parsed
        .tokens
        .last()
        .filter(|token| replacement[token.span.clone()].starts_with("//"))
        .map_or("", |_| {
            "
"
        });
    let members = doc.members(text);
    let mut result = text.to_owned();
    if let Some((_, span)) = members.iter().rfind(|(key, _)| key == name) {
        result.replace_range(span.clone(), &format!("{replacement}{suffix}"));
    } else {
        let closing = doc.tokens.iter().rev().find(|token| token.kind == b'}');
        let end = closing.expect("parsed root closing brace").span.start;
        let comma = if members.is_empty()
            || doc
                .tokens
                .iter()
                .rev()
                .filter(|token| token.kind != b'/')
                .nth(1)
                .is_some_and(|token| token.kind == b',')
        {
            ""
        } else {
            ","
        };
        let key = serde_json::to_string(name).expect("property name is serializable");
        result.insert_str(end, &format!("{comma}\n  {key}: {replacement}\n"));
    }
    check(&result)?;
    Ok(result)
}

/// Format tokens directly so comments, ordering, escaping and trailing commas survive.
pub fn format(text: &str) -> Result<String, String> {
    let source = Source::parse(text)?;
    let mut output = String::new();
    let mut depth = 0;
    let mut previous = 0;
    let mut line_start = true;
    if text.starts_with('\u{feff}') {
        output.push('\u{feff}');
    }
    for token in &source.tokens {
        let kind = token.kind;
        let raw = &text[token.span.clone()];
        if matches!(kind, b'}' | b']') {
            depth -= 1;
        }
        let empty = matches!((previous, kind), (b'{', b'}') | (b'[', b']'));
        let break_before = !empty
            && (matches!(previous, b'{' | b'[' | b',')
                || matches!(kind, b'}' | b']' | b'/')
                || previous == b'/');
        if break_before && !line_start {
            output.push('\n');
            line_start = true;
        }
        if line_start {
            output.push_str(&"  ".repeat(depth));
        } else if previous == b':' {
            output.push(' ');
        }
        output.push_str(raw);
        line_start = false;
        if matches!(kind, b'{' | b'[') {
            depth += 1;
        }
        previous = kind;
    }
    if text.ends_with('\n') {
        output.push('\n');
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_merge_retains_other_source_and_accepts_line_comments_at_end() {
        let original = "\u{feff}{\r\n  // 保留\r\n  \"dns\": {\"servers\": []},\r\n  \"log\": {\"level\": \"info\"},\r\n}\n// end";
        let updated = merge(
            original,
            "dns",
            "{\"servers\": [\"https://example.org\",],} // edited",
        )
        .unwrap();
        assert!(updated.starts_with("\u{feff}{\r\n  // 保留\r\n  \"dns\": "));
        assert!(updated.ends_with(",\r\n  \"log\": {\"level\": \"info\"},\r\n}\n// end"));
        let updated = merge(&updated, "inbounds", "[]").unwrap();
        assert_eq!(module_text(&updated, "inbounds").unwrap(), "[]");
        check(&format(&updated).unwrap()).unwrap();
        assert!(check("{,}").is_err());
        assert!(check("{\"a\": [1,,]}").is_err());
        assert!(check("[1,]").is_err());
    }
}
