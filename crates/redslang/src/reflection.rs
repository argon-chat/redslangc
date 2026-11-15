//! Slang 2026.12 writes a string literal's source spelling into reflection JSON, so C-only escapes
//! (`\'`, `\x41`, `\0`, `\a`, `\v`, `\?`) appear verbatim and make the JSON invalid. This rewrites
//! them into their JSON equivalents and leaves valid JSON unchanged.

use std::fmt::Write;

/// Turns every C escape inside a JSON string literal into a valid JSON escape or character.
pub fn repair_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if !in_string {
            in_string = c == '"';
            out.push(c);
            continue;
        }
        match c {
            '"' => {
                in_string = false;
                out.push(c);
            }
            '\\' => match chars.next() {
                Some(e @ ('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't')) => {
                    out.push('\\');
                    out.push(e);
                }
                Some('u') => {
                    let hex: String = chars.clone().take(4).collect();
                    if hex.len() == 4 && hex.chars().all(|h| h.is_ascii_hexdigit()) {
                        out.push_str("\\u");
                        out.push_str(&hex);
                        for _ in 0..4 {
                            chars.next();
                        }
                    } else {
                        out.push_str("\\\\u");
                    }
                }
                Some('\'') => out.push('\''),
                Some('?') => out.push('?'),
                Some('a') => out.push_str("\\u0007"),
                Some('v') => out.push_str("\\u000b"),
                Some('x') => {
                    let mut value = 0u32;
                    let mut digits = 0;
                    while let Some(d) = chars.peek().and_then(|h| h.to_digit(16)) {
                        value = (value << 4 | d) & 0xff;
                        digits += 1;
                        chars.next();
                    }
                    if digits == 0 {
                        out.push_str("\\\\x");
                    } else {
                        push_code(&mut out, value);
                    }
                }
                Some(first @ '0'..='7') => {
                    let mut value = first.to_digit(8).unwrap_or(0);
                    for _ in 0..2 {
                        match chars.peek().and_then(|o| o.to_digit(8)) {
                            Some(d) => {
                                value = value * 8 + d;
                                chars.next();
                            }
                            None => break,
                        }
                    }
                    push_code(&mut out, value & 0xff);
                }
                Some(other) => {
                    out.push_str("\\\\");
                    out.push(other);
                }
                None => out.push_str("\\\\"),
            },
            c if (c as u32) < 0x20 => push_code(&mut out, c as u32),
            c => out.push(c),
        }
    }
    out
}

fn push_code(out: &mut String, value: u32) {
    match char::from_u32(value) {
        Some('"') => out.push_str("\\\""),
        Some('\\') => out.push_str("\\\\"),
        Some(c) if value >= 0x20 && value != 0x7f => out.push(c),
        _ => {
            let _ = write!(out, "\\u{value:04x}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::repair_json;

    #[test]
    fn valid_json_is_unchanged() {
        let text = r#"{"a": "x\"y\\z\né/\/", "b": [1, "\t"], "c": "Свет"}"#;
        assert_eq!(repair_json(text), text);
    }

    #[test]
    fn c_escapes_become_json() {
        assert_eq!(
            repair_json(r#"{"doc": "the element\'s edge"}"#),
            r#"{"doc": "the element's edge"}"#
        );
        assert_eq!(
            repair_json(r#"["\x41\0\101\?\a\v"]"#),
            r#"["A\u0000A?\u0007\u000b"]"#
        );
        assert_eq!(repair_json(r#"["\x22\134"]"#), r#"["\"\\"]"#);
        assert_eq!(repair_json(r#"["\q", "\u12"]"#), r#"["\\q", "\\u12"]"#);
    }

    #[test]
    fn backslashes_outside_strings_are_left_alone() {
        assert_eq!(repair_json(r#"{"k": 1}"#), r#"{"k": 1}"#);
        assert_eq!(repair_json("[\"a\nb\"]"), "[\"a\\u000ab\"]");
    }
}
