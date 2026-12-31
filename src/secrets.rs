//! Credentials found in text, replaced before the text is stored or sent.
//!
//! A conversation with a coding agent carries keys: pasted into a prompt,
//! printed by a command, quoted back by the agent. None of them belongs in
//! memory, and none of them may travel to a model provider. Every rule here
//! is a shape a credential has; a match becomes `[redacted <kind>]`.
//!
//! Shapes that are unambiguous (a prefix a provider chose so that keys can be
//! recognised) are matched on the shape alone. The generic `name = value`
//! rule redacts any value with letters and digits under a name that always
//! holds a credential, code included, and elsewhere only a value that looks
//! generated or, under a name like `apiKey`, a quoted one: a leaked password costs
//! more than a lost line of code.
//!
//! Known limit: a secret with no shape is not caught — `password = hunter2`
//! (too short to look generated), a passphrase of words, a key pasted with no
//! name in front of it and no provider prefix. `<private>` is for those.
//! And a value with letters and digits under a name ending in `Token`, such as
//! a protocol's `progressToken`, is redacted although it is not a credential,
//! and so is a generated-looking value under an upper-case name ending in
//! `_KEY` that is public, such as `PUBLIC_KEY=AAAAC3Nz…`. Under such a name,
//! or one with `private` in it, a value that does not look generated or that
//! reads as a path (a `/` in it, or a leading `.`, `~` or `C:\`) is kept, so a
//! short key there, or a base64 one with a `/`, is not caught. An unquoted
//! value runs to a space, a quote, a backtick, `;` or `,`, so the rest of a query string
//! after `?token=…` goes with it. Under a name that says password, secret,
//! token or access, code with a digit in it goes too (`token = tokens[0]`).

use regex::Regex;
use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// One shape of credential.
///
/// Where the pattern has a group named `s`, only that group is replaced, so
/// `postgres://app:hunter2@db` keeps its user and host and
/// `api_key = …` keeps its name. Otherwise the whole match is.
struct Rule {
    kind: &'static str,
    pattern: &'static str,
    /// Whether a match is a secret, for the shapes a pattern alone cannot
    /// tell from code: given the value and the name it was assigned to (a
    /// group named `n`, empty where the pattern has none).
    accept: fn(&str, &str) -> bool,
}

const RULES: &[Rule] = &[
    // The header, then whole lines of what a key is written in, then the END
    // line, or the end of a line if it was cut off. A line is base64 with no
    // space in it, or one of the RFC 1421 header lines an encrypted PEM
    // carries (`Proc-Type: …`, `DEK-Info: …`); a line break is real or `\n`
    // escaped inside a JSON string, once or more, with any indentation. A
    // body line has a digit, `+`, `/` or `=` in it or is long, so a one-word
    // line after a key cut off (`Thanks`) is not taken for one; only the line
    // just before an END may be short and all letters. So a key cut off loses
    // its body and nothing after it, and a header named in prose takes nothing
    // past itself: a far END cannot pull the text between into the match.
    Rule {
        kind: "private-key",
        pattern: r#"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----(?:(?:[ \t]*(?:\r?\n|(?:\\+r)?\\+n)[ \t]*(?:(?:Proc-Type|DEK-Info|Content-Domain):[^\r\n\\"]*|[A-Za-z0-9+/=]*[0-9+/=][A-Za-z0-9+/=]*|[A-Za-z0-9+/=]{16,})?)*[ \t]*(?:(?:(?:\r?\n|(?:\\+r)?\\+n)[ \t]*(?:[A-Za-z0-9+/=]+[ \t]*(?:\r?\n|(?:\\+r)?\\+n)[ \t]*)?)?-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|(?:\\+r)?\\+n|(?mR:$)))?"#,
        accept: |_, _| true,
    },
    Rule {
        kind: "aws-access-key",
        pattern: r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
        accept: |_, _| true,
    },
    Rule {
        kind: "aws-secret-key",
        pattern: r#"(?i)aws_?secret_?access_?key(?:\\*["'])?\s*[:=]\s*(?:\\*["'])?(?P<s>[A-Za-z0-9/+]{40})(?:[^A-Za-z0-9/+=]|$)"#,
        accept: |_, _| true,
    },
    Rule {
        kind: "github-token",
        pattern: r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,})",
        accept: |_, _| true,
    },
    // Before the generic `sk-` rule below, which would take these as its own.
    Rule {
        kind: "anthropic-key",
        pattern: r"\bsk-ant-[A-Za-z0-9_-]{20,}",
        accept: |_, _| true,
    },
    Rule {
        kind: "openrouter-key",
        pattern: r"\bsk-or-v1-[A-Za-z0-9]{32,}",
        accept: |_, _| true,
    },
    // `sk-` is also how a kebab-case name can begin; a key has digits and
    // both cases, a name (`sk-learn-compat-v2`) is lower case.
    Rule {
        kind: "openai-key",
        pattern: r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{20,}",
        accept: |v, _| letters_and_digits(v) && mixed_case(v),
    },
    Rule {
        kind: "gitlab-token",
        pattern: r"\bglpat-[A-Za-z0-9_-]{20,}",
        accept: |_, _| true,
    },
    // Upper and lower case: a long identifier after `hf_` is all one case.
    Rule {
        kind: "huggingface-token",
        pattern: r"\bhf_[A-Za-z0-9]{30,}",
        accept: |v, _| mixed_case(v),
    },
    Rule {
        kind: "npm-token",
        pattern: r"\bnpm_[A-Za-z0-9]{36}\b",
        accept: |_, _| true,
    },
    Rule {
        kind: "slack-token",
        pattern: r"\bxox[abprs]-[A-Za-z0-9-]{10,}",
        accept: |v, _| letters_and_digits(v),
    },
    Rule {
        kind: "google-api-key",
        pattern: r"\b(?P<s>AIza[0-9A-Za-z_-]{35})(?:[^0-9A-Za-z_-]|$)",
        accept: |_, _| true,
    },
    // What Google AI Studio gives out since May 2026.
    Rule {
        kind: "google-api-key",
        pattern: r"\bAQ\.[0-9A-Za-z_-]{30,}",
        accept: |v, _| letters_and_digits(v),
    },
    Rule {
        kind: "stripe-live-key",
        pattern: r"\b[rs]k_live_[A-Za-z0-9]{16,}",
        accept: |_, _| true,
    },
    Rule {
        kind: "stripe-test-key",
        pattern: r"\b[rs]k_test_[A-Za-z0-9]{16,}",
        accept: |_, _| true,
    },
    // A storage or Service Bus connection string.
    Rule {
        kind: "azure-key",
        pattern: r"(?i)\b(?:AccountKey|SharedAccessKey)=(?P<s>[A-Za-z0-9+/]{20,}={0,2})",
        accept: |_, _| true,
    },
    // A store's key as `delias key show` prints it.
    Rule {
        kind: "store-key",
        pattern: r"delias-key-(?P<s>[0-9a-fA-F]{64})",
        accept: |_, _| true,
    },
    // The same printed bare by a version before the prefix: after the line
    // naming it where the two streams are merged (as Claude Code records a
    // prompt shell today), before it where stdout is recorded first.
    Rule {
        kind: "store-key",
        pattern: r"\b(?P<s>[0-9a-f]{64})\s*</bash-stdout>\s*<bash-stderr>· the key to ",
        accept: |_, _| true,
    },
    Rule {
        kind: "store-key",
        pattern: r"· the key to [^\n]*\r?\n[ \t]*(?P<s>[0-9a-f]{64})\b",
        accept: |_, _| true,
    },
    // Header and payload are both JSON objects, so both begin `eyJ`.
    Rule {
        kind: "jwt",
        pattern: r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
        accept: |_, _| true,
    },
    Rule {
        kind: "bearer-token",
        pattern: r#"(?i)\bauthorization(?:\\*["'])?\s*[:=]\s*(?:\\*["'])?bearer\s+(?P<s>[A-Za-z0-9._~+/=-]+)"#,
        accept: |v, _| looks_random(v),
    },
    // `user:password` in base64.
    Rule {
        kind: "basic-auth",
        pattern: r#"(?i)\bauthorization(?:\\*["'])?\s*[:=]\s*(?:\\*["'])?basic\s+(?P<s>[A-Za-z0-9+/]{8,}={0,2})"#,
        accept: |_, _| true,
    },
    Rule {
        kind: "url-password",
        pattern: r"(?i)\b[a-z][a-z0-9+.-]*://[^\s/:@]*:(?P<s>[^\s/@]+)@[^\s/@]",
        accept: |v, _| not_a_word(v),
    },
    // The same without a sign between them: `--password value`, `setx NAME value`,
    // `[Environment]::SetEnvironmentVariable("NAME", "value")`,
    // `Set-Item Env:NAME -Value value`, and `"args": ["--token", "value"]`. The
    // next option is no value: it may be the one that has it. Nor has one that
    // says there is none (`--no-password shop`).
    Rule {
        kind: "secret",
        pattern: r#"(?i)(?:(?:\b|{BREAK})(?:setx(?:\.exe)?(?:[ \t]+/m)?[ \t]+{QUOTE}?|SetEnvironmentVariable\([ \t]*{QUOTE}|env:\\*)|(?:^|[\s"'`(\[{=]|{BREAK})--?){NAME}(?:{QUOTE}(?:\s|{BREAK})*,(?:\s|{BREAK})*|{QUOTE}?(?:[ \t]+-value[ \t:]|[ \t])[ \t]*)(?P<s>{QUOTED}|[^\s"'`;,-][^\s"'`;,]*)"#,
        accept: |v, name| {
            let option = v.trim_start_matches(['\\', '"', '\'']).starts_with("--");
            let none = name.to_ascii_lowercase().starts_with("no-");
            !option && !none && assigned_secret(v, name)
        },
    },
    // Generated, and by chance with a `-` in front.
    Rule {
        kind: "secret",
        pattern: r#"(?i)(?:^|[\s"'`(\[{=]|{BREAK})--?{NAME}[ \t]+(?P<s>-[a-z0-9_][a-z0-9_-]+)"#,
        accept: |v, _| looks_random(v),
    },
    Rule {
        kind: "secret",
        pattern: r#"(?i)(?P<s>{QUOTED})[ \t]*\|[ \t]*ConvertTo-SecureString\b"#,
        accept: |v, _| not_a_placeholder(v.trim_matches(['"', '\'', '\\'])),
    },
    Rule {
        kind: "secret",
        pattern: r#"(?i)\bConvertTo-SecureString(?:[ \t]+-(?:String|AsPlainText|Force))*[ \t:]+(?P<s>"[^"\n]*"|'[^'\n]*'|\\+"[^"\n]*"|\\+'[^'\n]*'|[^\s"'`;,()|&<>-][^\s"'`;,()]*)"#,
        // Without quotes it may be the next word of a sentence.
        accept: |v, _| {
            let quoted = v.ends_with(['"', '\'']);
            not_a_placeholder(v.trim_matches(['"', '\'', '\\']))
                && (quoted || letters_and_digits(v))
        },
    },
    // Last, so a value one of the rules above recognised keeps its kind.
    // The name must end in the word (`DEPLOY_TOKEN`, `apiKey`, `SECRET_KEY`):
    // `max_tokens`, `tokenizer` and `api_key_id` name something else. Any
    // environment variable ending in `_KEY` (`OPENAI_KEY`) counts, but not a
    // lower-case one: `cache_key` and `sort_key` are code. A bare value runs
    // to a space, a quote, a backtick, `;` or `,`, so a password with symbols in it
    // (`Str0ngP@ssw0rd!`) goes whole rather than up to its first symbol.
    Rule {
        kind: "secret",
        pattern: r#"(?i)\b{NAME}{QUOTE}?[ \t]*[:=][ \t]*(?P<s>{QUOTED}|[^\s"'`;,]+)"#,
        accept: assigned_secret,
    },
];

/// What the rules for a named value share. A quote may be escaped, once or
/// more, as in JSON inside a string, and so may a line break.
const SHARED: [(&str, &str); 4] = [
    (
        "{NAME}",
        r"(?P<n>[a-z0-9_.-]*?(?:password|passwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|client[_-]?secret)(?:_?key)?|(?-i:[A-Z][A-Z0-9_]*_KEY))",
    ),
    ("{QUOTE}", r#"(?:\\*["'])"#),
    ("{BREAK}", r"\\+(?-i:[nrt])"),
    (
        "{QUOTED}",
        r#""[^"\n]*"|'[^'\n]*'|\\+"[^"\s]*"|\\+'[^'\s]*'"#,
    ),
];

static COMPILED: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    RULES
        .iter()
        // An ASCII word boundary: in Unicode a key glued to a word of another script
        // (`кодsk-ant-…`) has none in front of it. Nor has a name after a line
        // break escaped in a JSON string (`\nAuthorization: …`), so a rule also
        // begins there; the group keeps the break out of what is replaced.
        .map(|r| {
            let pattern = SHARED.iter().fold(
                r.pattern.replace(r"\b", r"(?-u:\b)"),
                |pattern, (name, part)| pattern.replace(name, part),
            );
            let (flags, rest) = match pattern.strip_prefix("(?i)") {
                Some(rest) => ("(?i)", rest),
                None => ("", pattern.as_str()),
            };
            Regex::new(&match rest.strip_prefix(r"(?-u:\b)") {
                Some(rest) if rest.contains("(?P<s>") => {
                    format!(r"{flags}(?:(?-u:\b)|\\(?-i:[nrt])){rest}")
                }
                Some(rest) => format!(r"{flags}(?:(?-u:\b)|\\(?-i:[nrt]))(?P<s>{rest})"),
                None => pattern,
            })
        })
        .map(|r| r.expect("a rule's pattern compiles"))
        .collect()
});

static MARKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[redacted [a-z-]+\]").expect("the marker pattern compiles"));

static MARKS: AtomicU64 = AtomicU64::new(0);

/// `text` with each marker `scrub` left in it replaced by a word no other
/// text holds, for comparing two texts by their words: two markers stand for
/// values that may or may not differ, whatever their kinds, so they are
/// never a word two memories share.
pub fn comparable(text: &str) -> Cow<'_, str> {
    MARKER.replace_all(text, |_: &regex::Captures| {
        format!(" redactedvalue{} ", MARKS.fetch_add(1, Ordering::Relaxed))
    })
}

/// Whether `scrub` replaced something in `text`. Two subjects that hold a
/// marker are not known to name one topic even when they read the same.
pub fn has_marker(text: &str) -> bool {
    MARKER.is_match(text)
}

/// `text` with every credential replaced by `[redacted <kind>]`. Borrowed
/// when there was nothing to replace, which is nearly always.
pub fn scrub(text: &str) -> Cow<'_, str> {
    scrub_noting(text, &mut |_, _, _| {})
}

/// `scrub`, telling `seen` about each replacement: the rule's kind, the text
/// as that rule saw it, and the range it replaced there. For measuring the
/// rules against real text without keeping what they matched.
pub fn scrub_noting<'t>(
    text: &'t str,
    seen: &mut dyn FnMut(&'static str, &str, Range<usize>),
) -> Cow<'t, str> {
    let mut out = Cow::Borrowed(text);
    for (rule, re) in RULES.iter().zip(COMPILED.iter()) {
        if let Some(replaced) = apply(rule, re, &out, seen) {
            out = Cow::Owned(replaced);
        }
    }
    out
}

fn apply(
    rule: &Rule,
    re: &Regex,
    text: &str,
    seen: &mut dyn FnMut(&'static str, &str, Range<usize>),
) -> Option<String> {
    let mut out = String::new();
    let mut last = 0;
    let mut changed = false;
    let mut from = 0;
    while let Some(caps) = re.captures_at(text, from) {
        from = caps.get(0).map_or(text.len(), |all| all.end());
        let Some(m) = caps.name("s").or_else(|| caps.get(0)) else {
            continue;
        };
        let name = caps.name("n").map_or("", |n| n.as_str());
        if !(rule.accept)(m.as_str(), name) {
            // What is not a secret may hold one: `token="$T,password=…"`. A
            // quoted value ends at the next quote, but a bare one can run to
            // the end of the text, and reading each such rest again would take
            // minutes on a long run of `token=token=…`.
            // Known limit: a long bare value is not looked into.
            let quoted = m.as_str().trim_start_matches('\\').starts_with(['"', '\'']);
            if m.start() > caps.get(0).map_or(0, |all| all.start()) && (quoted || m.len() <= 1024) {
                from = m.start();
            }
            continue;
        }
        seen(rule.kind, text, m.range());
        out.push_str(&text[last..m.start()]);
        out.push_str("[redacted ");
        out.push_str(rule.kind);
        out.push(']');
        last = m.end();
        changed = true;
    }
    changed.then(|| {
        out.push_str(&text[last..]);
        out
    })
}

fn mixed_case(value: &str) -> bool {
    value.chars().any(|c| c.is_ascii_uppercase()) && value.chars().any(|c| c.is_ascii_lowercase())
}

fn letters_and_digits(value: &str) -> bool {
    value.chars().any(|c| c.is_ascii_alphabetic()) && value.chars().any(|c| c.is_ascii_digit())
}

/// Long and mixed, the way a generated credential is and a word or a number
/// is not.
fn looks_random(value: &str) -> bool {
    value.chars().count() >= 12 && letters_and_digits(value)
}

/// What documentation writes in a secret's place: a variable, a template
/// slot, a mask, or a value this module already replaced.
fn not_a_placeholder(value: &str) -> bool {
    !(value.is_empty()
        || value.starts_with(['$', '<', '{', '%'])
        || value.starts_with("[redacted")
        || value
            .chars()
            .all(|c| c == '*' || c == 'x' || c == 'X' || c == '.'))
}

/// A password in a URL, unless it is a word: documentation writes
/// `user:password@host` and `x-access-token:YOUR_TOKEN@git.example.com`.
fn not_a_word(value: &str) -> bool {
    not_a_placeholder(value)
        && value
            .chars()
            .any(|c| !(c.is_ascii_alphabetic() || c == '_' || c == '-'))
}

/// The generic `password = …` rule. Under a name that says password,
/// secret, token or access, or a service's `…_API_KEY`, any value of eight or
/// more with letters and digits that is not a placeholder, a path or a URL:
/// code assigned there (`token = tokens[0]`) goes too, because telling it
/// from a generated password by its shape let passwords through. `password:
/// string` and `token = getToken()` have no digit and stay. Under a name
/// that is as often not a credential, only a generated-looking value that
/// is not a path. Under any other name, a quoted literal with letters and
/// digits, or a bare value that reads as generated.
fn assigned_secret(value: &str, name: &str) -> bool {
    let opened = value.trim_start_matches('\\');
    let quoted = opened.len() >= 2 && opened.starts_with(['"', '\'']);
    let inner = if quoted {
        let inner = &opened[1..opened.len() - 1];
        // The backslashes of an escaped closing quote are not the value's.
        if opened.len() < value.len() {
            inner.trim_end_matches('\\')
        } else {
            inner
        }
    } else {
        value
    };
    if !not_a_placeholder(inner) || (quoted && inner.contains(char::is_whitespace)) {
        return false;
    }
    let long_mixed = inner.chars().count() >= 8 && letters_and_digits(inner);
    if always_a_secret(name) {
        return !(is_a_path(inner) || inner.contains("://")) && long_mixed;
    }
    if not_always_a_secret(name) {
        let path = is_a_path(inner) || inner.contains('/');
        return !path && looks_random(inner) && switches(inner) >= 3;
    }
    if quoted {
        return long_mixed;
    }
    looks_random(value) && switches(value) >= 3
}

/// Known limit: a path to another computer, `\\server\share`, is not known.
fn is_a_path(value: &str) -> bool {
    let drive = |b: &[u8]| matches!(b, [d, b':', b'/' | b'\\', ..] if d.is_ascii_alphabetic());
    value.starts_with(['/', '.', '~']) || drive(value.as_bytes())
}

/// A name that holds a credential whatever is assigned to it.
fn always_a_secret(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    credential_variable(name)
        || ["passw", "secret", "token", "access"]
            .iter()
            .any(|w| lower.contains(w))
}

/// An upper-case `…_KEY` (`STORAGE_KEY`, `CACHE_KEY`, `X_API_KEY`) is as
/// often a slot, a partition or a header name, and a private key as often
/// the path to its file; a name that also says password, secret, token or
/// access key always holds a credential.
fn not_always_a_secret(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let always = ["passw", "secret", "token", "access"]
        .iter()
        .any(|w| lower.contains(w));
    let upper_key = name.ends_with("_KEY") && !name.contains(|c: char| c.is_ascii_lowercase());
    !always && (upper_key || lower.contains("private"))
}

/// An environment variable that holds a credential whatever its shape: upper
/// case and saying password, secret, token or access (`HF_TOKEN`,
/// `DB_PASSWORD`), or `API_KEY` with a service's name or none in front
/// (`DEPLOY_API_KEY`). A one-letter prefix is a header's: `X_API_KEY`.
fn credential_variable(name: &str) -> bool {
    if name.contains(|c: char| c.is_ascii_lowercase()) {
        return false;
    }
    let service = name
        .strip_suffix("API_KEY")
        .is_some_and(|p| p.is_empty() || (p.len() > 2 && p.ends_with('_')));
    service
        || ["PASSW", "SECRET", "TOKEN", "ACCESS"]
            .iter()
            .any(|w| name.contains(w))
}

/// How many times `value` goes from a letter to a digit or back.
fn switches(value: &str) -> usize {
    let classes: Vec<bool> = value
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.is_ascii_digit())
        .collect();
    classes.windows(2).filter(|w| w[0] != w[1]).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Built at run time so this file does not itself carry anything that
    /// looks like a credential to a scanner.
    fn fake(prefix: &str, body: &str, n: usize) -> String {
        format!("{prefix}{}", &body.repeat(n.div_ceil(body.len()))[..n])
    }

    fn redacted(text: &str, kind: &str) {
        let out = scrub(text);
        assert!(
            out.contains(&format!("[redacted {kind}]")),
            "{kind} not caught in {text:?}: {out:?}"
        );
    }

    /// `text` loses its one secret, and so does the same text inside a JSON
    /// string, and that inside another.
    fn goes(text: &str, want: &str) {
        assert_eq!(scrub(text), want);
        let (before, after) = want.split_once("[redacted secret]").unwrap();
        let secret = &text[before.len()..text.len() - after.len()];
        let secret = secret.trim_matches(['"', '\'']);
        let escape = |t: &str| {
            let t = serde_json::to_string(t).unwrap();
            t[1..t.len() - 1].to_string()
        };
        let once = escape(text);
        for text in [escape(&once), once] {
            let out = scrub(&text);
            assert!(!out.contains(secret) && has_marker(&out), "{out}");
            assert_eq!(scrub(&out), out);
        }
    }

    fn kept(text: &str) {
        assert_eq!(scrub(text), text, "a non-secret was changed");
    }

    #[test]
    fn what_key_show_prints_is_redacted() {
        let key = "f".repeat(8) + &"0a".repeat(28);
        let header = "· the key to /Users/u/.delias/delias.db, from the login Keychain \
                      (service delias). Keep it somewhere safe";
        for shown in [
            // Today's printout, wherever it lands.
            format!(
                "<bash-stdout>delias-key-{key}\n</bash-stdout><bash-stderr>{header}\n</bash-stderr>"
            ),
            format!("the key is delias-key-{key}."),
            // An earlier version's bare key, as an agent's prompt shell records it
            // (stdout first) and as a terminal merging the two shows it.
            format!("<bash-stdout>{key}\n</bash-stdout><bash-stderr>{header}\n</bash-stderr>"),
            format!("{header}\n{key}"),
        ] {
            let out = scrub(&shown);
            assert!(!out.contains(&key), "{out}");
            assert!(out.contains("[redacted store-key]"), "{out}");
        }
        // A sha256 sum on its own is not a key.
        kept(&format!("sha256 {key}  delias-aarch64-apple-darwin.tar.gz"));
        kept(&format!("the key to the release is its checksum:\n{key}"));
    }

    #[test]
    fn a_private_key_block_goes_whole() {
        let key = format!(
            "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n{}\n-----END OPENSSH PRIVATE KEY-----",
            fake("b3Bl", "bnNzaC1rZXktdjEAAAA", 60),
            fake("", "AAAABG5vbmU", 40)
        );
        let text = format!("here it is:\n{key}\nand that was the deploy key");
        assert_eq!(
            scrub(&text),
            "here it is:\n[redacted private-key]\nand that was the deploy key"
        );
        // Named in prose, with no body: the rest of the sentence stays.
        assert_eq!(
            scrub("the file starts with -----BEGIN RSA PRIVATE KEY----- and then base64"),
            "the file starts with [redacted private-key] and then base64"
        );
        kept(
            "-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE\n-----END PUBLIC KEY-----",
        );
        kept("-----BEGIN CERTIFICATE-----");
    }

    #[test]
    fn a_private_key_takes_only_what_a_key_is_written_in() {
        let body: Vec<String> = (0..4)
            .map(|i| fake("MIIE", &format!("vQ{i}BADANBgkq"), 64))
            .collect();
        // Inside a JSON string, cut off before its END: the body goes too.
        let json = format!(
            r#"{{"type":"service_account","private_key":"-----BEGIN PRIVATE KEY-----\n{}\n","client_email":"ci@example.iam"}}"#,
            body.join("\\n")
        );
        assert_eq!(
            scrub(&json),
            r#"{"type":"service_account","private_key":"[redacted private-key]","client_email":"ci@example.iam"}"#
        );
        // The same with its END, and an encrypted PEM with header lines,
        // indented the way a YAML block holds it.
        let ended = format!(
            r#""-----BEGIN RSA PRIVATE KEY-----\n{}\n-----END RSA PRIVATE KEY-----\n""#,
            body.join("\\n")
        );
        assert_eq!(scrub(&ended), r#""[redacted private-key]\n""#);
        // JSON inside a JSON string: escaped twice.
        let twice = format!(
            r#"{{\"private_key\":\"-----BEGIN PRIVATE KEY-----\\n{}\\n\"}}"#,
            body.join("\\\\n")
        );
        assert_eq!(
            scrub(&twice),
            r#"{\"private_key\":\"[redacted private-key]\"}"#
        );
        let pem = format!(
            "key: |\n  -----BEGIN RSA PRIVATE KEY-----\n  Proc-Type: 4,ENCRYPTED\n  DEK-Info: AES-128-CBC,3F17F5316E2BAC89\n\n  {}\n  -----END RSA PRIVATE KEY-----\nport: 22",
            body.join("\n  ")
        );
        assert_eq!(scrub(&pem), "key: |\n  [redacted private-key]\nport: 22");
        // A header in prose and an END far away: the text between is not a key.
        let prose = "the header -----BEGIN RSA PRIVATE KEY----- opens it. ".to_string()
            + &"Rotate deploy keys every quarter. ".repeat(2000)
            + "It closes with -----END RSA PRIVATE KEY----- at the end.";
        let out = scrub(&prose);
        assert_eq!(
            out.len(),
            prose.len() - "-----BEGIN RSA PRIVATE KEY-----".len() + "[redacted private-key]".len()
        );
        assert!(out.contains("Rotate deploy keys every quarter."));
    }

    /// A key cut off before its END takes its own lines and stops: the
    /// line after it, a note or a word on the next line, stays.
    #[test]
    fn a_cut_off_private_key_leaves_the_next_line() {
        let body = [
            fake("MIIE", "vQ0BADANBgkq", 64),
            fake("", "hkiG9w0BAQEF", 40),
        ]
        .join("\n");
        let head = "-----BEGIN PRIVATE KEY-----";
        for after in [
            "The key above was truncated",
            "Note: rotate it tomorrow",
            "Re-check: rotate it tomorrow",
            "Thanks",
        ] {
            assert_eq!(
                scrub(&format!("{head}\n{body}\n{after}")),
                format!("[redacted private-key]\n{after}")
            );
        }
        assert_eq!(
            scrub(&format!(
                "{head}\r\n{}\r\nThe end",
                body.replace('\n', "\r\n")
            )),
            "[redacted private-key]\r\nThe end"
        );
        assert_eq!(
            scrub(&format!(
                "{head}\n{body}\nAbCd\n-----END PRIVATE KEY-----\nThanks"
            )),
            "[redacted private-key]\nThanks"
        );
        assert_eq!(
            scrub(&format!("begins {head}\nand ends")),
            "begins [redacted private-key]\nand ends"
        );
    }

    /// An upper-case `…_KEY` that names a slot, a partition or a header,
    /// and a private key named by the path to its file, are code worth
    /// remembering; a generated value under the same names is not.
    #[test]
    fn keys_that_name_a_slot_or_a_file_are_kept() {
        kept("const STORAGE_KEY = \"delias-theme-v1\"");
        kept("STORAGE_KEY = 'todos-v2'");
        kept("CACHE_KEY = \"user:42:profile\"");
        kept("IDEMPOTENCY_KEY: \"order-2024-11\"");
        kept("PARTITION_KEY=\"tenant_id2\"");
        kept("PRIMARY_KEY=\"id_v2_2024\"");
        kept("X_API_KEY=\"abc12345\"");
        kept("private_key: \"keys/dev2.pem\"");
        kept("privateKey: \"./certs/id_ed25519\"");
        // Paths whose file name alone would read as generated.
        kept("privateKey: \"certs/k3y9x2b7q4m1.pem\", PRIVATE_KEY=~/k3y9x2b7q4m1");
        kept("PRIVATE_KEY='.k3y9x2b7q4m1'");
        kept(r"PRIVATE_KEY=C:\k3y9x2b7q4m1");
        // A shell reading the value from somewhere else.
        kept("export DEPLOY_API_KEY=\"$(grep -E '^DEPLOY_API_KEY=' .env | cut -d= -f2-)\"");
        kept("K=$(grep -E '^DEPLOY_API_KEY=' .env2 | cut -d= -f2 | tr -d 'x1 y2 z3')");
        let value = fake("", "Zx9kQ2mL7vB4", 32);
        redacted(&format!("X_API_KEY=\"{value}\""), "secret");
        redacted(&format!("privateKey: \"{value}\""), "secret");
        redacted(&format!("STORAGE_KEY = '{value}'"), "secret");
        // A name that says secret, token or password keeps the looser test.
        redacted("SECRET_KEY = \"abc12345\"", "secret");
        redacted("db_password: 'id_v2_2024'", "secret");
    }

    /// Thousands of headers with no END take time in proportion to the
    /// text, not to the text times the headers.
    #[test]
    fn long_runs_of_names_without_a_secret_are_cheap() {
        let started = std::time::Instant::now();
        for unit in [
            "token=",
            "token://a:",
            r#"token=\"$"#,
            r"token=\",
            "token='\"",
        ] {
            kept(&unit.repeat(200_000 / unit.len()));
        }
        assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
    }

    #[test]
    fn many_headers_without_an_end_are_cheap() {
        let text = "-----BEGIN PRIVATE KEY----- x\n".repeat(20_000);
        let started = std::time::Instant::now();
        let out = scrub(&text);
        let took = started.elapsed();
        assert_eq!(out, "[redacted private-key] x\n".repeat(20_000));
        // In proportion it takes 0.2 s here, text times headers 131 s; a busy CI machine needed 2.6 s.
        assert!(took < std::time::Duration::from_secs(20), "{took:?}");
    }

    #[test]
    fn source_host_and_registry_tokens() {
        redacted(&fake("glpat-", "xY9_zW3-aB", 20), "gitlab-token");
        redacted(&fake("hf_", "AbCdEfGhIjKlMnOp", 34), "huggingface-token");
        redacted(
            &format!("NPM_TOKEN {}", fake("npm_", "a1B2c3D4e5F6", 36)),
            "npm-token",
        );
        kept("glpat- tokens, glpat-short, hf_hub_download and npm_config_registry");
        kept("hf_abcdefghijklmnopqrstuvwxyzabcdefgh is one identifier");
        kept("npm_package_version and npm_lifecycle_event are set by npm");
    }

    #[test]
    fn a_key_glued_to_a_non_ascii_word_is_caught() {
        redacted(&fake("кодsk-ant-api03-", "Ab3_x-9Zq", 95), "anthropic-key");
        redacted(&fake("ключ:ghp_", "a1B2c3D4e5", 36), "github-token");
        kept("модульsk-preprocessing-pipeline-module");
    }

    #[test]
    fn azure_and_hex_private_keys() {
        let account = fake("", "Eby8vdM02xNOcqFlqUwJPLlmEtlCDXJ1OUzFT50uSRZ6IFsu", 86) + "==";
        assert_eq!(
            scrub(&format!(
                "DefaultEndpointsProtocol=https;AccountName=acct;AccountKey={account};EndpointSuffix=core.windows.net"
            )),
            "DefaultEndpointsProtocol=https;AccountName=acct;AccountKey=[redacted azure-key];EndpointSuffix=core.windows.net"
        );
        kept("AccountKey=<your key> and AccountKey= is required");
        let hex = fake("0x", "4c0883a69102937d6231471b5dbb6204fe512961708279f1", 64);
        assert_eq!(
            scrub(&format!("PRIVATE_KEY={hex}")),
            "PRIVATE_KEY=[redacted secret]"
        );
        redacted(&format!("private_key: \"{hex}\""), "secret");
        kept("PRIVATE_KEY=0x0 and private_key_path = \"keys/dev.pem\"");
    }

    #[test]
    fn more_names_a_secret_goes_under() {
        let value = fake("", "Zx9kQ2mL7vB4", 32);
        assert_eq!(
            scrub(&format!("curl -H \"X-Api-Key: {value}\" https://api")),
            "curl -H \"X-Api-Key: [redacted secret]\" https://api"
        );
        redacted(&format!("OPENAI_KEY={value}"), "secret");
        redacted(&format!("TOKENATOR_KEY=\"{value}\""), "secret");
        kept("-H \"X-Api-Key: $API_KEY\" sends the X-Api-Key header");
        kept("cache_key = \"user42profile\", sort_key: \"created_at2\"");
        kept("PRIMARY_KEY=id SORT_KEY=created_at KEY_PATH=/etc/key");
    }

    #[test]
    fn aws_keys() {
        redacted(
            &format!("id {}", fake("AKIA", "Q3EXAMPLE7KEYID", 16)),
            "aws-access-key",
        );
        redacted(&fake("ASIA", "Z9Y8X7W6", 16), "aws-access-key");
        let secret = fake("", "wJalrXUtnFEMI7K7MDENGbPxRfiCY", 40);
        assert_eq!(
            scrub(&format!(
                "aws_secret_access_key = {secret}\nregion = eu-west-1"
            )),
            "aws_secret_access_key = [redacted aws-secret-key]\nregion = eu-west-1"
        );
        redacted(
            &format!("AWS_SECRET_ACCESS_KEY=\"{secret}\""),
            "aws-secret-key",
        );
        // Too short for an id, or lower case: names, not keys.
        kept("AKIA1234 is not a key, nor is akiaabcdefghijklmnop");
        kept("aws_secret_access_key = os.environ[\"AWS_SECRET\"]");
    }

    #[test]
    fn github_tokens() {
        for p in ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"] {
            redacted(&fake(p, "a1B2c3D4e5", 36), "github-token");
        }
        redacted(&fake("github_pat_", "11ABCDEFG0_xyz", 82), "github-token");
        kept("set GH_TOKEN in the workflow; ghp_ tokens are classic ones");
    }

    #[test]
    fn provider_keys_keep_their_own_kind() {
        redacted(&fake("sk-ant-api03-", "Ab3_x-9Zq", 95), "anthropic-key");
        redacted(&fake("sk-or-v1-", "0f3a9c", 64), "openrouter-key");
        redacted(&fake("sk-proj-", "T3BlbkFJ9x_Q-a2", 120), "openai-key");
        redacted(&fake("sk-", "a1b2C3d4E5f6", 48), "openai-key");
        // A kebab-case name, prose, and an unfinished prefix.
        kept("the sk-preprocessing-pipeline-module is in sk- prose");
        kept("keys look like sk-ant-... and sk-or-v1-...");
    }

    #[test]
    fn slack_google_stripe() {
        redacted(&fake("xoxb-", "1234567890-AbCd", 50), "slack-token");
        redacted(&fake("xoxp-", "98765-zyXw", 40), "slack-token");
        kept("xoxb-tokens are bot tokens");
        redacted(
            &format!("key={}&q=1", fake("AQ.Ab8", "RN6x_k-3Lm", 47)),
            "google-api-key",
        );
        redacted(
            &format!("key={}&q=1", fake("AIza", "SyD9x_k-3Lm", 35)),
            "google-api-key",
        );
        kept("AIzaSy is how they begin");
        kept("AQ.Ab8 is how the new ones begin");
        redacted(
            &fake("sk_live_", "4eC39HqLyjWDarjtT1zdp7dc", 24),
            "stripe-live-key",
        );
        redacted(&fake("rk_test_", "51H2xY9", 30), "stripe-test-key");
        kept("pk_live_ keys are publishable and sk_live_ is the prefix");
    }

    #[test]
    fn jwts() {
        let jwt = format!(
            "{}.{}.{}",
            fake("eyJ", "hbGciOiJIUzI1NiJ9", 20),
            fake("eyJ", "zdWIiOiIxMjM0NTY3ODkwIn0", 30),
            fake("", "SflKxwRJSMeKKF2QT4fwpM", 43)
        );
        assert_eq!(
            scrub(&format!("token {jwt} expired")),
            "token [redacted jwt] expired"
        );
        // A base64 data URL begins with something else, and one part is not three.
        kept("data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk");
        kept("eyJhbGciOiJIUzI1NiJ9 is only a header");
    }

    #[test]
    fn bearer_tokens_keep_the_header_name() {
        let token = fake("", "x8Fq2LmZ0pQ7rT", 40);
        assert_eq!(
            scrub(&format!(
                "curl -H \"Authorization: Bearer {token}\" https://api"
            )),
            "curl -H \"Authorization: Bearer [redacted bearer-token]\" https://api"
        );
        kept("-H \"Authorization: Bearer $TOKEN\"");
        kept("format!(\"Bearer {}\", self.key) goes in the authorization header");
    }

    #[test]
    fn a_password_in_a_url_goes_and_the_rest_stays() {
        assert_eq!(
            scrub("DATABASE_URL=postgres://app:s3cr3t-pw@db.internal:5432/prod"),
            "DATABASE_URL=postgres://app:[redacted url-password]@db.internal:5432/prod"
        );
        kept("https://example.com:8080/path@v2 and git@git.example.com:owner/repo.git");
        kept("redis://user:${REDIS_PASSWORD}@cache:6379 or postgres://u:****@h");
        // No user name, only a password.
        assert_eq!(
            scrub("REDIS_URL=redis://:s3cretpw9@cache:6379/0"),
            "REDIS_URL=redis://:[redacted url-password]@cache:6379/0"
        );
        kept("redis://:${REDIS_PASSWORD}@cache and http://:8080/x@y");
        // What documentation writes in the password's place.
        kept(
            "postgresql://user:password@host/db or https://x-access-token:YOUR_TOKEN@git.example.com/o/r",
        );
    }

    #[test]
    fn assignments_lose_only_values_that_look_like_secrets() {
        let value = fake("", "Zx9kQ2mL7vB4", 24);
        assert_eq!(
            scrub(&format!("API_KEY={value}")),
            "API_KEY=[redacted secret]"
        );
        assert_eq!(
            scrub("db_password: \"s3cr3t-pass\""),
            "db_password: [redacted secret]"
        );
        redacted(&format!("\"client_secret\": \"{value}\""), "secret");
        redacted(&format!("DEPLOY_TOKEN={value}"), "secret");
        // Code and types.
        kept("password: string,");
        kept("max_tokens: 4096, input_tokens=1234567890123");
        kept("api_key: config.api_key.clone()");
        kept("secret::scrub is called before the token: field is read");
        kept("token = \"\" and password = \"<your password>\" and secret: \"$SECRET\"");
        // Each of these fired on real transcripts before the rule was tightened.
        kept("api_key: \"your-api-key\", 'MODEL_API_KEY': 'None', tokenize='trigram'");
        kept("pub static RULE_TOKENS: std::sync::atomic::AtomicU64 = AtomicU64::new(0);");
        kept("EUR/1M tokens: model-5.6-large 0.20 in, subagent_tokens: 31139");
        kept("session_token: SessionDigest, api_key: model-5.6-large-mini");
        kept("api_key_id = \"apikey_01Rj2N85\", API_KEY_ENV = 'PROVIDER_KEY'");
        kept("TOKENIZER_BASE_URL=https://api.example.com/v1, \"totalTokens\": \"int\"");
    }

    /// The same text inside a JSON or shell string, its quotes escaped once or
    /// more, loses what it loses when written plainly, and nothing else.
    #[test]
    fn escaped_quotes_hide_no_secret() {
        let secrets = [
            r#"{"password":"Str0ngPassw0rd99","user":"ana"}"#,
            r#"{"password" : "Str0ngP@ss/w0rd!", "user": "ana"}"#,
            r#"{'apiKey': 'a1b2c3d4e5f6g7h8', 'user': 'ana'}"#,
            r#"password="Str0ngPassw0rd99" next"#,
            r#"{"aws_secret_access_key":"AWS"}"#,
            r#"{"Authorization":"Bearer a1b2c3d4e5f6g7h8"}"#,
            r#"{"Authorization":"Basic dXNlcjpwYXNzd29yZA=="}"#,
        ];
        let kept = [
            r#"{"max_tokens":"4096","token":"$TOKEN"}"#,
            r#"{"password":"","hint":"two words 12345"}"#,
            r#"{"password":"at least 8 characters"}"#,
        ];
        let escape = |t: &str| {
            t.replace('\\', r"\\")
                .replace('"', r#"\""#)
                .replace('\'', r"\'")
        };
        for plain in secrets {
            let plain = &plain.replace("AWS", &fake("", "wJalrXUtnFEMI7K7MDENGbPxRfiCY", 40));
            let (once, clean) = (escape(plain), scrub(plain).into_owned());
            assert!(has_marker(&clean), "{plain}");
            for (text, clean) in [
                (escape(&once), escape(&escape(&clean))),
                (once, escape(&clean)),
            ] {
                assert_eq!(scrub(&text), clean);
                assert_eq!(scrub(&clean), clean);
            }
        }
        for plain in kept {
            let once = escape(plain);
            assert_eq!(scrub(&escape(&once)), escape(&once));
            assert_eq!(scrub(&once), once);
        }
        // A value that is no secret does not hide one in it or after it, and
        // an escaped line break does not hide the name after it.
        for text in [
            r#""export DB_SECRET=\"postgres://db.host/app?user=a&password=Str0ngPassw0rd99\"""#,
            r#"DB_SECRET="postgres://db.host/app?user=a&password=Str0ngPassw0rd99""#,
            r#"{\"secret\":\"{'password':'Str0ngPassw0rd99'}\"}"#,
            r#""TOKEN=\"$T,password=Str0ngPassw0rd99\"""#,
            r#"{"token":"","password":"Str0ng1\"xyz"}"#,
            r#"{"raw":"token\nHost: a\nAuthorization: Bearer Str0ngPassw0rd99"}"#,
            r#"{"env":"token\r\nOPENAI_KEY=Str0ng4e5f6g7h8"}"#,
            r#"{\"token\":\"\",\"password\":\"Str0ngPassw0rd99\"}"#,
            r#""echo \"token=\" && DB_PASSWORD=Str0ngPassw0rd99""#,
        ] {
            let out = scrub(text);
            assert!(!out.contains("Str0ng"), "{out}");
            assert_eq!(scrub(&out), out);
        }
        let key = fake("ghp_", "a1B2c3D4", 36);
        assert_eq!(
            scrub(&format!(r"A=1\n{key}\nB=2")),
            r"A=1\n[redacted github-token]\nB=2"
        );
    }

    /// A generated password with symbols in it goes whole: nothing of it is
    /// left beside the marker.
    #[test]
    fn a_password_with_symbols_goes_whole() {
        for (text, want) in [
            ("password: kX9#mP2$vL7@qR4!", "password: [redacted secret]"),
            (
                "DB_PASSWORD=x8#Kq2!mZ9@pL4",
                "DB_PASSWORD=[redacted secret]",
            ),
            (
                "Server=db;User Id=sa;Password=Str0ngP@ssw0rd!;",
                "Server=db;User Id=sa;Password=[redacted secret];",
            ),
            (
                "ADMIN_PASSWORD=Tr0ub4dor&3xyzzy99",
                "ADMIN_PASSWORD=[redacted secret]",
            ),
            (
                "DB_PASSWORD=kX9mP2vL7qR4!wT8",
                "DB_PASSWORD=[redacted secret]",
            ),
            (
                "client_secret=kX9-mP2_vL7.qR4~wT8 next",
                "client_secret=[redacted secret] next",
            ),
        ] {
            goes(text, want);
        }
        // Named and given with no sign between them, as a command takes it.
        for (text, want) in [
            (
                "setx DB_PASSWORD kX9mP2vL7qR4",
                "setx DB_PASSWORD [redacted secret]",
            ),
            (
                r#"setx.exe /M API_TOKEN "gh8Kq2mZ9pL4xW7""#,
                "setx.exe /M API_TOKEN [redacted secret]",
            ),
            (
                r#"[Environment]::SetEnvironmentVariable("DB_PASSWORD", "kX9mP2vL7qR4", "User")"#,
                r#"[Environment]::SetEnvironmentVariable("DB_PASSWORD", [redacted secret], "User")"#,
            ),
            (
                "Set-Item Env:DB_PASSWORD kX9mP2vL7qR4",
                "Set-Item Env:DB_PASSWORD [redacted secret]",
            ),
            (
                r"Set-Item -Path Env:\DB_PASSWORD -Value 'kX9mP2vL7qR4'",
                r"Set-Item -Path Env:\DB_PASSWORD -Value [redacted secret]",
            ),
            (
                "mysqldump --user root --password kX9mP2vL7qR4 shop",
                "mysqldump --user root --password [redacted secret] shop",
            ),
            (
                "Connect-Shop -Token gh8Kq2mZ9pL4 -Verbose",
                "Connect-Shop -Token [redacted secret] -Verbose",
            ),
            (
                r#"ConvertTo-SecureString "correct horse battery" -AsPlainText -Force"#,
                "ConvertTo-SecureString [redacted secret] -AsPlainText -Force",
            ),
            (
                "ConvertTo-SecureString -String kX9mP2vL7qR4 -AsPlainText",
                "ConvertTo-SecureString -String [redacted secret] -AsPlainText",
            ),
            (
                "ConvertTo-SecureString -String:'correct horse' -Force",
                "ConvertTo-SecureString -String:[redacted secret] -Force",
            ),
            (
                "'correct horse' | ConvertTo-SecureString -AsPlainText -Force",
                "[redacted secret] | ConvertTo-SecureString -AsPlainText -Force",
            ),
            (
                "deploy --token -kX9mP2vL7qR4tZ --now",
                "deploy --token [redacted secret] --now",
            ),
            (
                "deploy -Password -Token kX9mP2vL7qR4 -Force",
                "deploy -Password -Token [redacted secret] -Force",
            ),
            // After an option that takes no value.
            (
                "tool --no-password --token gh8Kq2mZ9pL4xW7",
                "tool --no-password --token [redacted secret]",
            ),
            (
                "Connect-Shop -UseToken -Password kX9mP2vL7qR4",
                "Connect-Shop -UseToken -Password [redacted secret]",
            ),
            (
                r#"{"args": ["--no-token", "--api-key", "gh8Kq2mZ9pL4xW7"]}"#,
                r#"{"args": ["--no-token", "--api-key", [redacted secret]]}"#,
            ),
            (
                "\"args\": [\n  \"--token\",\n  \"gh8Kq2mZ9pL4xW7\"\n]",
                "\"args\": [\n  \"--token\",\n  [redacted secret]\n]",
            ),
            (
                "run\n--password kX9mP2vL7qR4",
                "run\n--password [redacted secret]",
            ),
            // After a line break, which is a letter once it is escaped.
            (
                "run\nsetx DB_PASSWORD kX9mP2vL7qR4\nend",
                "run\nsetx DB_PASSWORD [redacted secret]\nend",
            ),
            (
                "run\nSet-Item env:DB_PASSWORD kX9mP2vL7qR4",
                "run\nSet-Item env:DB_PASSWORD [redacted secret]",
            ),
            (
                "export STORAGE_KEY=k3y9x2b7q4m1w8z5\nFOO=1",
                "export STORAGE_KEY=[redacted secret]\nFOO=1",
            ),
            (
                "Set-Item Env:DB_PASSWORD -Value:kX9mP2vL7qR4",
                "Set-Item Env:DB_PASSWORD -Value:[redacted secret]",
            ),
            (
                "(Connect-Shop @(-Token gh8Kq2mZ9pL4 -Verbose))",
                "(Connect-Shop @(-Token [redacted secret] -Verbose))",
            ),
        ] {
            goes(text, want);
        }
        kept("tool --no-password shop2database and ConvertTo-SecureString makes one, as we saw");
        kept("mysqldump -u root --password --port=3307 shop");
        kept(r#"{"args": ["--password", "--port=3307"]} and --token, oauth2pkce"#);
        kept("setx PATH C:/tools2 and setx DELIAS_PORT 5801 and Set-Item Env:MODE dev2");
        kept("use --password-stdin or --password <KEY> or --token $TOKEN2 or --token \"$env:T2\"");
        kept("the --secret flag of 2 commands, and --max-tokens 4096 with --token-limit 8k");
        kept("ConvertTo-SecureString $plain -AsPlainText -Force");
        kept("'$plain' | ConvertTo-SecureString -AsPlainText -Force");
        kept("tool --token -verbose --password --force-with-lease");
        kept(r"SECRET_FILE=keys\db2.txt");
        // Code without a digit under the same names stays; code with one goes
        // too, because its shape cannot tell it from a password.
        kept("password = getpass() and secret = os.environ[\"S\"] and token = getToken()");
        kept("DB_PASSWORD=settings.db_password, `password: Option<String>`");
        kept("TOKEN_URL=https://auth.example.com/oauth2/token and SECRET_FILE=/run/secrets/db2");
        kept(r"TOKEN_FILE=C:\Users\me\token1.txt and SECRET_FILE: 'd:/keys/db2.txt'");
        kept(r#"{"secret_file": "C:\\Users\\me\\token1.txt"}"#);
        for (text, want) in [
            ("let token = tokens[0];", "let token = [redacted secret];"),
            ("token = base64.b64encode(raw)", "token = [redacted secret]"),
            (
                "password = hash_password_v2(raw)",
                "password = [redacted secret]",
            ),
        ] {
            assert_eq!(scrub(text), want);
        }
        // Passwords with dots and brackets in them go whole.
        for (text, want) in [
            (
                "Set DB_PASSWORD=Xk29pLm4Q8z.",
                "Set DB_PASSWORD=[redacted secret]",
            ),
            (
                "The staging login is password=Ab3Cd5Ef7Gh9.",
                "The staging login is password=[redacted secret]",
            ),
            ("DB_PASSWORD=x8Kq2.mZ9pL4", "DB_PASSWORD=[redacted secret]"),
            ("password=Ab3.Cd5.Ef7.Gh9x", "password=[redacted secret]"),
            (
                "DB_PASSWORD=pass(w0rd)xyz9",
                "DB_PASSWORD=[redacted secret]",
            ),
            ("DB_PASSWORD=hunter22.", "DB_PASSWORD=[redacted secret]"),
            ("DB_PASSWORD=x8Kq2(mZ9pL4", "DB_PASSWORD=[redacted secret]"),
            ("DB_PASSWORD=x8Kq2[mZ9!pL4", "DB_PASSWORD=[redacted secret]"),
            ("API_TOKEN=gh8Kq2mZ9(pL4xW7", "API_TOKEN=[redacted secret]"),
            ("API_TOKEN=a1b2c3d4(e5f6", "API_TOKEN=[redacted secret]"),
            ("password=Ab3Cd5Ef7Gh9(xY", "password=[redacted secret]"),
            ("DB_PASSWORD=Summer2024(!)", "DB_PASSWORD=[redacted secret]"),
            (
                "DB_PASSWORD=x8Kq2(m).Z9pL4",
                "DB_PASSWORD=[redacted secret]",
            ),
        ] {
            assert_eq!(scrub(text), want);
        }
    }

    /// Under a variable a credential always goes in, a short value goes too.
    #[test]
    fn credential_variables_lose_any_value() {
        for name in [
            "OPENAI_API_KEY",
            "DEPLOY_API_KEY",
            "API_KEY",
            "HF_TOKEN",
            "GH_TOKEN",
            "TOKENATOR_KEY",
            "AWS_SECRET_ACCESS_KEY",
        ] {
            assert_eq!(
                scrub(&format!("{name}=ab12cd34")),
                format!("{name}=[redacted secret]")
            );
        }
        kept("OPENAI_API_KEY=your-key-here GH_TOKEN=${{ secrets.GH_TOKEN }}");
        kept("HF_TOKEN=$HF_TOKEN_V2 API_KEY=<api-key-v2>");
        kept("OPENAI_API_KEY=os.getenv(\"K\") HF_TOKEN=~/.cache/token1");
        kept("X_API_KEY=ab12cd34 MAX_TOKENS=4096");
    }

    #[test]
    fn basic_auth_loses_its_credentials() {
        assert_eq!(
            scrub("curl -H \"Authorization: Basic dXNlcjpwYXNzd29yZA==\" https://api"),
            "curl -H \"Authorization: Basic [redacted basic-auth]\" https://api"
        );
        kept("-H \"Authorization: Basic $CREDS\" uses basic auth");
    }

    #[test]
    fn a_kebab_case_name_after_sk_is_not_a_key() {
        kept("the sk-learn-compat-layer-v2-module is vendored");
    }

    #[test]
    fn identifiers_that_look_random_are_not_secrets() {
        kept("commit b0a3995c1f2e8d7a6b5c4d3e2f1a0b9c8d7e6f5a is on main");
        kept("memory 0193a5f2-7c3e-7d4b-9a1f-2e3d4c5b6a79 was superseded");
        kept("sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08");
    }

    #[test]
    fn scrubbing_twice_changes_nothing_more() {
        let text = format!(
            "API_KEY=\"{}\" and {} and postgres://a:{}@h",
            fake("sk-", "a1b2C3d4E5f6", 48),
            fake("ghp_", "a1B2c3D4e5", 36),
            "pw123"
        );
        let once = scrub(&text).into_owned();
        assert_ne!(once, text);
        assert_eq!(scrub(&once), once);
        assert!(once.contains("[redacted openai-key]"), "{once}");
    }

    #[test]
    fn nothing_to_replace_borrows() {
        assert!(matches!(scrub("plain words"), Cow::Borrowed(_)));
    }
}
