use std::{collections::HashMap, net::IpAddr};

use serde_json::Value;

use crate::state::clash::Rule;

pub(super) fn is_target(query: &str) -> bool {
    if IpRange::parse(query).is_some() {
        return true;
    }
    let domain = query.trim_end_matches('.');
    let Some((_, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    tld.len() >= 2
        && tld.bytes().any(|c| c.is_ascii_alphabetic())
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        })
}

#[derive(Clone, Copy)]
struct IpRange {
    addr: IpAddr,
    prefix: u8,
}

impl IpRange {
    fn parse(s: &str) -> Option<Self> {
        let (addr, prefix) = match s.split_once('/') {
            Some((addr, prefix)) => (
                addr.parse::<IpAddr>().ok()?,
                Some(prefix.parse::<u8>().ok()?),
            ),
            None => (s.parse::<IpAddr>().ok()?, None),
        };
        let bits = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(bits);
        (prefix <= bits).then_some(Self { addr, prefix })
    }

    fn overlaps(self, other: Self) -> bool {
        let prefix = self.prefix.min(other.prefix);
        match (self.addr, other.addr) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                prefix == 0 || (u32::from(a) ^ u32::from(b)).leading_zeros() >= u32::from(prefix)
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                prefix == 0 || (u128::from(a) ^ u128::from(b)).leading_zeros() >= u32::from(prefix)
            }
            _ => false,
        }
    }

    fn private(self) -> bool {
        match self.addr {
            IpAddr::V4(ip) => {
                ip.is_private()
                    || ip.is_loopback()
                    || ip.is_link_local()
                    || ip.is_unspecified()
                    || ip.is_broadcast()
            }
            IpAddr::V6(ip) => {
                ip.is_unique_local()
                    || ip.is_loopback()
                    || ip.is_unicast_link_local()
                    || ip.is_unspecified()
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Field<'a> {
    pub key: &'a str,
    pub value: &'a str,
}

pub(super) fn fields(mut input: &str) -> impl Iterator<Item = Field<'_>> {
    std::iter::from_fn(move || {
        loop {
            input = input.trim_start();
            if input.is_empty() {
                return None;
            }
            let end = input
                .find(|c: char| c.is_whitespace() || matches!(c, '=' | '(' | ')'))
                .unwrap_or(input.len());
            let key = &input[..end];
            let next = &input[end..];
            if let Some(value) = next.strip_prefix('=') {
                let end = if value.starts_with('[') {
                    value.find(']').map_or(value.len(), |i| i + 1)
                } else {
                    value.find(char::is_whitespace).unwrap_or(value.len())
                };
                input = &value[end..];
                return Some(Field {
                    key,
                    value: &value[..end],
                });
            }
            let step = if end == 0 {
                next.chars().next()?.len_utf8()
            } else {
                end
            };
            input = &input[step..];
        }
    })
}

pub(super) fn values(value: &str) -> impl Iterator<Item = &str> {
    let items = value
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .unwrap_or(value);
    items
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(|s| s.trim_matches('"'))
        .filter(|s| !s.is_empty())
}

pub(super) fn tags(payload: &str) -> impl Iterator<Item = &str> {
    fields(payload)
        .filter(|f| f.key == "rule_set")
        .flat_map(|f| values(f.value))
}

pub(super) fn domain_or_ip_matches(kind: &str, value: &str, query: &str) -> Option<bool> {
    let bare_query = query.trim_end_matches('.');
    let bare_value = value.trim_end_matches('.');
    let ip = IpRange::parse(query);
    match kind {
        "domain" => Some(ip.is_none() && bare_value.eq_ignore_ascii_case(bare_query)),
        "domain_suffix" | "domainsuffix" => {
            let q = bare_query.to_ascii_lowercase();
            let s = bare_value.to_ascii_lowercase();
            let core = s.trim_start_matches('.');
            Some(
                ip.is_none()
                    && (q
                        .strip_suffix(core)
                        .is_some_and(|prefix| prefix.ends_with('.'))
                        || (!s.starts_with('.') && q == core)),
            )
        }
        "domain_keyword" | "domainkeyword" => Some(
            ip.is_none()
                && bare_query
                    .to_ascii_lowercase()
                    .contains(&bare_value.to_ascii_lowercase()),
        ),
        "ip_cidr" | "ipcidr" | "ipcidr6" => Some(
            ip.zip(IpRange::parse(value))
                .is_some_and(|(q, range)| q.overlaps(range)),
        ),
        "ip_is_private" => Some(ip.is_some_and(|ip| ip.private() == (value == "true"))),
        "ip_version" => Some(ip.is_some_and(|ip| {
            if ip.addr.is_ipv4() {
                value == "4"
            } else {
                value == "6"
            }
        })),
        _ => None,
    }
}

fn any(values: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    let mut unknown = false;
    for value in values {
        match value {
            Some(true) => return Some(true),
            None => unknown = true,
            _ => {}
        }
    }
    (!unknown).then_some(false)
}

fn all(values: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    any(values.map(|value| value.map(|matches| !matches))).map(|miss| !miss)
}

fn field_matches(
    field: Field<'_>,
    query: &str,
    sets: &HashMap<String, Result<bool, String>>,
) -> Option<bool> {
    any(values(field.value).map(|value| {
        if field.key == "rule_set" {
            return sets.get(value).and_then(|r| r.as_ref().ok()).copied();
        }
        domain_or_ip_matches(field.key, value, query)
    }))
}

fn expression(
    expr: &str,
    query: &str,
    sets: &HashMap<String, Result<bool, String>>,
) -> Option<bool> {
    let expr = expr.trim();
    let mut depth: usize = 0;
    let mut in_list = false;
    let mut or_parts = Vec::new();
    let mut and_parts = Vec::new();
    let mut or_start = 0;
    let mut and_start = 0;
    for (i, c) in expr.char_indices() {
        match c {
            '[' => in_list = true,
            ']' => in_list = false,
            _ if in_list => {}
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ' ' if depth == 0 && expr[i..].starts_with(" || ") => {
                or_parts.push(&expr[or_start..i]);
                or_start = i + 4;
            }
            ' ' if depth == 0 && expr[i..].starts_with(" && ") => {
                and_parts.push(&expr[and_start..i]);
                and_start = i + 4;
            }
            _ => {}
        }
    }
    if !or_parts.is_empty() {
        or_parts.push(&expr[or_start..]);
        return any(or_parts
            .into_iter()
            .map(|part| expression(part, query, sets)));
    }
    if !and_parts.is_empty() {
        and_parts.push(&expr[and_start..]);
        return all(and_parts
            .into_iter()
            .map(|part| expression(part, query, sets)));
    }
    if let Some(rest) = expr.strip_prefix('!') {
        return expression(rest, query, sets).map(|m| !m);
    }
    if let Some(inner) = expr.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        return expression(inner, query, sets);
    }
    let items: Vec<_> = fields(expr).collect();
    if items.is_empty() {
        return None;
    }
    // sing-box groups destination address fields with OR in a default rule.
    let (dest, rest): (Vec<_>, Vec<_>) = items.into_iter().partition(|f| {
        matches!(
            f.key,
            "domain"
                | "domain_suffix"
                | "domain_keyword"
                | "domain_regex"
                | "ip_cidr"
                | "ip_is_private"
        )
    });
    let destination = if dest.is_empty() {
        Some(true)
    } else {
        any(dest.into_iter().map(|f| field_matches(f, query, sets)))
    };
    all(std::iter::once(destination).chain(rest.into_iter().map(|f| field_matches(f, query, sets))))
}

pub(super) fn matches(
    rule: &Rule,
    query: &str,
    sets: &HashMap<String, Result<bool, String>>,
) -> Option<bool> {
    let kind = rule.kind.to_ascii_lowercase();
    let normalized = kind.replace('-', "_");
    if matches!(kind.as_str(), "match" | "final") {
        return Some(true);
    }
    if matches!(normalized.as_str(), "rule_set" | "ruleset") && !rule.payload.contains('=') {
        return sets
            .get(&rule.payload)
            .and_then(|r| r.as_ref().ok())
            .copied();
    }
    if fields(&rule.payload).next().is_some() {
        return expression(&rule.payload, query, sets);
    }
    if rule.payload.is_empty() && normalized == "default" {
        return Some(true);
    }
    domain_or_ip_matches(&normalized, &rule.payload, query)
}

pub(super) fn action(raw: &str) -> (&str, bool) {
    if let Some(rest) = raw.strip_prefix("route(").and_then(|s| s.strip_suffix(')')) {
        return (rest.split(',').next().unwrap_or(rest).trim(), true);
    }
    let (kind, _) = raw.split_once('(').unwrap_or((raw, ""));
    match kind {
        "reject" if raw == "reject(drop)" => ("丢弃", true),
        "reject" => ("拒绝", true),
        "hijack-dns" => ("劫持 DNS", true),
        "sniff" => ("嗅探", false),
        "resolve" if raw == "resolve(match_only)" => ("解析 · 仅匹配", false),
        "resolve" => ("解析", false),
        "route-options" => ("路由选项", false),
        _ => (raw, true),
    }
}

pub(super) fn final_outbound(source: &str) -> Result<String, String> {
    // Accept the JSONC consumed by sing-box while preserving comment markers in strings.
    let mut stripped = String::with_capacity(source.len());
    let mut input = source.trim_start_matches('\u{feff}').chars().peekable();
    let mut quoted = false;
    while let Some(c) = input.next() {
        match c {
            '"' => {
                quoted = !quoted;
                stripped.push(c);
            }
            '\\' if quoted => {
                stripped.push(c);
                stripped.extend(input.next());
            }
            '/' if !quoted && input.peek() == Some(&'/') => {
                for x in input.by_ref() {
                    if x == '\n' {
                        stripped.push(x);
                        break;
                    }
                }
            }
            '/' if !quoted && input.peek() == Some(&'*') => {
                input.next();
                while let Some(x) = input.next() {
                    if x == '*' && input.peek() == Some(&'/') {
                        input.next();
                        break;
                    }
                }
                stripped.push(' ');
            }
            _ => stripped.push(c),
        }
    }
    let mut normalized = String::with_capacity(stripped.len());
    let mut input = stripped.char_indices().peekable();
    quoted = false;
    while let Some((i, c)) = input.next() {
        match c {
            '"' => {
                quoted = !quoted;
                normalized.push(c);
            }
            '\\' if quoted => {
                normalized.push(c);
                normalized.extend(input.next().map(|(_, c)| c));
            }
            ',' if !quoted && stripped[i + 1..].trim_start().starts_with(['}', ']']) => {}
            _ => normalized.push(c),
        }
    }
    let value: Value =
        serde_json::from_str(&normalized).map_err(|e| format!("运行配置解析失败：{e}"))?;
    Ok(value
        .pointer("/route/final")
        .and_then(Value::as_str)
        .filter(|tag| !tag.is_empty())
        .or_else(|| value.pointer("/outbounds/0/tag").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_suffix_and_ip_ranges_respect_boundaries() {
        assert_eq!(
            domain_or_ip_matches("domain_suffix", "example.com", "www.example.com."),
            Some(true)
        );
        assert_eq!(
            domain_or_ip_matches("domain_suffix", "example.com", "notexample.com"),
            Some(false)
        );
        assert_eq!(
            domain_or_ip_matches("ip_cidr", "2001:db8::/32", "2001:db8:f::1"),
            Some(true)
        );
        assert_eq!(
            domain_or_ip_matches("ip_cidr", "192.0.2.0/24", "2001:db8::1"),
            Some(false)
        );
    }

    #[test]
    fn unavailable_context_keeps_a_route_uncertain() {
        let sets = HashMap::from([
            ("ads".into(), Ok(true)),
            ("missing".into(), Err("unavailable".into())),
        ]);
        assert_eq!(
            expression(
                "(rule_set=ads && process_name=browser.exe) || domain=example.org",
                "example.com",
                &sets
            ),
            None
        );
        assert_eq!(expression("rule_set=missing", "example.com", &sets), None);
        assert_eq!(
            expression(
                "(rule_set=ads && process_name=browser.exe) || domain=example.org",
                "example.org",
                &sets
            ),
            Some(true)
        );
    }

    #[test]
    fn jsonc_final_keeps_comment_markers_inside_tags() {
        let config = r#"{
            // settings
            "route": { "final": "a//b", },
            "outbounds": [{ "tag": "fallback" }],
        }"#;
        assert_eq!(final_outbound(config).as_deref(), Ok("a//b"));
        assert_eq!(
            final_outbound(r#"{"outbounds":[{"tag":"fallback"}]}"#).as_deref(),
            Ok("fallback")
        );
    }
}
