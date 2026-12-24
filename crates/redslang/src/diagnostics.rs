use std::collections::{BTreeMap, HashMap};

type Owners = BTreeMap<(usize, usize), Vec<String>>;

#[derive(Default)]
pub(crate) struct DispatchModules(HashMap<String, Owners>);

impl DispatchModules {
    pub fn record(&mut self, line: usize, data: &[u8]) {
        let data = String::from_utf8_lossy(data);
        let mut fields = data.split('\0');
        if let (Some(file), Some(name), Some(column)) = (
            fields.next(),
            fields.next(),
            fields.next().and_then(|s| s.parse().ok()),
        ) {
            self.0
                .entry(crate::fs::normalize(file))
                .or_default()
                .entry((line, column))
                .or_default()
                .push(name.to_owned());
        }
    }

    fn selected(&self, location: &str, prefixes: &[String]) -> bool {
        let (file, line, column) = split_location(location);
        let site = (
            line.unwrap_or_default() as usize,
            column.unwrap_or_default() as usize,
        );
        let Some(declarations) = self.0.get(&crate::fs::normalize(file)) else {
            return false;
        };
        // One header may contribute different declarations to several modules.
        // If a declaration itself is shared, don't blame an unselected module.
        declarations
            .range(..=site)
            .next_back()
            .is_some_and(|(_, owners)| {
                owners
                    .iter()
                    .all(|owner| prefixes.iter().any(|p| owner.starts_with(p)))
            })
    }
}

/// How serious a diagnostic is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Severity {
    /// Extra context attached to another diagnostic.
    Note,
    /// Compilation continues.
    Warning,
    /// Compilation failed.
    Error,
}

/// One parsed diagnostic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// Severity.
    pub severity: Severity,
    /// File as Slang names it; the request's source name for the main source.
    pub file: Option<String>,
    /// 1-based line.
    pub line: Option<u32>,
    /// 1-based column.
    pub column: Option<u32>,
    /// Slang's numeric diagnostic code.
    pub code: Option<u32>,
    /// The message, without location or code.
    pub message: String,
}

/// Slang's diagnostic output, raw and parsed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diagnostics {
    /// The text exactly as Slang produced it.
    pub raw: String,
    /// One item per diagnostic found in `raw`.
    pub items: Vec<Diagnostic>,
}

impl Diagnostics {
    /// Parses Slang's text output.
    pub fn parse(raw: String) -> Diagnostics {
        let items = parse_items(&raw);
        Diagnostics { raw, items }
    }

    pub(crate) fn dispatch_sites(
        raw: &mut String,
        errors: bool,
        prefixes: &[String],
        modules: &DispatchModules,
    ) -> bool {
        let mut output = String::new();
        let mut lines = raw.split_inclusive('\n').peekable();
        let mut failed = false;
        while let Some(header) = lines.next() {
            let Some(title) = header
                .strip_prefix("note")
                .filter(|s| s.starts_with("[E50102]") || s.starts_with("[E50103]"))
            else {
                output.push_str(header);
                continue;
            };
            let mut body = String::new();
            while lines.peek().is_some_and(|line| {
                parse_rich_header(line).is_none() && parse_classic(line).is_none()
            }) {
                body.push_str(lines.next().unwrap());
            }
            if !prefixes.is_empty() {
                let location = body.lines().find_map(|s| s.trim().strip_prefix("--> "));
                if !location.is_some_and(|site| modules.selected(site, prefixes)) {
                    continue;
                }
            }
            failed |= errors;
            output.push_str(if errors { "error" } else { "warning" });
            output.push_str(title);
            output.push_str(&body);
        }
        *raw = output;
        failed
    }

    /// Drops the complaints that spirv-opt and the libraries Slang probes for it are missing:
    /// the static build leaves out slang-glslang by design, and SPIR-V is complete without it.
    pub(crate) fn without_spirv_opt(raw: String) -> String {
        if !raw.contains("failed to load") {
            return raw;
        }
        raw.lines()
            .filter(|l| {
                !l.contains("failed to load downstream compiler 'spirv-opt'")
                    && !l.contains("failed to load dynamic library '")
            })
            .map(|l| format!("{l}\n"))
            .collect()
    }

    /// True if any item is an error, or Slang failed without a parsable message.
    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| d.severity == Severity::Error)
    }

    /// True when there is nothing to report.
    pub fn is_empty(&self) -> bool {
        self.raw.trim().is_empty()
    }
}

/// Understands both of Slang's formats: the rich one (`error[E30015]: msg` followed by
/// ` --> file:line:col` and a caret block) and the classic one (`file(line): error 30015: msg`).
fn parse_items(raw: &str) -> Vec<Diagnostic> {
    let mut items: Vec<Diagnostic> = Vec::new();
    let mut open: Option<usize> = None;
    for line in raw.lines() {
        if line.starts_with("abort compilation:") {
            open = None;
            continue;
        }
        if let Some(item) = parse_rich_header(line) {
            items.push(item);
            open = Some(items.len() - 1);
            continue;
        }
        if let Some(item) = parse_classic(line) {
            items.push(item);
            open = None;
            continue;
        }
        let Some(index) = open else { continue };
        let item = &mut items[index];
        let trimmed = line.trim_start();
        if let Some(location) = trimmed.strip_prefix("--> ") {
            if item.file.is_none() {
                let (file, line, column) = split_location(location.trim_end());
                item.file = Some(file.to_owned());
                item.line = line;
                item.column = column;
            }
        } else if let Some(label) = caret_label(trimmed) {
            // The label under the caret repeats the headline with the specifics filled in.
            item.message = label.to_owned();
        } else if let Some(label) = trimmed
            .strip_prefix("| ")
            .filter(|label| label.starts_with(item.message.as_str()))
        {
            // Without a source line to point into (a core-module location) the label has no caret.
            item.message = label.trim().to_owned();
        } else if trimmed.starts_with("--") && trimmed.ends_with('\'') {
            open = None;
        }
    }
    relocate_interlocked(&mut items);
    items
}

fn relocate_interlocked(items: &mut Vec<Diagnostic>) {
    let mut i = 0;
    while i < items.len() {
        let start = i;
        i += 1;
        if items[start].code != Some(36107) || !items[start].message.contains("'wgsl'") {
            continue;
        }
        let end = i + items[i..]
            .iter()
            .take_while(|d| d.severity == Severity::Note)
            .count();
        let Some((site, name)) = items[i..end].iter().find_map(|note| {
            let name = note
                .message
                .strip_prefix("see using of '")?
                .split_once('\'')?
                .0;
            (name.starts_with("Interlocked") && note.file.is_some()).then_some((note, name))
        }) else {
            continue;
        };
        let method = match name {
            "InterlockedAdd" => "add",
            "InterlockedAnd" => "and",
            "InterlockedOr" => "or",
            "InterlockedXor" => "xor",
            "InterlockedMax" => "max",
            "InterlockedMin" => "min",
            "InterlockedExchange" => "exchange",
            "InterlockedCompareExchange" | "InterlockedCompareStore" => "compareExchange",
            _ => continue,
        };
        items[start] = Diagnostic {
            severity: Severity::Error,
            code: Some(36107),
            message: format!(
                "{name} is unavailable for WGSL. Use RWStructuredBuffer<Atomic<uint>> or groupshared Atomic<uint> and call .{method}() on the atomic value."
            ),
            ..site.clone()
        };
        items.drain(i..end);
    }
}

fn parse_severity(text: &str) -> Option<Severity> {
    match text {
        "error" | "fatal error" | "internal error" | "fatal" => Some(Severity::Error),
        "warning" => Some(Severity::Warning),
        "note" | "info" => Some(Severity::Note),
        _ => None,
    }
}

fn parse_rich_header(line: &str) -> Option<Diagnostic> {
    let (head, message) = line.split_once(": ")?;
    let (severity, code) = match head.split_once('[') {
        Some((severity, code)) => {
            let code = code.strip_suffix(']')?;
            let digits = code.trim_start_matches(|c: char| c.is_ascii_alphabetic());
            (severity, Some(digits.parse().ok()?))
        }
        None => (head, None),
    };
    Some(Diagnostic {
        severity: parse_severity(severity)?,
        file: None,
        line: None,
        column: None,
        code,
        message: message.trim().to_owned(),
    })
}

fn parse_classic(line: &str) -> Option<Diagnostic> {
    let (location, rest) = line.split_once("): ")?;
    let (file, numbers) = location.rsplit_once('(')?;
    let mut numbers = numbers.split(',').map(|n| n.trim().parse::<u32>());
    let line_number = numbers.next()?.ok()?;
    let column = numbers.next().and_then(Result::ok);
    let (head, message) = rest.split_once(": ")?;
    let (severity, code) = match head.rsplit_once(' ') {
        Some((severity, code)) if code.chars().all(|c| c.is_ascii_digit()) => {
            (severity, code.parse().ok())
        }
        _ => (head, None),
    };
    Some(Diagnostic {
        severity: parse_severity(severity)?,
        file: Some(file.to_owned()),
        line: Some(line_number),
        column,
        code,
        message: message.trim().to_owned(),
    })
}

/// Splits `path:line:col`; the path may itself contain `:` (a Windows drive).
fn split_location(text: &str) -> (&str, Option<u32>, Option<u32>) {
    let mut parts = text.rsplitn(3, ':');
    let last = parts.next();
    let middle = parts.next();
    let first = parts.next();
    match (first, middle, last) {
        (Some(file), Some(line), Some(col)) if line.parse::<u32>().is_ok() => {
            (file, line.parse().ok(), col.parse().ok())
        }
        (_, Some(_), Some(line)) if line.parse::<u32>().is_ok() => {
            let file = text.rsplit_once(':').map_or(text, |(f, _)| f);
            (file, line.parse().ok(), None)
        }
        _ => (text, None, None),
    }
}

/// `|        ^^^^^^ label` → `label`.
fn caret_label(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('|')?.trim_start();
    let label = rest.trim_start_matches(['^', '~', '-']);
    if label.len() == rest.len() {
        return None;
    }
    let label = label.trim();
    (!label.is_empty()).then_some(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RICH: &str = "error[E20001]: unexpected token
 --> bad.slang:4:3
  |
4 | return undefined_thing;
  | ^^^^^^ unexpected identifier, expected ';'
--'
error[E30015]: undefined identifier
  --> C:/work/Свет/bad.slang:14:10
   |
14 | return undefined_thing;
   |        ^^^^^^^^^^^^^^^ undefined identifier 'undefined_thing'.
---'
warning[E30081]: implicit conversion not recommended
 --> warn.slang:3:11
  |
3 | int x = 1.5;
  |         ^^^ implicit conversion from 'float' to 'int' is not recommended
--'
note[E99996]: failed to load dynamic library 'slang-glslang'
fatal error[E40003]: compilation ceased
abort compilation: fatal error[E40003]: compilation ceased
";

    #[test]
    fn parses_rich_diagnostics() {
        let d = Diagnostics::parse(RICH.to_owned());
        assert_eq!(d.items.len(), 5, "{:#?}", d.items);
        assert_eq!(
            d.items[0],
            Diagnostic {
                severity: Severity::Error,
                file: Some("bad.slang".into()),
                line: Some(4),
                column: Some(3),
                code: Some(20001),
                message: "unexpected identifier, expected ';'".into(),
            }
        );
        assert_eq!(d.items[1].file.as_deref(), Some("C:/work/Свет/bad.slang"));
        assert_eq!((d.items[1].line, d.items[1].column), (Some(14), Some(10)));
        assert_eq!(d.items[2].severity, Severity::Warning);
        assert_eq!(d.items[3].severity, Severity::Note);
        assert_eq!(d.items[3].file, None);
        assert_eq!(d.items[4].code, Some(40003));
        assert!(d.has_errors());
    }

    #[test]
    fn keeps_labels_of_core_module_locations() {
        let raw = "error[E41400]: static assertion failed\n\
                   --> hlsl.meta.slang:1394:18\n \
                   | static assertion failed, needs a depth texture\n\
                   -'\n";
        let d = Diagnostics::parse(raw.to_owned());
        assert_eq!(
            d.items[0].message,
            "static assertion failed, needs a depth texture"
        );
        assert_eq!(d.items[0].line, Some(1394));
    }

    #[test]
    fn parses_classic_diagnostics() {
        let raw = "shaders/a b.slang(12): error 30015: undefined identifier 'x'.\n    return x;\n           ^\nC:\\s\\b.slang(3, 7): warning 30081: implicit conversion\n";
        let d = Diagnostics::parse(raw.to_owned());
        assert_eq!(d.items.len(), 2);
        assert_eq!(d.items[0].file.as_deref(), Some("shaders/a b.slang"));
        assert_eq!(d.items[0].line, Some(12));
        assert_eq!(d.items[0].code, Some(30015));
        assert_eq!(d.items[0].message, "undefined identifier 'x'.");
        assert_eq!(d.items[1].file.as_deref(), Some(r"C:\s\b.slang"));
        assert_eq!(d.items[1].column, Some(7));
        assert_eq!(d.items[1].severity, Severity::Warning);
    }

    #[test]
    fn drops_missing_spirv_opt_noise_only() {
        let raw = "error[E00100]: failed to load downstream compiler 'spirv-opt'\n\
                   note[E99996]: failed to load dynamic library 'pthread'\n\
                   note[E99996]: failed to load dynamic library 'slang-glslang-2026.12'\n\
                   warning[E30081]: implicit conversion not recommended\n";
        assert_eq!(
            Diagnostics::without_spirv_opt(raw.to_owned()),
            "warning[E30081]: implicit conversion not recommended\n"
        );
        assert_eq!(Diagnostics::without_spirv_opt("x\n".into()), "x\n");
    }

    #[test]
    fn ignores_unrelated_text() {
        let d = Diagnostics::parse("hello\n  | not a caret\n".to_owned());
        assert!(d.items.is_empty());
        assert!(!d.has_errors());
    }

    #[test]
    fn splits_locations() {
        assert_eq!(split_location("a.slang:1:2"), ("a.slang", Some(1), Some(2)));
        assert_eq!(
            split_location("C:/a.slang:1:2"),
            ("C:/a.slang", Some(1), Some(2))
        );
        assert_eq!(split_location("a.slang:7"), ("a.slang", Some(7), None));
        assert_eq!(split_location("a.slang"), ("a.slang", None, None));
    }
}
