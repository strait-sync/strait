// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What Git prints, read: its complaints, its version, ref listings and push results.

use std::collections::BTreeMap;

use url::Url;

use super::Pushed;
use crate::store::Refs;

/// Git's own `fatal:` and `error:` lines, with each URL cut to its origin. A process log
/// never carries the forge's words (its `remote:` lines) or a path, which names an owner
/// (ADR 0016).
pub(super) fn complaint(stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let lines: Vec<String> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("fatal:") || line.starts_with("error:"))
        .map(|line| {
            line.split(' ')
                .map(|word| {
                    let quote = |c: char| c == '\'' || c == '"';
                    match Url::parse(word.trim_matches(quote)) {
                        Ok(url) if url.has_host() => url.origin().ascii_serialization(),
                        _ => word.to_string(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    if lines.is_empty() {
        "git failed".to_string()
    } else {
        lines.join("; ")
    }
}

pub(super) fn parse_version(output: &str) -> Option<(u32, u32)> {
    let version = output.trim().strip_prefix("git version ")?;
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// `<id><separator><ref>` lines, keeping branches and tags only when `filter` is set.
pub(super) fn parse_refs(output: &str, separator: char, filter: bool) -> Refs {
    output
        .lines()
        .filter_map(|line| line.split_once(separator))
        .filter(|(_, name)| {
            !filter || name.starts_with("refs/heads/") || name.starts_with("refs/tags/")
        })
        .map(|(id, name)| (name.to_string(), id.to_string()))
        .collect()
}

/// `git push --porcelain`'s ref lines: `<flag>\t<from>:<to>\t<summary>`.
pub(super) fn parse_push(output: &str) -> BTreeMap<String, Pushed> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let flag = fields.next()?;
            let (_, to) = fields.next()?.split_once(':')?;
            let summary = fields.next().unwrap_or_default();
            let result = match flag {
                " " | "+" | "-" | "*" | "=" => Pushed::Done,
                "!" if summary.trim() == "[rejected] (stale info)" => Pushed::Stale,
                "!" => Pushed::Refused(summary.trim().to_string()),
                _ => return None,
            };
            Some((to.to_string(), result))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::MINIMUM_VERSION;

    #[test]
    fn a_complaint_holds_gits_words_only() {
        let stderr = b"remote: secret words from the forge\n\
            fatal: repository 'https://forge.example/ada/private.git/' not found\n\
            hint: something\n\
            error: failed to push some refs to https://forge.example/ada/private.git\n";
        assert_eq!(
            complaint(stderr),
            "fatal: repository https://forge.example not found; \
             error: failed to push some refs to https://forge.example"
        );
        assert_eq!(complaint(b"remote: only the forge\n"), "git failed");
    }

    #[test]
    fn versions_parse() {
        assert_eq!(parse_version("git version 2.41.0\n"), Some((2, 41)));
        assert_eq!(
            parse_version("git version 2.39.3 (Apple Git-145)"),
            Some((2, 39))
        );
        assert_eq!(parse_version("nope"), None);
        assert!(parse_version("git version 2.40.1").unwrap() < MINIMUM_VERSION);
    }

    #[test]
    fn push_lines_parse_per_ref() {
        let output = "To http://forge/x.git\n\
            *\tabc:refs/heads/new\t[new branch]\n\
            +\tdef:refs/heads/main\t1234...5678 (forced update)\n\
            -\t:refs/tags/old\t[deleted]\n\
            =\tabc:refs/strait/replica\t[up to date]\n\
            !\tghi:refs/heads/blocked\t[remote rejected] (hook declined)\n\
            !\tjkl:refs/heads/moved\t[rejected] (stale info)\n\
            Done\n";
        let parsed = parse_push(output);
        assert_eq!(parsed.len(), 6);
        assert_eq!(parsed["refs/heads/moved"], Pushed::Stale);
        assert_eq!(parsed["refs/heads/main"], Pushed::Done);
        assert_eq!(parsed["refs/tags/old"], Pushed::Done);
        assert_eq!(
            parsed["refs/heads/blocked"],
            Pushed::Refused("[remote rejected] (hook declined)".into())
        );
    }
}
