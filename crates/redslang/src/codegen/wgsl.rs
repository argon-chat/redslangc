use std::borrow::Cow;
use std::ops::Range;

/// The next token of the directive preamble: an identifier or one other character, skipping
/// blanks and comments.
fn token(text: &str, pos: &mut usize) -> Option<Range<usize>> {
    let bytes = text.as_bytes();
    loop {
        let rest = text.get(*pos..)?;
        let c = rest.chars().next()?;
        if c.is_whitespace() || matches!(c, '\u{200e}' | '\u{200f}') {
            *pos += c.len_utf8();
        } else if rest.starts_with("//") {
            *pos += rest.find(['\r', '\n']).unwrap_or(rest.len());
        } else if rest.starts_with("/*") {
            *pos += 2;
            let mut depth = 1;
            while depth != 0 {
                match bytes.get(*pos..*pos + 2)? {
                    b"/*" => {
                        depth += 1;
                        *pos += 2;
                    }
                    b"*/" => {
                        depth -= 1;
                        *pos += 2;
                    }
                    _ => *pos += 1,
                }
            }
        } else {
            let start = *pos;
            *pos += c.len_utf8();
            if c.is_ascii_alphanumeric() || c == '_' {
                while bytes
                    .get(*pos)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                {
                    *pos += 1;
                }
            }
            return Some(start..*pos);
        }
    }
}

/// Blanks `subgroups` out of the `enable` directives with spaces, which naga 31 rejects while it
/// accepts the subgroup operations themselves. Offsets, lines and columns stay as they were.
pub(super) fn blank_enable_subgroups(text: &str) -> Cow<'_, str> {
    if !text.contains("subgroups") {
        return Cow::Borrowed(text);
    }
    let mut pos = 0;
    let mut blank = Vec::new();
    while let Some(start) = token(text, &mut pos) {
        if !matches!(&text[start.clone()], "enable" | "requires" | "diagnostic") {
            break;
        }
        let directive = &text[start.clone()];
        let mut body = Vec::new();
        let end = loop {
            let Some(t) = token(text, &mut pos) else {
                return Cow::Borrowed(text);
            };
            if &text[t.clone()] == ";" {
                break t;
            }
            body.push(t);
        };
        if directive != "enable" || !body.iter().any(|t| &text[t.clone()] == "subgroups") {
            continue;
        }
        // Malformed lists are left for naga to report. A trailing comma is allowed.
        let well_formed = body.iter().enumerate().all(|(i, t)| {
            let word = &text[t.clone()];
            if i % 2 == 1 {
                word == ","
            } else {
                word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            }
        });
        if !well_formed {
            continue;
        }
        let mut kept = false;
        for pair in body.chunks(2).rev() {
            let subgroups = &text[pair[0].clone()] == "subgroups";
            if let Some(comma) = pair.get(1) {
                if subgroups || !kept {
                    blank.push(comma.clone());
                }
            }
            if subgroups {
                blank.push(pair[0].clone());
            } else {
                kept = true;
            }
        }
        if !kept {
            blank.extend([start, end]);
        }
    }
    if blank.is_empty() {
        return Cow::Borrowed(text);
    }
    let mut code = text.as_bytes().to_vec();
    for range in blank {
        code[range].fill(b' ');
    }
    Cow::Owned(String::from_utf8(code).expect("only ASCII tokens are blanked"))
}

#[cfg(test)]
mod tests {
    use super::blank_enable_subgroups;

    #[test]
    fn blanks_subgroups_and_keeps_the_other_extensions() {
        let cases = [
            (
                "enable subgroups;\nfn f() {}",
                "                 \nfn f() {}",
            ),
            ("enable f16, subgroups;", "enable f16           ;"),
            ("enable subgroups, f16,;", "enable            f16 ;"),
            (
                "/* x */ enable subgroups; // y\nfn f() {}",
                "/* x */                   // y\nfn f() {}",
            ),
            ("fn f() {} enable subgroups;", "fn f() {} enable subgroups;"),
            (
                "enable f16;\nconst subgroups = 1;",
                "enable f16;\nconst subgroups = 1;",
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(blank_enable_subgroups(input), expected, "{input:?}");
        }
    }
}
